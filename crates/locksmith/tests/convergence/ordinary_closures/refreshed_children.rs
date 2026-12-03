use super::{install, try_install};
use locksmith::LockfileError;
use serde_json::{Value, json};

fn widget(leaf: &str, host: Option<&str>, alias: bool) -> Value {
    let peer = host.map_or_else(String::new, |version| format!("(host@{version})"));
    let widget = format!("1.0.0{peer}");
    let mut doc = json!({
        "lockfileVersion":"9.0",
        "importers":{".":{"dependencies":{"widget":{"specifier":"^1","version":widget}}}},
        "packages":{
            "widget@1.0.0":{"resolution":{"integrity":"sha512-widget"},
                "peerDependencies":{"host":"*"},"peerDependenciesMeta":{"host":{"optional":true}}},
            format!("leaf@{leaf}"):{"resolution":{"integrity":format!("sha512-leaf-{leaf}")}}
        },
        "snapshots":{format!("widget@{widget}"):{"dependencies":{"leaf":leaf}},format!("leaf@{leaf}"):{}}
    });
    if let Some(host) = host {
        doc["importers"]["."]["dependencies"]["host"] = json!({"specifier":host,"version":host});
        let host_key = format!("host@{host}");
        doc["packages"][&host_key] =
            json!({"resolution":{"integrity":format!("sha512-host-{host}")}});
        doc["snapshots"][&host_key] = json!({});
        doc["snapshots"][format!("widget@{widget}")]["optionalDependencies"]["host"] = host.into();
    }
    if alias {
        doc["importers"]["."]["dependencies"]["held-widget"] =
            json!({"specifier":"npm:widget@1.0.0","version":format!("widget@{widget}")});
        if host.is_some() {
            let refreshed = format!("1.1.0{peer}");
            doc["importers"]["."]["dependencies"]["widget"]["version"] = refreshed.as_str().into();
            doc["packages"]["widget@1.1.0"] = doc["packages"]["widget@1.0.0"].clone();
            doc["packages"]["widget@1.1.0"]["resolution"]["integrity"] = "sha512-new-widget".into();
            doc["snapshots"][format!("widget@{refreshed}")] =
                doc["snapshots"][format!("widget@{widget}")].clone();
        }
    }
    doc
}

#[test]
fn importer_peer_witness_can_supply_an_optional_peer_after_a_child_release_refresh() {
    for alias in [false, true] {
        let base = widget("1.0.0", None, alias);
        let installed = widget("1.1.0", Some("2.0.0"), alias);
        let result = install(base.clone(), installed);
        let doc = result.project().unwrap();
        let root = "1.0.0(host@2.0.0)";
        assert_eq!(
            doc["importers"]["."]["dependencies"]["widget"]["version"],
            root
        );
        if alias {
            assert_eq!(
                doc["importers"]["."]["dependencies"]["held-widget"]["version"],
                format!("widget@{root}")
            );
        }
        let snapshot = &doc["snapshots"][format!("widget@{root}")];
        assert_eq!(snapshot["dependencies"]["leaf"], "1.0.0");
        assert_eq!(snapshot["optionalDependencies"]["host"], "2.0.0");
        assert_eq!(
            doc["packages"]["leaf@1.0.0"],
            base["packages"]["leaf@1.0.0"]
        );
    }
}

#[test]
fn a_witness_with_refreshed_children_requires_compatible_artifact_identities() {
    for case in ["parent integrity", "child alias target"] {
        let base = widget("1.0.0", None, false);
        let mut installed = widget("1.1.0", Some("2.0.0"), false);
        if case == "parent integrity" {
            installed["packages"]["widget@1.0.0"]["resolution"]["integrity"] =
                "sha512-replaced".into();
        } else {
            for section in ["packages", "snapshots"] {
                let records = installed[section].as_object_mut().unwrap();
                let record = records.remove("leaf@1.1.0").unwrap();
                records.insert("other@1.1.0".into(), record);
            }
            installed["snapshots"]["widget@1.0.0(host@2.0.0)"]["dependencies"]["leaf"] =
                "other@1.1.0".into();
        }
        assert!(
            matches!(try_install(base, installed), Err(LockfileError::ResolutionRequired { path, .. })
                if path == ["importers", ".", "dependencies", "widget"]),
            "{case}"
        );
    }
}

#[test]
fn a_refreshed_child_cannot_witness_the_retained_childs_new_peer_binding() {
    let mut base = widget("1.0.0", None, false);
    let mut installed = widget("1.1.0", Some("2.0.0"), false);
    for (doc, leaf) in [(&mut base, "leaf@1.0.0"), (&mut installed, "leaf@1.1.0")] {
        doc["packages"][leaf]["peerDependencies"] = json!({"host":"*"});
        doc["packages"][leaf]["peerDependenciesMeta"] = json!({"host":{"optional":true}});
    }
    installed["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("leaf@1.1.0");
    let peerful = json!({"optionalDependencies":{"host":"2.0.0"}});
    installed["snapshots"]["leaf@1.1.0(host@2.0.0)"] = peerful.clone();
    installed["snapshots"]["widget@1.0.0(host@2.0.0)"]["dependencies"]["leaf"] =
        "1.1.0(host@2.0.0)".into();

    assert!(matches!(try_install(base.clone(), installed.clone()),
        Err(LockfileError::ResolutionRequired { path, .. }) if path == ["importers", ".", "dependencies", "widget"]));

    let held = "leaf@1.0.0(host@2.0.0)";
    installed["importers"]["."]["dependencies"]["held-leaf"] =
        json!({"specifier":"npm:leaf@1.0.0","version":held});
    installed["packages"]["leaf@1.0.0"] = base["packages"]["leaf@1.0.0"].clone();
    installed["snapshots"][held] = peerful;
    let lock = install(base, installed);
    let result = lock.project().unwrap();
    assert_eq!(
        result["snapshots"]["widget@1.0.0(host@2.0.0)"]["dependencies"]["leaf"],
        "1.0.0(host@2.0.0)"
    );
    assert_eq!(
        result["snapshots"][held]["optionalDependencies"]["host"],
        "2.0.0"
    );
}

#[test]
fn a_retained_child_with_an_existing_peer_can_rebind_that_peer_without_a_new_release() {
    let with_bound_leaf = |leaf: &str, host: &str| {
        let mut doc = widget(leaf, Some(host), false);
        let widget = format!("widget@1.0.0(host@{host})");
        let child = format!("{leaf}(host@{host})");
        let package = format!("leaf@{leaf}");
        doc["packages"][&package]["peerDependencies"] = json!({"host":"*"});
        doc["snapshots"].as_object_mut().unwrap().remove(&package);
        doc["snapshots"][format!("leaf@{child}")] = json!({"dependencies":{"host":host}});
        doc["snapshots"][&widget]["dependencies"]["leaf"] = child.into();
        doc
    };
    let lock = install(
        with_bound_leaf("1.0.0", "1.0.0"),
        with_bound_leaf("1.1.0", "2.0.0"),
    );
    let result = lock.project().unwrap();
    let leaf = "1.0.0(host@2.0.0)";
    assert_eq!(
        result["snapshots"]["widget@1.0.0(host@2.0.0)"]["dependencies"]["leaf"],
        leaf
    );
    assert_eq!(
        result["snapshots"][format!("leaf@{leaf}")]["dependencies"]["host"],
        "2.0.0"
    );
}
