use super::{change, parse, workspace};
use locksmith::{ConvergeOptions, Lockfile, WorkspaceConfig, converge};
use serde_json::{Value, json};

fn reconcile((base, before): &(Lockfile, Value), installed: &Lockfile, after: &Value) -> Lockfile {
    let mut settings = json!({"dedupePeers":true});
    if let Some(patches) = installed.project().unwrap()["patchedDependencies"].as_object() {
        for (name, record) in patches {
            settings["patchedDependencies"][name] = record["path"].clone();
        }
    }
    let config = WorkspaceConfig::from_pnpm(&settings).unwrap();
    converge(
        base,
        installed,
        &[change(".", before, after)],
        ConvergeOptions {
            configuration: Some(&config),
            ..Default::default()
        },
    )
    .unwrap()
}

#[test]
fn an_already_installed_patched_sibling_witnesses_a_parent_but_a_patch_cannot_be_moved() {
    for patched_slot in ["reader", "engine"] {
        let make = |version: &str| {
            let (lock, manifest) = workspace(version, false);
            let mut doc = lock.project().unwrap().clone();
            let patch = |name: &str, v: &str| {
                if name == patched_slot && v == "1.0.0" {
                    format!("{v}(patch_hash=abc)")
                } else {
                    v.into()
                }
            };
            let reader = patch("reader", "1.0.0");
            release(&mut doc, &format!("reader@{reader}"), json!({}));
            for engine in ["1.0.0", "2.0.0"] {
                let pin = patch("engine", engine);
                release(&mut doc, &format!("engine@{pin}"), json!({}));
                doc["importers"][format!("engine-{engine}")] =
                    json!({"dependencies":{"engine":{"specifier":engine,"version":pin}}});
            }
            doc["patchedDependencies"] =
                json!({format!("{patched_slot}@1.0.0"):{"path":"local.patch","hash":"abc"}});
            release(
                &mut doc,
                "shell@1.0.0",
                json!({"dependencies":{"engine":patch("engine",version),"reader":reader}}),
            );
            release(
                &mut doc,
                "external@1.0.0(engine@2.0.0)",
                json!({"dependencies":{"engine":"2.0.0"}}),
            );
            doc["packages"]["external@1.0.0"]["peerDependencies"] = json!({"engine":"^2"});
            doc["importers"]["shell"] =
                json!({"dependencies":{"shell":{"specifier":"1.0.0","version":"1.0.0"}}});
            doc["importers"]["other"] = json!({"dependencies":{"external":{"specifier":"1.0.0","version":"1.0.0(engine@2.0.0)"},"engine":{"specifier":"2.0.0","version":"2.0.0"}}});
            (parse(doc), manifest)
        };
        let base = make("1.0.0");
        let (native, after) = make("2.0.0");
        let result = reconcile(&base, &native, &after);
        let expected = if patched_slot == "reader" {
            "1.0.0"
        } else {
            "2.0.0"
        };
        assert_eq!(
            result.project().unwrap()["snapshots"]["shell@1.0.0"]["dependencies"]["engine"],
            expected
        );
        assert!(reconcile(&base, &result, &after).documents_equal(&result));
    }
}

fn release(doc: &mut Value, key: &str, body: Value) {
    doc["packages"][key.split('(').next().unwrap()] =
        json!({"resolution":{"integrity":"sha512-fixture"}});
    doc["snapshots"][key] = body;
}

#[test]
fn read_package_must_witness_the_parents_restored_ordinary_edge() {
    use locksmith::{FileRoots, RegistryMetadata, RegistryRequest, converge_in_with_read_package};
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let make = |v| {
        let (mut doc, m) = ordinary_graph(v, "engine");
        doc["packages"]["shell@1.0.0"]["resolution"]["integrity"] = integrity.into();
        (parse(doc), m)
    };
    let (base, before) = make("1.0.0");
    let (native, after) = make("2.0.0");
    let config = WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
    let changes = [change(".", &before, &after)];
    let request = RegistryRequest::Manifest {
        name: "shell".into(),
        version: "1.0.0".into(),
    };
    for (declaration, expected) in [(None, "2.0.0"), (Some("^2"), "2.0.0"), (Some("*"), "1.0.0")] {
        let mut registry = RegistryMetadata::for_pnpmfile();
        if let Some(range) = declaration {
            registry.insert(&request,json!({"name":"shell","version":"1.0.0","dependencies":{"engine":range,"relay":"1.0.0"},"dist":{"integrity":integrity,"tarball":"https://registry.example/shell/-/shell-1.0.0.tgz"}}),"https://registry.example/",false).unwrap();
        }
        let evidence = declaration.map(|_| &registry);
        let resolve = |input: &Lockfile| {
            converge_in_with_read_package(
                FileRoots {
                    lockfile_dir: std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
                    home_dir: None,
                },
                &base,
                input,
                &changes,
                ConvergeOptions {
                    configuration: Some(&config),
                    registry: evidence,
                    ..Default::default()
                },
            )
            .unwrap()
        };
        let out = resolve(&native);
        assert_eq!(
            out.project().unwrap()["snapshots"]["shell@1.0.0"]["dependencies"]["engine"],
            expected
        );
        config
            .verify_converged_publications(&out, &base, &native, evidence)
            .unwrap();
        assert!(resolve(&out).documents_equal(&out));
    }
}

fn ordinary_graph(v: &str, alias: &str) -> (Value, Value) {
    let (lock, m) = workspace(v, false);
    let mut doc = lock.project().unwrap().clone();
    let pin = |v: &str| json!({"specifier":v,"version":v});
    for v in ["1.0.0", "2.0.0"] {
        release(&mut doc, &format!("engine@{v}"), json!({}));
        doc["importers"][format!("engine-{v}")] = json!({"dependencies":{"engine":pin(v)}});
    }
    release(
        &mut doc,
        "shell@1.0.0",
        json!({"dependencies":{"engine":v,"relay":"1.0.0"}}),
    );
    doc["importers"]["shell"] = json!({"dependencies":{"shell":pin("1.0.0")}});
    let consumer = "1.0.0(engine@2.0.0)";
    let value = if alias == "engine" {
        "2.0.0"
    } else {
        "engine@2.0.0"
    };
    release(
        &mut doc,
        &format!("consumer@{consumer}"),
        json!({"dependencies":{alias:value}}),
    );
    doc["packages"]["consumer@1.0.0"]["peerDependencies"] = json!({alias:"^2"});
    doc["importers"]["other"] = json!({"dependencies":{"consumer":{"specifier":"1.0.0","version":consumer},"engine":pin("2.0.0")}});
    release(
        &mut doc,
        "relay@1.0.0",
        json!({"dependencies":{"middle":"1.0.0"}}),
    );
    release(&mut doc, "middle@1.0.0", json!({}));
    (doc, m)
}

#[test]
fn an_ordinary_child_can_be_retained_only_when_it_does_not_supply_a_nested_peer() {
    use Layout::*;
    #[derive(Clone, Copy, Debug)]
    enum Layout {
        Independent,
        Nested,
        Forwarded,
        Shadowed,
        DirectorySibling,
        LinkedDescendant,
    }
    for (alias, layout, expected) in [
        ("engine", Independent, "1.0.0"),
        ("engine", Nested, "2.0.0"),
        ("alias", Nested, "2.0.0"),
        ("alias", Shadowed, "1.0.0"),
        ("engine", Forwarded, "2.0.0"),
        ("engine", DirectorySibling, "2.0.0"),
        ("engine", LinkedDescendant, "2.0.0"),
    ] {
        let material = |v: &str| {
            let (mut doc, m) = ordinary_graph(v, alias);
            let consumer = "1.0.0(engine@2.0.0)";
            if matches!(layout, Nested | Forwarded | Shadowed) {
                doc["snapshots"]["middle@1.0.0"]["dependencies"]["consumer"] = consumer.into();
            }
            if matches!(layout, Shadowed) {
                doc["snapshots"]["relay@1.0.0"]["dependencies"]["engine"] = "2.0.0".into();
            }
            if matches!(layout, Forwarded) {
                doc["snapshots"]["relay@1.0.0"]["transitivePeerDependencies"] = json!(["engine"]);
                doc["snapshots"]["middle@1.0.0"]["transitivePeerDependencies"] = json!(["engine"]);
            }
            if matches!(layout, LinkedDescendant) {
                doc["importers"]["member"] = json!({});
                doc["snapshots"]["engine@2.0.0"]["dependencies"]["member"] = "link:member".into();
            }
            if matches!(layout, DirectorySibling) {
                doc["importers"]["member"] = json!({});
                doc["packages"]["member@file:member"] = json!({"version":"1.0.0","resolution":{"type":"directory","directory":"member"}});
                doc["snapshots"]["member@file:member"] = json!({});
                doc["snapshots"]["relay@1.0.0"]["dependencies"]["member"] = "file:member".into();
            }
            (parse(doc), m)
        };
        let base = material("1.0.0");
        let (installed, after) = material("2.0.0");
        let out = reconcile(&base, &installed, &after);
        assert_eq!(
            out.project().unwrap()["snapshots"]["shell@1.0.0"]["dependencies"]["engine"],
            expected,
            "alias={alias}, layout={layout:?}"
        );
        assert!(reconcile(&base, &out, &after).documents_equal(&out));
    }
}

#[test]
fn retaining_a_bare_release_requires_the_same_satisfied_inherited_peer_at_each_terminal() {
    for (old_ink, new_ink, range, expected) in [
        ("1.0.0", "1.0.0", "^1", "1.0.0"),
        ("1.0.0", "2.0.0", "*", "2.0.0"),
        ("1.0.0", "1.0.0", "^3", "2.0.0"),
    ] {
        let material = |v: &str| {
            let (lock, m) = workspace(v, false);
            let mut doc = lock.project().unwrap().clone();
            let pin = |v: &str| json!({"specifier":v,"version":v});
            for (version, provider) in [("1.0.0", old_ink), ("2.0.0", new_ink)] {
                release(&mut doc, &format!("ink@{provider}"), json!({}));
                let tracer = format!("1.0.0(ink@{provider})");
                release(
                    &mut doc,
                    &format!("tracer@{tracer}"),
                    json!({"dependencies":{"ink":provider}}),
                );
                doc["packages"]["tracer@1.0.0"]["peerDependencies"] = json!({"ink":range});
                release(
                    &mut doc,
                    &format!("adapter@{version}"),
                    json!({"dependencies":{"tracer":tracer},"transitivePeerDependencies":["ink"]}),
                );
                doc["importers"][format!("adapter-{version}")] =
                    json!({"dependencies":{"adapter":pin(version)}});
            }
            release(
                &mut doc,
                "shell@1.0.0",
                json!({"dependencies":{"adapter":v},"transitivePeerDependencies":["ink"]}),
            );
            doc["importers"]["shell"] = json!({"dependencies":{"shell":pin("1.0.0")}});
            (parse(doc), m)
        };
        let base = material("1.0.0");
        let (installed, after) = material("2.0.0");
        let out = reconcile(&base, &installed, &after);
        assert_eq!(
            out.project().unwrap()["snapshots"]["shell@1.0.0"]["dependencies"]["adapter"],
            expected,
            "ink={old_ink}/{new_ink}, range={range}"
        );
        assert!(reconcile(&base, &out, &after).documents_equal(&out));
    }
}

#[test]
fn v13_keeps_an_ordinary_child_independent_of_other_direct_and_below_peers() {
    for (real, context, expected) in [
        ("engine", false, "2.0.0"),
        ("ink", false, "1.0.0"),
        ("ink", true, "2.0.0(accent@2.0.0)"),
    ] {
        let make = |version: &str| {
            let (lock, manifest) = workspace(version, true);
            let mut doc: Value =
                serde_saphyr::from_str(&lock.to_yaml(Default::default()).unwrap()).unwrap();
            let publication = json!({"integrity":"sha512-fixture"});
            for n in ["engine@1.0.0", "engine@2.0.0", "ink@2.0.0", "accent@1.0.0"] {
                doc["packages"][n] = publication.clone();
            }
            for v in ["1.0.0", "2.0.0"] {
                doc["projects"][format!("engine-{v}")] = json!({"dependencies":{"engine":v}});
                if context {
                    doc["packages"][format!("accent@{v}")] = publication.clone();
                    doc["packages"][format!("engine@{v}")]["peerDependencies"] =
                        json!({"accent":{"specifier":"*","version":v}});
                }
            }
            let concrete = format!("{real}@2.0.0");
            doc["packages"]["reader@1.0.0"] = json!({"integrity":"sha512-reader","peerDependencies":{"pigment":{"specifier":"^2","version":concrete}}});
            doc["packages"]["relay@1.0.0"] = json!({"integrity":"sha512-relay","dependencies":{"reader":"1.0.0"},"peerDependencies":{"accent":{"specifier":"^1","version":"1.0.0"},"pigment":{"version":concrete,"below":true}}});
            doc["packages"]["shell@1.0.0"] = json!({"integrity":"sha512-shell","dependencies":{"engine":version,"relay":"1.0.0","accent":"1.0.0"}});
            let outer_peer = if real == "engine" { "ink" } else { "engine" };
            doc["packages"]["other-consumer@1.0.0"] = json!({"integrity":"sha512-other","peerDependencies":{outer_peer:{"specifier":"^2","version":"2.0.0"}}});
            doc["projects"]["shell"] = json!({"dependencies":{"shell":"1.0.0"}});
            doc["projects"]["other"] =
                json!({"dependencies":{"other-consumer":"1.0.0",outer_peer:"2.0.0"}});
            (parse(doc), manifest)
        };
        let base = make("1.0.0");
        let (installed, after) = make("2.0.0");
        let result = reconcile(&base, &installed, &after);
        assert_eq!(
            result.project().unwrap()["snapshots"]["shell@1.0.0"]["dependencies"]["engine"],
            expected
        );
        assert!(reconcile(&base, &result, &after).documents_equal(&result));
        assert!(
            Lockfile::parse(&result.to_yaml(Default::default()).unwrap())
                .unwrap()
                .documents_equal(&result)
        );
    }
}

#[test]
fn a_v13_ordinary_slot_does_not_witness_an_inherited_peer_of_the_same_name() {
    for (direct, ink, expected) in [
        (true, "1.0.0", "1.0.0"),
        (false, "1.0.0", "2.0.0"),
        (true, "file:vendor/ink.tgz", "2.0.0"),
    ] {
        let source = |v: &str| {
            let (lock, m) = workspace(v, true);
            let mut doc: Value =
                serde_saphyr::from_str(&lock.to_yaml(Default::default()).unwrap()).unwrap();
            let provider = &mut doc["packages"][format!("ink@{ink}")];
            *provider = json!({"integrity":"sha512-ink"});
            if ink.starts_with("file:") {
                provider["tarball"] = ink.into();
            }
            doc["packages"]["reader@1.0.0"] = if direct {
                json!({"integrity":"sha512-reader","peerDependencies":{"ink":{"specifier":"^1","version":ink}}})
            } else {
                json!({"integrity":"sha512-reader","dependencies":{"ink":"1.0.0"},"peerDependencies":{"ink":"^1"}})
            };
            for v in ["1.0.0", "2.0.0"] {
                doc["packages"][format!("adapter@{v}")] = json!({"integrity":"sha512-adapter","dependencies":{"reader":"1.0.0"},"unboundPeerDependencies":["ink"]});
                doc["projects"][format!("adapter-{v}")] = json!({"dependencies":{"adapter":v}});
            }
            doc["packages"]["shell@1.0.0"] = json!({"integrity":"sha512-shell","dependencies":{"adapter":v},"unboundPeerDependencies":["ink"]});
            doc["projects"]["shell"] = json!({"dependencies":{"shell":"1.0.0"}});
            (parse(doc), m)
        };
        let base = source("1.0.0");
        let (installed, after) = source("2.0.0");
        let result = reconcile(&base, &installed, &after);
        assert_eq!(
            result.project().unwrap()["snapshots"]["shell@1.0.0"]["dependencies"]["adapter"],
            expected
        );
        assert!(reconcile(&base, &result, &after).documents_equal(&result));
    }
}
