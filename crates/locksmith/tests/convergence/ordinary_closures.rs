use super::{change, parse};
use locksmith::{ConflictKind, Lockfile, LockfileError, ValidateOptions, converge};
use serde_json::{Value, json};

const DIRECTORY: &str = "file:vendor/host";

fn graph(peer: &str, declaration: Option<(&str, &str)>, leaf_reference: &str) -> Value {
    let widget = format!("1.0.0(host@{peer})");
    let host = format!("host@{peer}");
    let mut doc = json!({
        "lockfileVersion":"9.0",
        "importers":{".":{"dependencies":{"widget":{"specifier":"1.0.0","version":widget}}}},
        "packages":{
            "widget@1.0.0":{"resolution":{"integrity":"sha512-widget"},"peerDependencies":{"host":"*"}},
            &host:{"resolution":{"integrity":"sha512-host"}},
            "leaf@1.0.0":{"resolution":{"integrity":"sha512-leaf"}},
            "inner@1.0.0":{"resolution":{"integrity":"sha512-inner"}}
        },
        "snapshots":{
            format!("widget@{widget}"):{"dependencies":{"host":peer,"leaf":leaf_reference}},
            &host:{},
            "leaf@1.0.0":{"optionalDependencies":{"inner":"1.0.0"}},
            "inner@1.0.0":{"dependencies":{"leaf":"1.0.0"}}
        }
    });
    if let Some((name, specifier)) = declaration {
        let reference = if name == "host" {
            specifier.into()
        } else {
            format!("host@{specifier}")
        };
        doc["importers"]["."]["dependencies"][name] =
            json!({"specifier":specifier,"version":reference});
        if specifier == DIRECTORY {
            doc["packages"]["host@file:vendor/host"] =
                json!({"resolution":{"type":"directory","directory":"vendor/host"}});
            doc["snapshots"]["host@file:vendor/host"] = json!({});
        }
    }
    doc
}

fn try_install(base: Value, candidate: Value) -> Result<Lockfile, LockfileError> {
    let manifest = |doc: &Value| {
        let roots = doc["importers"]["."]["dependencies"].as_object().unwrap();
        let specs = roots
            .iter()
            .map(|(name, dep)| (name.clone(), dep["specifier"].clone()))
            .collect();
        json!({"dependencies":Value::Object(specs)})
    };
    let (before, after) = (manifest(&base), manifest(&candidate));
    let (base, candidate) = (parse(base), parse(candidate));
    let validate = ValidateOptions {
        no_orphans: true,
        ..Default::default()
    };
    for lock in [&base, &candidate] {
        lock.validate(validate).unwrap();
    }
    let result = converge(
        &base,
        &candidate,
        &[change(".", &before, &after)],
        Default::default(),
    )?;
    result.validate(validate).unwrap();
    Ok(result)
}

fn install(base: Value, candidate: Value) -> Lockfile {
    try_install(base, candidate).unwrap()
}

#[test]
fn a_peer_witness_preserves_the_selected_consumers_ordinary_closure() {
    for (before, after) in [
        (Some(("host", "1.0.0")), Some(("host", "2.0.0"))),
        (None, Some(("compat", DIRECTORY))),
    ] {
        let base = graph("1.0.0", before, "1.0.0");
        for child in ["leaf@1.0.0", "inner@1.0.0"] {
            let mut candidate = graph("2.0.0", after, "1.0.0");
            candidate["packages"]["widget@1.0.0"]["deprecated"] = "use widget 2".into();
            candidate["packages"][child]["resolution"]["integrity"] = "sha512-other".into();
            let result = install(base.clone(), candidate);
            let doc = result.project().unwrap();
            assert_eq!(
                doc["importers"]["."]["dependencies"]["widget"]["version"],
                "1.0.0(host@2.0.0)"
            );
            assert_eq!(
                doc["snapshots"]["widget@1.0.0(host@2.0.0)"]["dependencies"]["host"],
                "2.0.0"
            );
            assert_eq!(doc["packages"][child], base["packages"][child]);
        }
    }
}

#[test]
fn ordinary_references_in_a_witness_resolve_in_their_own_graph() {
    for (before, after) in [("1.0.0", "leaf@1.0.0"), ("leaf@1.0.0", "1.0.0")] {
        let result = install(
            graph("1.0.0", None, before),
            graph(DIRECTORY, Some(("compat", DIRECTORY)), after),
        );
        let doc = result.project().unwrap();
        assert_eq!(
            doc["importers"]["."]["dependencies"]["widget"]["version"],
            "1.0.0(host@file:vendor/host)"
        );
        assert_eq!(
            doc["packages"]["leaf@1.0.0"]["resolution"]["integrity"],
            "sha512-leaf"
        );
    }
}

fn add_widget_alias(candidate: &mut Value, peer: &str) {
    candidate["importers"]["."]["dependencies"]["also-widget"] = json!({
        "specifier":"npm:widget@1.0.0","version":format!("widget@1.0.0(host@{peer})")
    });
}

fn make_leaf_optional(snapshot: &mut Value) {
    let leaf = snapshot["dependencies"]
        .as_object_mut()
        .unwrap()
        .remove("leaf")
        .unwrap();
    snapshot["optionalDependencies"]["leaf"] = leaf;
}

#[test]
fn sharing_a_snapshot_accepts_equivalent_child_references() {
    for (peer, declaration) in [("1.0.0", None), (DIRECTORY, Some(("compat", DIRECTORY)))] {
        let widget = format!("widget@1.0.0(host@{peer})");
        for (before, after) in [("1.0.0", "leaf@1.0.0"), ("leaf@1.0.0", "1.0.0")] {
            for group in ["dependencies", "optionalDependencies"] {
                let mut baseline = graph("1.0.0", None, before);
                let mut candidate = graph(peer, declaration, after);
                add_widget_alias(&mut candidate, peer);
                if group == "optionalDependencies" {
                    make_leaf_optional(&mut baseline["snapshots"]["widget@1.0.0(host@1.0.0)"]);
                    make_leaf_optional(&mut candidate["snapshots"][&widget]);
                }
                let result = install(baseline, candidate);
                let doc = result.project().unwrap();
                let roots = &doc["importers"]["."]["dependencies"];
                assert_eq!(roots["also-widget"]["version"], widget);
                assert_eq!(roots["widget"]["version"], format!("1.0.0(host@{peer})"));
                assert!(doc["snapshots"][&widget][group].get("leaf").is_some());
                assert!(
                    result
                        .workspace_closure()
                        .unwrap()
                        .snapshots
                        .contains("leaf@1.0.0")
                );
            }
        }
    }
}

#[test]
fn sharing_a_rebound_snapshot_rejects_different_targets_groups_and_metadata() {
    let widget = "widget@1.0.0(host@2.0.0)";
    let baseline = graph("1.0.0", Some(("host", "1.0.0")), "1.0.0");
    for variant in ["target", "group", "metadata"] {
        let mut candidate = graph("2.0.0", Some(("host", "2.0.0")), "leaf@1.0.0");
        add_widget_alias(&mut candidate, "2.0.0");
        match variant {
            "target" => {
                candidate["packages"]["leaf@2.0.0"] =
                    json!({"resolution":{"integrity":"sha512-new"}});
                candidate["snapshots"]["leaf@2.0.0"] = json!({"dependencies":{"leaf":"1.0.0"}});
                candidate["snapshots"][widget]["dependencies"]["leaf"] = "2.0.0".into();
            }
            "group" => {
                make_leaf_optional(&mut candidate["snapshots"][widget]);
            }
            "metadata" => {
                candidate["snapshots"][widget]["transitivePeerDependencies"] = json!(["extra"]);
            }
            _ => unreachable!(),
        }
        let error = try_install(baseline.clone(), candidate).unwrap_err();
        let LockfileError::Conflicts(conflicts) = error else {
            panic!("expected a shared snapshot conflict for {variant}, got {error}");
        };
        assert!(
            conflicts.iter().any(|conflict| {
                conflict.kind == ConflictKind::SharedDependency
                    && conflict.path == ["snapshots", widget]
            }),
            "{variant}: {conflicts:?}"
        );
    }
}

#[test]
fn adding_an_optional_peer_keeps_ordinary_children_from_the_selected_source() {
    let mut base = graph("1.0.0", None, "1.0.0");
    let mut candidate = graph("2.0.0", Some(("host", "2.0.0")), "leaf@1.0.0");
    for doc in [&mut base, &mut candidate] {
        doc["packages"]["widget@1.0.0"]["peerDependenciesMeta"] = json!({"host":{"optional":true}});
    }
    base["packages"]
        .as_object_mut()
        .unwrap()
        .remove("host@1.0.0");
    let snapshots = base["snapshots"].as_object_mut().unwrap();
    snapshots.remove("host@1.0.0");
    let mut widget = snapshots.remove("widget@1.0.0(host@1.0.0)").unwrap();
    widget["dependencies"]
        .as_object_mut()
        .unwrap()
        .remove("host");
    snapshots.insert("widget@1.0.0".into(), widget);
    base["importers"]["."]["dependencies"]["widget"]["version"] = "1.0.0".into();
    candidate["packages"]["inner@1.0.0"]["resolution"]["integrity"] = "sha512-other".into();
    let result = install(base.clone(), candidate.clone());
    let doc = result.project().unwrap();
    assert_eq!(
        doc["importers"]["."]["dependencies"]["widget"]["version"],
        "1.0.0(host@2.0.0)"
    );
    assert_eq!(
        doc["packages"]["inner@1.0.0"],
        base["packages"]["inner@1.0.0"]
    );

    // The optional peer can change the ordinary child's instance too. Its
    // underlying release and cyclic children are still the original artifacts.
    for doc in [&mut base, &mut candidate] {
        doc["packages"]["leaf@1.0.0"]["peerDependencies"] = json!({"host":"*"});
        doc["packages"]["leaf@1.0.0"]["peerDependenciesMeta"] = json!({"host":{"optional":true}});
    }
    let new_leaf = "1.0.0(host@2.0.0)";
    let root = "widget@1.0.0(host@2.0.0)";
    let snapshots = candidate["snapshots"].as_object_mut().unwrap();
    let mut leaf = snapshots.remove("leaf@1.0.0").unwrap();
    leaf["optionalDependencies"]["host"] = "2.0.0".into();
    snapshots.insert(format!("leaf@{new_leaf}"), leaf);
    snapshots.get_mut(root).unwrap()["dependencies"]["leaf"] = new_leaf.into();
    snapshots.get_mut("inner@1.0.0").unwrap()["dependencies"]["leaf"] = new_leaf.into();
    for cyclic in [false, true] {
        let (mut retained, mut installed) = (base.clone(), candidate.clone());
        if !cyclic {
            for document in [&mut retained, &mut installed] {
                document["snapshots"]["inner@1.0.0"] = json!({});
            }
        }
        // A refreshed ordinary artifact can declare a different child, too.
        // This install only changes the consumer's peer provider.
        installed["packages"]["extra@1.0.0"] = json!({"resolution":{"integrity":"sha512-extra"}});
        installed["snapshots"]["extra@1.0.0"] = json!({});
        installed["snapshots"]["inner@1.0.0"]["dependencies"]["extra"] = "1.0.0".into();
        let mut conflicting = installed.clone();
        conflicting["importers"]["."]["dependencies"]["also-inner"] = json!({
            "specifier":"npm:inner@1.0.0", "version":"inner@1.0.0"
        });
        assert!(
            matches!(try_install(retained.clone(), conflicting), Err(LockfileError::Conflicts(conflicts))
            if conflicts.iter().any(|c| c.kind == ConflictKind::SharedDependency && c.path == ["packages", "inner@1.0.0"]))
        );
        let result = install(retained, installed);
        let result = result.project().unwrap();
        assert_eq!(result["snapshots"][root]["dependencies"]["leaf"], new_leaf);
        assert_eq!(
            result["snapshots"][format!("leaf@{new_leaf}")]["optionalDependencies"]["host"],
            "2.0.0"
        );
        assert_eq!(
            result["packages"]["inner@1.0.0"],
            base["packages"]["inner@1.0.0"]
        );
        assert!(result["snapshots"].get("extra@1.0.0").is_none());
        if cyclic {
            assert_eq!(
                result["snapshots"]["inner@1.0.0"]["dependencies"]["leaf"],
                new_leaf
            );
        }
    }
}
