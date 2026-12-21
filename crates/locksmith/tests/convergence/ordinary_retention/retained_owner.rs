mod forwarded_reader;

use super::{INTEGRITY, change, parse};
use locksmith::{ConvergeOptions, LockfileError, ValidateOptions, converge};
use serde_json::{Value, json};

const LOADER: &str = "8.0.1(typescript@5.5.3)";
const REWRITE: &str = "7.22.20(core@7.23.7)";
const OLD_VISITOR: &str = "7.23.0";
const NEW_VISITOR: &str = "7.24.8";

#[derive(Clone, Copy)]
enum Reader {
    LoaderOnly,
    DirectTransform,
    SharedVisitor,
}

fn manifest(runner: &str) -> Value {
    json!({"dependencies":{"loader":"8.0.1","runner":runner,"typescript":"5.5.3"}})
}

fn graph(upgrade: bool, reader: Reader) -> Value {
    let (runner, visitor, optimise) = if upgrade {
        ("2.0.0", NEW_VISITOR, "7.24.7")
    } else {
        ("1.0.0", OLD_VISITOR, "7.22.5")
    };
    let publication = json!({"resolution":{"integrity":INTEGRITY}});
    let mut doc = json!({
        "lockfileVersion":"9.0",
        "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
        "importers":{".":{"dependencies":{
            "loader":{"specifier":"8.0.1","version":LOADER},
            "runner":{"specifier":runner,"version":runner},
            "typescript":{"specifier":"5.5.3","version":"5.5.3"}
        }}},
        "packages":{
            "loader@8.0.1":publication,"preset@7.21.4":publication,"class-transform@7.23.8":publication,
            "rewrite@7.22.20":publication,"core@7.23.7":publication,"typescript@5.5.3":publication,
            "logger@1.0.0":publication,format!("runner@{runner}"):publication,
            format!("visitor@{visitor}"):publication,format!("optimise@{optimise}"):publication
        },
        "snapshots":{
            format!("loader@{LOADER}"):{"transitivePeerDependencies":["color"],"dependencies":{"core":"7.23.7","preset":"7.21.4(core@7.23.7)","typescript":"5.5.3"}},
            "preset@7.21.4(core@7.23.7)":{"transitivePeerDependencies":["color"],"dependencies":{"core":"7.23.7","class-transform":"7.23.8(core@7.23.7)"}},
            "class-transform@7.23.8(core@7.23.7)":{"dependencies":{"core":"7.23.7","rewrite":REWRITE}},
            format!("rewrite@{REWRITE}"):{"dependencies":{"core":"7.23.7","visitor":visitor,"optimise":optimise}},
            "core@7.23.7":{"transitivePeerDependencies":["color"],"dependencies":{"logger":"1.0.0"}},
            "logger@1.0.0":{},"typescript@5.5.3":{},format!("visitor@{visitor}"): {},
            format!("optimise@{optimise}"): {},format!("runner@{runner}"):{"dependencies":{"loader":LOADER}}
        }
    });
    for package in ["preset@7.21.4", "class-transform@7.23.8", "rewrite@7.22.20"] {
        doc["packages"][package]["peerDependencies"] = json!({"core":"^7"});
    }
    doc["packages"]["loader@8.0.1"]["peerDependencies"] = json!({"typescript":"^5"});
    doc["packages"]["logger@1.0.0"]["peerDependencies"] = json!({"color":"^1"});
    if upgrade {
        for key in [
            format!("visitor@{visitor}"),
            format!("rewrite@{REWRITE}"),
            "class-transform@7.23.8(core@7.23.7)".into(),
        ] {
            doc["snapshots"][key]["transitivePeerDependencies"] = json!(["color"]);
        }
        doc["snapshots"][format!("visitor@{visitor}")]["dependencies"] = json!({"logger":"1.0.0"});
    }
    let syntax = if upgrade { "1.1.0" } else { "1.0.0" };
    doc["packages"][format!("syntax@{syntax}")] = publication.clone();
    doc["snapshots"][format!("syntax@{syntax}")] = json!({});
    doc["snapshots"][format!("visitor@{visitor}")]["dependencies"]["syntax"] = syntax.into();
    match reader {
        Reader::LoaderOnly => {}
        Reader::DirectTransform => {
            doc["snapshots"][format!("runner@{runner}")]["dependencies"]["rewrite"] =
                REWRITE.into();
        }
        Reader::SharedVisitor => {
            let pin = format!("1.0.0(visitor@{visitor})");
            doc["packages"]["reader@1.0.0"] = publication;
            doc["packages"]["reader@1.0.0"]["peerDependencies"] = json!({"visitor":"^7"});
            doc["snapshots"][format!("reader@{pin}")] = json!({"dependencies":{"visitor":visitor}});
            let deps = &mut doc["snapshots"][format!("runner@{runner}")]["dependencies"];
            deps["reader"] = pin.into();
            deps["visitor"] = visitor.into();
        }
    }
    doc
}

#[test]
fn upgrading_a_caller_keeps_the_unchanged_loaders_complete_transform_tree() {
    let base = parse(graph(false, Reader::LoaderOnly));
    let installed = parse(graph(true, Reader::LoaderOnly));
    let (before, after) = (manifest("1.0.0"), manifest("2.0.0"));
    let changes = [change(".", &before, &after)];
    for no_orphans in [false, true] {
        let opts = ConvergeOptions {
            no_orphans,
            ..Default::default()
        };
        let output = converge(&base, &installed, &changes, opts).unwrap();
        let doc = output.project().unwrap();
        assert_eq!(
            doc["importers"]["."]["dependencies"]["runner"]["version"],
            "2.0.0"
        );
        assert_eq!(
            doc["snapshots"]["runner@2.0.0"]["dependencies"]["loader"],
            LOADER
        );
        let rewrite = &doc["snapshots"][format!("rewrite@{REWRITE}")]["dependencies"];
        assert_eq!(rewrite["visitor"], OLD_VISITOR);
        assert_eq!(rewrite["optimise"], "7.22.5");
        assert!(
            doc["snapshots"]
                .get(format!("visitor@{OLD_VISITOR}"))
                .is_some()
        );
        assert_eq!(
            doc["snapshots"][format!("visitor@{OLD_VISITOR}")]["dependencies"]["syntax"],
            "1.0.0"
        );
        assert!(doc["snapshots"].get("syntax@1.0.0").is_some());
        output
            .validate(ValidateOptions {
                no_orphans,
                ..Default::default()
            })
            .unwrap();
        assert!(
            converge(&base, &output, &changes, opts)
                .unwrap()
                .documents_equal(&output)
        );
    }
}

#[test]
fn an_independent_path_to_the_transform_or_its_shared_visitor_keeps_the_conflict() {
    for reader in [Reader::DirectTransform, Reader::SharedVisitor] {
        let base = parse(graph(false, reader));
        let installed = parse(graph(true, reader));
        let (before, after) = (manifest("1.0.0"), manifest("2.0.0"));
        let result = converge(
            &base,
            &installed,
            &[change(".", &before, &after)],
            Default::default(),
        );
        assert_transform_conflict(result);
    }
}

#[test]
fn a_workspace_that_reads_the_visitor_directly_must_keep_the_same_instance() {
    let make = |installed, visitor: &str| {
        let mut doc = graph(installed, Reader::LoaderOnly);
        doc["importers"]["."]["dependencies"]["visitor"] =
            json!({"specifier":visitor,"version":visitor});
        if installed && visitor == OLD_VISITOR {
            let previous = graph(false, Reader::LoaderOnly);
            for key in [format!("visitor@{OLD_VISITOR}"), "syntax@1.0.0".into()] {
                for section in ["packages", "snapshots"] {
                    doc[section][&key] = previous[section][&key].clone();
                }
            }
        }
        let mut declaration = manifest(if installed { "2.0.0" } else { "1.0.0" });
        declaration["dependencies"]["visitor"] = visitor.into();
        (parse(doc), declaration)
    };
    let (base, before) = make(false, OLD_VISITOR);
    let (installed, after) = make(true, OLD_VISITOR);
    let output = converge(
        &base,
        &installed,
        &[change(".", &before, &after)],
        Default::default(),
    )
    .unwrap();
    let doc = output.project().unwrap();
    let direct = &doc["importers"]["."]["dependencies"]["visitor"]["version"];
    assert_eq!(direct, OLD_VISITOR);
    assert_eq!(
        &doc["snapshots"][format!("rewrite@{REWRITE}")]["dependencies"]["visitor"],
        direct
    );

    let (installed, after) = make(true, NEW_VISITOR);
    assert_transform_conflict(converge(
        &base,
        &installed,
        &[change(".", &before, &after)],
        Default::default(),
    ));
}

fn assert_transform_conflict(result: Result<locksmith::Lockfile, LockfileError>) {
    assert!(
        matches!(result, Err(LockfileError::Conflicts(ref conflicts)) if conflicts.iter().any(|c| c.path == ["snapshots", &format!("rewrite@{REWRITE}")]))
    );
}

#[test]
fn a_second_transform_owned_only_by_importers_has_no_common_loader() {
    let make = |installed| {
        let mut doc = graph(installed, Reader::LoaderOnly);
        let mut declaration = manifest(if installed { "2.0.0" } else { "1.0.0" });
        let key = format!("standalone@{REWRITE}");
        doc["packages"]["standalone@7.22.20"] = doc["packages"]["rewrite@7.22.20"].clone();
        doc["snapshots"][&key] = doc["snapshots"][format!("rewrite@{REWRITE}")].clone();
        let direct = &mut doc["importers"]["."]["dependencies"];
        direct["standalone"] = json!({"specifier":"7.22.20","version":REWRITE});
        declaration["dependencies"]["standalone"] = "7.22.20".into();
        if installed {
            let alias = "npm:standalone@7.22.20";
            declaration["dependencies"]["also-standalone"] = alias.into();
            direct["also-standalone"] = json!({"specifier":alias,"version":key});
        }
        (parse(doc), declaration)
    };
    let (base, before) = make(false);
    let (installed, after) = make(true);
    let result = converge(
        &base,
        &installed,
        &[change(".", &before, &after)],
        Default::default(),
    );
    let Err(LockfileError::Conflicts(conflicts)) = result else {
        panic!("expected independent transform conflicts");
    };
    for name in ["rewrite", "standalone"] {
        assert!(
            conflicts
                .iter()
                .any(|c| c.path == ["snapshots", &format!("{name}@{REWRITE}")])
        );
    }
}

#[test]
fn a_third_visitor_admitted_by_the_published_range_keeps_the_conflict() {
    use locksmith::{RegistryMetadata, RegistryRequest};
    let mut base = graph(false, Reader::LoaderOnly);
    let mut installed = graph(true, Reader::LoaderOnly);
    let third = "visitor@7.24.6";
    for doc in [&mut base, &mut installed] {
        doc["importers"]["."]["dependencies"]["third"] =
            json!({"specifier":"npm:visitor@7.24.6","version":third});
    }
    for (key, source) in [
        (third, format!("visitor@{NEW_VISITOR}")),
        ("syntax@1.1.0", "syntax@1.1.0".into()),
    ] {
        for section in ["packages", "snapshots"] {
            let record = installed[section][&source].clone();
            base[section][key] = record.clone();
            installed[section][key] = record;
        }
    }
    let (mut before, mut after) = (manifest("1.0.0"), manifest("2.0.0"));
    for declaration in [&mut before, &mut after] {
        declaration["dependencies"]["third"] = "npm:visitor@7.24.6".into();
    }
    let mut registry = RegistryMetadata::default();
    registry.insert(&RegistryRequest::Manifest { name:"rewrite".into(),version:"7.22.20".into() },
        json!({"name":"rewrite","version":"7.22.20",
            "dist":{"integrity":INTEGRITY,"tarball":"https://registry.example.org/rewrite.tgz"},
            "dependencies":{"visitor":"^7.22.0","optimise":"^7"},"peerDependencies":{"core":"^7"}
        }), "https://registry.example.org/", false).unwrap();
    let result = converge(
        &parse(base),
        &parse(installed),
        &[change(".", &before, &after)],
        ConvergeOptions {
            registry: Some(&registry),
            ..Default::default()
        },
    );
    let Err(LockfileError::Conflicts(conflicts)) = result else {
        panic!("expected the third selection to retain the transform conflict");
    };
    let collision = conflicts
        .iter()
        .find(|c| c.path == ["snapshots", &format!("rewrite@{REWRITE}")])
        .unwrap();
    assert_eq!(
        collision.ours.as_ref().unwrap()["dependencies"]["visitor"],
        OLD_VISITOR
    );
    assert_eq!(
        collision.theirs.as_ref().unwrap()["dependencies"]["visitor"],
        "7.24.6"
    );
}

#[test]
fn a_changed_dependency_group_or_tarball_reference_keeps_the_transform_conflict() {
    let (before, after) = (manifest("1.0.0"), manifest("2.0.0"));
    let changes = [change(".", &before, &after)];
    let original = graph(false, Reader::LoaderOnly);
    let mut grouped = graph(true, Reader::LoaderOnly);
    let rewrite = &mut grouped["snapshots"][format!("rewrite@{REWRITE}")];
    let moved = rewrite["dependencies"]
        .as_object_mut()
        .unwrap()
        .remove("optimise")
        .unwrap();
    rewrite["optionalDependencies"]["optimise"] = moved;
    assert_transform_conflict(converge(
        &parse(original.clone()),
        &parse(grouped),
        &changes,
        Default::default(),
    ));

    let mut tarball = original;
    let source = "https://registry.example.org/visitor/-/visitor-7.23.0.tgz";
    let key = format!("visitor@{OLD_VISITOR}");
    for section in ["packages", "snapshots"] {
        tarball[section][source] = tarball[section][&key].clone();
    }
    tarball["packages"][source]["resolution"]["tarball"] = source.into();
    tarball["snapshots"][format!("rewrite@{REWRITE}")]["dependencies"]["visitor"] = source.into();
    assert_transform_conflict(converge(
        &parse(tarball),
        &parse(graph(true, Reader::LoaderOnly)),
        &changes,
        Default::default(),
    ));
}
