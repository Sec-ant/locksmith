use super::{INTEGRITY, change, document, parse, upgrade};
use locksmith::{ValidateOptions, converge};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[test]
fn a_new_parent_binding_preserves_its_ordinary_child_across_independent_historical_scopes() {
    let host = "1.0.0(seed@1.0.0)";
    let full = format!("1.0.0(host@{host})");
    let digest = format!("{:x}", Sha256::digest(format!("host@{host}")));
    let hashed = format!("1.0.0({})", &digest[..32]);
    let other = "1.0.0(host@2.0.0)";
    let pin = |value: &str| json!({"specifier":"1.0.0","version":value});
    let before = json!({});
    let after = json!({"dependencies":{"parent":"1.0.0"}});
    let changes = [change("feature", &before, &after)];
    for (previous_leaf, with_required_peer) in [("1.2.0", false), ("1.0.0", true)] {
        let make = |installed: bool| {
            let artifact = json!({"resolution":{"integrity":INTEGRITY}});
            let mut doc = json!({
                "lockfileVersion":"9.0",
                "importers":{".":{},"feature":{},
                    "stable":{"dependencies":{"parent":pin(&full)}},
                    "other":{"dependencies":{"parent":pin(other)}}},
                "packages":{"parent@1.0.0":{"resolution":{"integrity":INTEGRITY},"peerDependencies":{"host":"*"}},
                    "host@1.0.0":{"resolution":{"integrity":INTEGRITY},"peerDependencies":{"seed":"^1"}},
                    "host@2.0.0":artifact,"seed@1.0.0":artifact},
                "snapshots":{format!("host@{host}"):{"dependencies":{"seed":"1.0.0"}},
                    "seed@1.0.0":{}, "host@2.0.0":{}}
            });
            let mut instances = vec![
                (&full[..], host, previous_leaf, "2.0.0"),
                (other, "2.0.0", "1.1.0", "2.0.0"),
            ];
            if installed {
                doc["importers"]["feature"] = json!({"dependencies":{"parent":pin(&hashed)}});
                instances.push((&hashed, host, "1.2.0", "3.0.0"));
            }
            for (parent, bound_host, leaf, engine) in instances {
                doc["snapshots"][format!("parent@{parent}")] =
                    json!({"dependencies":{"host":bound_host,"leaf":leaf}});
                doc["packages"][format!("leaf@{leaf}")] = artifact.clone();
                let body = if with_required_peer {
                    let plugin = format!("1.0.0(engine@{engine})");
                    doc["packages"]["plugin@1.0.0"] = json!({"resolution":{"integrity":INTEGRITY},"peerDependencies":{"engine":"^1"}});
                    doc["packages"][format!("engine@{engine}")] = artifact.clone();
                    doc["snapshots"][format!("engine@{engine}")] = json!({});
                    doc["snapshots"][format!("plugin@{plugin}")] =
                        json!({"dependencies":{"engine":engine}});
                    json!({"dependencies":{"plugin":plugin}})
                } else {
                    json!({})
                };
                doc["snapshots"][format!("leaf@{leaf}")] = body;
            }
            parse(doc)
        };
        let (base, installed) = (make(false), make(true));
        let out = converge(&base, &installed, &changes, Default::default()).unwrap();
        let doc = out.project().unwrap();
        for (id, expected) in [
            ("feature", "1.2.0"),
            ("stable", previous_leaf),
            ("other", "1.1.0"),
        ] {
            let parent = doc["importers"][id]["dependencies"]["parent"]["version"]
                .as_str()
                .unwrap();
            assert_eq!(
                doc["snapshots"][format!("parent@{parent}")]["dependencies"]["leaf"],
                expected
            );
        }
    }
}

#[test]
fn an_independently_retained_shared_record_can_unlock_an_ordinary_child() {
    let make = |suite: &str, child: &str, engine: &str, retain_bridge: bool| {
        let mut doc = json!({
            "lockfileVersion": "9.0",
            "importers": {".": {"dependencies": {"suite": {"specifier": suite, "version": suite}}}},
            "snapshots": {
                format!("suite@{suite}"): {"dependencies": {"parent": "1.0.0"}},
                "parent@1.0.0": {"dependencies": {"child": child}},
                format!("child@{child}"): {"dependencies": {"bridge": "1.0.0"}},
                "bridge@1.0.0": {"dependencies": {"plugin": format!("1.0.0(engine@{engine})")}},
                format!("plugin@1.0.0(engine@{engine})"): {"dependencies": {"engine": engine}},
                format!("engine@{engine}"): {}
            }
        });
        for release in [
            format!("suite@{suite}"),
            "parent@1.0.0".into(),
            format!("child@{child}"),
            "bridge@1.0.0".into(),
            "plugin@1.0.0".into(),
            format!("engine@{engine}"),
        ] {
            doc["packages"][release] = json!({"resolution": {"integrity": INTEGRITY}});
        }
        doc["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"engine": "^1"});
        if retain_bridge {
            doc["importers"]["stable"] =
                json!({"dependencies": {"bridge": {"specifier": "1.0.0", "version": "1.0.0"}}});
        }
        parse(doc)
    };
    let before = json!({"dependencies": {"suite": "1.0.0"}});
    let after = json!({"dependencies": {"suite": "2.0.0"}});
    let changes = [change(".", &before, &after)];
    for (retain_bridge, expected_child) in [(true, "1.0.0"), (false, "1.1.0")] {
        let base = make("1.0.0", "1.0.0", "2.0.0", retain_bridge);
        let installed = make("2.0.0", "1.1.0", "3.0.0", retain_bridge);
        let out = converge(&base, &installed, &changes, Default::default()).unwrap();
        assert_eq!(
            out.project().unwrap()["snapshots"]["parent@1.0.0"]["dependencies"]["child"],
            expected_child
        );
        assert!(
            converge(&base, &out, &changes, Default::default())
                .unwrap()
                .documents_equal(&out)
        );
    }
}

// The stable project already uses the widget with an incompatible engine.
fn widget(doc: &mut Value, engine: &str) -> String {
    let pin = format!("1.0.0(engine@{engine})");
    doc["packages"]["widget@1.0.0"] =
        json!({"resolution":{"integrity":INTEGRITY},"peerDependencies":{"engine":"^1"}});
    doc["packages"][format!("engine@{engine}")] = json!({"resolution":{"integrity":INTEGRITY}});
    doc["snapshots"][format!("widget@{pin}")] = json!({"dependencies":{"engine":engine}});
    doc["snapshots"][format!("engine@{engine}")] = json!({});
    pin
}

fn stable_project(doc: &mut Value) {
    let pin = widget(doc, "2.0.0");
    doc["importers"]["stable"] = json!({"dependencies":{
        "widget":{"specifier":"1.0.0","version":pin},"engine":{"specifier":"2.0.0","version":"2.0.0"}}});
}

fn parent_workspace(parent: &str, bundle: &str, engine: &str, group: &str, alias: &str) -> Value {
    let mut doc = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"parent":{"specifier":parent,"version":parent}}}}});
    stable_project(&mut doc);
    let pin = widget(&mut doc, engine);
    let artifact = json!({"resolution":{"integrity":INTEGRITY}});
    doc["packages"][format!("parent@{parent}")] = artifact.clone();
    doc["packages"][format!("bundle@{bundle}")] = artifact;
    doc["snapshots"][format!("parent@{parent}")] =
        json!({"dependencies":{"renderer":format!("bundle@{bundle}")}});
    let body = &mut doc["snapshots"][format!("bundle@{bundle}")];
    body["dependencies"]["engine"] = engine.into();
    body[group][alias] = format!("widget@{pin}").into();
    doc
}

#[test]
fn restoring_an_ordinary_alias_preserves_a_descendants_required_peer() {
    let old = parse(parent_workspace(
        "1.0.0",
        "1.0.0",
        "2.0.0",
        "dependencies",
        "plugin",
    ));
    for (engine, group, alias, expected) in [
        ("1.0.0", "dependencies", "plugin", "bundle@1.1.0"),
        ("2.0.0", "dependencies", "plugin", "bundle@1.0.0"),
        ("2.0.0", "optionalDependencies", "plugin", "bundle@1.1.0"),
        ("2.0.0", "dependencies", "another-plugin", "bundle@1.1.0"),
    ] {
        let installed = parse(parent_workspace("2.0.0", "1.1.0", engine, group, alias));
        let output = upgrade(
            &old,
            &installed,
            Some(json!({"dependencies":{"renderer":"npm:bundle@^1"}})),
        );
        assert_eq!(
            output.project().unwrap()["snapshots"]["parent@2.0.0"]["dependencies"]["renderer"],
            expected
        );
    }
}

#[test]
fn two_ordinary_aliases_cannot_each_adopt_a_subtree_with_an_incompatible_peer() {
    let make = |parent, bundle, engine| {
        let mut doc = parent_workspace(parent, bundle, engine, "dependencies", "widget");
        let deps = &mut doc["snapshots"][format!("parent@{parent}")]["dependencies"];
        deps["preview"] = deps["renderer"].clone();
        parse(doc)
    };
    let old = make("1.0.0", "1.0.0", "2.0.0");
    let installed = make("2.0.0", "1.1.0", "1.0.0");
    let output = upgrade(
        &old,
        &installed,
        Some(json!({"dependencies":{"renderer":"npm:bundle@^1","preview":"npm:bundle@^1"}})),
    );
    let doc = output.project().unwrap();
    for alias in ["renderer", "preview"] {
        assert_eq!(
            doc["snapshots"]["parent@2.0.0"]["dependencies"][alias],
            "bundle@1.1.0"
        );
    }
    assert_eq!(
        doc["snapshots"]["widget@1.0.0(engine@1.0.0)"]["dependencies"]["engine"],
        "1.0.0"
    );
}

#[test]
fn restoring_an_ordinary_bundle_preserves_its_widgets_shared_registry_or_link_identity() {
    let registry = super::published(json!({"dependencies":{"renderer":"npm:bundle@^1"}}));
    let member = json!({"name":"engine", "version":"1.0.0"});
    let make = |is_old, shared| {
        let (parent, bundle) = if is_old {
            ("1.0.0", "1.0.0")
        } else {
            ("2.0.0", "1.1.0")
        };
        let mut doc = parent_workspace(parent, bundle, "1.0.0", "dependencies", "plugin");
        let mut manifest = json!({"dependencies":{"parent":parent}});
        doc["importers"]["engine"] = json!({});
        if shared {
            doc["importers"]["."]["dependencies"]["engine"] =
                json!({"specifier":"1.0.0","version":"1.0.0"});
            manifest["dependencies"]["engine"] = "1.0.0".into();
        }
        if is_old {
            let deps = &mut doc["snapshots"]["bundle@1.0.0"]["dependencies"];
            deps["engine"] = "link:engine".into();
            deps["plugin"] = "widget@1.0.0(engine@engine)".into();
            doc["snapshots"]["widget@1.0.0(engine@engine)"] =
                json!({"dependencies":{"engine":"link:engine"}});
            doc["snapshots"]
                .as_object_mut()
                .unwrap()
                .remove("widget@1.0.0(engine@1.0.0)");
            if !shared {
                doc["snapshots"]
                    .as_object_mut()
                    .unwrap()
                    .remove("engine@1.0.0");
                doc["packages"]
                    .as_object_mut()
                    .unwrap()
                    .remove("engine@1.0.0");
            }
        }
        (parse(doc), manifest)
    };
    for (shared, expected) in [(true, "bundle@1.1.0"), (false, "bundle@1.0.0")] {
        let (base, before) = make(true, shared);
        let (installed, after) = make(false, shared);
        let changes = [
            change(".", &before, &after),
            change("engine", &member, &member),
        ];
        let options = locksmith::ConvergeOptions {
            registry: Some(&registry),
            no_orphans: true,
            ..Default::default()
        };
        let out = converge(&base, &installed, &changes, options).unwrap();
        assert_eq!(
            out.project().unwrap()["snapshots"]["parent@2.0.0"]["dependencies"]["renderer"],
            expected
        );
        assert!(
            converge(&base, &out, &changes, options)
                .unwrap()
                .documents_equal(&out)
        );
    }
}

#[test]
fn a_previously_locked_ordinary_edge_is_checked_in_its_adopted_parent() {
    let workspace = |entry: &str, bundle: &str, engine: &str| {
        let mut doc = parent_workspace("1.0.0", bundle, engine, "dependencies", "plugin");
        doc["importers"]["."]["dependencies"] =
            json!({"entry":{"specifier":entry,"version":entry}});
        doc["packages"][format!("entry@{entry}")] = json!({"resolution":{"integrity":INTEGRITY}});
        doc["snapshots"][format!("entry@{entry}")] = json!({"dependencies":{"parent":"1.0.0"}});
        parse(doc)
    };
    let base = workspace("1.0.0", "1.0.0", "2.0.0");
    let before = json!({"dependencies":{"entry":"1.0.0"}});
    let after = json!({"dependencies":{"entry":"2.0.0"}});
    let changes = [change(".", &before, &after)];
    for (engine, expected) in [("1.0.0", "bundle@1.1.0"), ("2.0.0", "bundle@1.0.0")] {
        let installed = workspace("2.0.0", "1.1.0", engine);
        let output = converge(&base, &installed, &changes, Default::default()).unwrap();
        assert_eq!(
            output.project().unwrap()["snapshots"]["parent@1.0.0"]["dependencies"]["renderer"],
            expected
        );
        assert!(
            converge(&base, &output, &changes, Default::default())
                .unwrap()
                .documents_equal(&output)
        );
    }
}

#[test]
fn restoring_a_local_provider_group_cannot_move_an_unmet_peer_onto_the_adopted_path() {
    let workspace = |entry: &str, host: &str, engine: &str| {
        let mut doc = document("1.0.0", "1.0.0", host, false);
        stable_project(&mut doc);
        let pin = widget(&mut doc, engine);
        doc["importers"]["."]["dependencies"] =
            json!({"entry":{"specifier":entry,"version":entry}});
        doc["packages"][format!("entry@{entry}")] = json!({"resolution":{"integrity":INTEGRITY}});
        doc["snapshots"][format!("entry@{entry}")] = json!({"dependencies":{"parent":"1.0.0"}});
        let children = &mut doc["snapshots"][format!("adapter@1.0.0(host@{host})")]["dependencies"];
        children["plugin"] = format!("widget@{pin}").into();
        children["engine"] = engine.into();
        parse(doc)
    };
    let base = workspace("1.0.0", "1.0.0", "2.0.0");
    let before = json!({"dependencies":{"entry":"1.0.0"}});
    let after = json!({"dependencies":{"entry":"2.0.0"}});
    let changes = [change(".", &before, &after)];
    for (engine, host) in [("1.0.0", "1.1.0"), ("2.0.0", "1.0.0")] {
        let output = converge(
            &base,
            &workspace("2.0.0", "1.1.0", engine),
            &changes,
            Default::default(),
        )
        .unwrap();
        let graph = output.project().unwrap();
        assert_eq!(
            graph["snapshots"]["parent@1.0.0"]["dependencies"]["host"],
            host
        );
        let adapter = format!("1.0.0(host@{host})");
        assert_eq!(
            graph["snapshots"]["parent@1.0.0"]["dependencies"]["adapter"],
            adapter
        );
        assert_eq!(
            graph["snapshots"][format!("adapter@{adapter}")]["dependencies"]["plugin"],
            format!("widget@1.0.0(engine@{engine})")
        );
        output
            .validate(ValidateOptions {
                no_orphans: true,
                ..Default::default()
            })
            .unwrap();
        assert!(
            converge(&base, &output, &changes, Default::default())
                .unwrap()
                .documents_equal(&output)
        );
    }
}
