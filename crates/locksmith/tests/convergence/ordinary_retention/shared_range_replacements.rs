use super::{INTEGRITY, change, parse};
use locksmith::{ConvergeOptions, Lockfile, LockfileError, WorkspaceConfig, converge};
use serde_json::{Value, json};

mod unbound_sibling_contracts;

fn make(entry: &str, checker: &str, host_range: &str, feature: Option<bool>) -> Value {
    let parent = "1.0.0(host@2.0.0)";
    let pin = if feature == Some(true) {
        format!("{checker}(feature@1.0.0)(host@2.0.0)")
    } else {
        format!("{checker}(host@2.0.0)")
    };
    let publication = json!({"resolution":{"integrity":INTEGRITY}});
    let mut child = publication.clone();
    child["peerDependencies"]["host"] = host_range.into();
    child["peerDependenciesMeta"]["host"] = json!({"optional":true});
    let mut body = json!({"dependencies":{"host":"2.0.0"}});
    let mut shared = json!({"dependencies":{"checker":pin,"feature":"1.0.0"},"transitivePeerDependencies":["host"]});
    if let Some(bound) = feature {
        child["peerDependencies"]["feature"] = "^1".into();
        child["peerDependenciesMeta"]["feature"] = json!({"optional":true});
        if bound {
            body["dependencies"]["feature"] = "1.0.0".into();
        } else {
            shared["dependencies"]
                .as_object_mut()
                .unwrap()
                .remove("feature");
            shared["transitivePeerDependencies"] = json!(["feature", "host"]);
        }
    } else {
        shared["dependencies"]
            .as_object_mut()
            .unwrap()
            .remove("feature");
    }
    let mut doc = json!({"lockfileVersion":"9.0",
        "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
        "importers":{".":{"dependencies":{"bridge":{"specifier":"1.0.0","version":"1.0.0"},"entry":{"specifier":entry,"version":entry},"host":{"specifier":"2.0.0","version":"2.0.0"}}}},
        "packages":{"bridge@1.0.0":publication,"shared@1.0.0":publication,"host@2.0.0":publication,format!("entry@{entry}"):publication,format!("checker@{checker}"):child},
        "snapshots":{format!("shared@{parent}"):shared,format!("checker@{pin}"):body,format!("entry@{entry}"):{"dependencies":{"shared":parent,"host":"2.0.0"}},"host@2.0.0":{}}
    });
    doc["snapshots"]["bridge@1.0.0"] = json!({"dependencies":{"shared":parent,"host":"2.0.0"}});
    if feature == Some(false) {
        doc["snapshots"]["bridge@1.0.0"]["transitivePeerDependencies"] = json!(["feature"]);
    }
    if feature == Some(true) {
        doc["packages"]["feature@1.0.0"] = publication;
        doc["snapshots"]["feature@1.0.0"] = json!({});
    }
    doc
}

fn reconcile(base: &Lockfile, installed: &Lockfile) -> Result<Lockfile, LockfileError> {
    let manifest = |entry| json!({"dependencies":{"bridge":"1.0.0","entry":entry,"host":"2.0.0"}});
    let config = WorkspaceConfig::default();
    converge(
        base,
        installed,
        &[change(".", &manifest("1.0.0"), &manifest("2.0.0"))],
        ConvergeOptions {
            configuration: Some(&config),
            ..Default::default()
        },
    )
}

#[test]
fn widening_one_peer_range_preserves_another_existing_unbound_optional_peer() {
    let with_optional = |entry, checker, host_range, feature, ansi: &str, optional| {
        let mut doc = make(entry, checker, host_range, feature);
        let pkg = &mut doc["packages"][format!("checker@{checker}")];
        pkg["peerDependencies"]["ansi"] = ansi.into();
        pkg["peerDependenciesMeta"]["ansi"] = json!({"optional":optional});
        for (key, body) in doc["snapshots"].as_object_mut().unwrap() {
            if key.starts_with("shared@") || key.starts_with("bridge@") {
                let mut inherited = body["transitivePeerDependencies"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                inherited.insert(0, "ansi".into());
                body["transitivePeerDependencies"] = Value::Array(inherited);
            }
        }
        parse(doc)
    };
    let base = with_optional("1.0.0", "1.0.0", "^1", None, "^1", true);
    for (ansi, optional, accept) in [
        ("^1", true, true),
        ("^2", true, false),
        ("^1", false, false),
    ] {
        let installed = with_optional("2.0.0", "1.1.0", "^1 || ^2", Some(false), ansi, optional);
        let result = reconcile(&base, &installed);
        if accept {
            let result = result.unwrap();
            assert!(result.documents_equal(&installed));
            assert!(reconcile(&base, &result).unwrap().documents_equal(&result));
        } else {
            assert!(
                matches!(result, Err(LockfileError::Conflicts(_))),
                "ansi={ansi}, optional={optional}"
            );
        }
    }
}

#[test]
fn a_shared_parent_requires_an_actual_peer_range_improvement_and_the_same_provider_artifact() {
    for (old, new, changed_provider, accept) in [
        ("^1", "^1 || ^2", false, true),
        ("^1", "^1 || ^3", false, false),
        ("^2", "^1 || ^2", false, false),
        ("^2", "^2", false, false),
        ("^1", "^1", false, false),
        ("^1", "^1 || ^2", true, false),
    ] {
        let source = |entry, checker, range, feature, transport: &str| {
            let mut doc = make(entry, checker, range, feature);
            doc["packages"][format!("transport@{transport}")] =
                json!({"resolution":{"integrity":INTEGRITY}});
            doc["snapshots"][format!("transport@{transport}")] = json!({});
            doc["snapshots"]["host@2.0.0"] = json!({"dependencies":{"transport":transport}});
            parse(doc)
        };
        let base = source("1.0.0", "1.0.0", old, None, "1.0.0");
        let installed = source(
            "2.0.0",
            "1.1.0",
            new,
            Some(false),
            if changed_provider { "1.1.0" } else { "1.0.0" },
        );
        let result = reconcile(&base, &installed);
        if accept {
            assert!(result.unwrap().documents_equal(&installed));
        } else {
            assert!(
                matches!(result, Err(LockfileError::Conflicts(_))),
                "host={old}/{new}, provider={changed_provider}"
            );
        }
    }
}

#[test]
fn a_shared_child_alias_can_upgrade_only_between_releases_of_its_original_package() {
    let alias = |entry: &str, checker: &str, range: &str, feature, actual: &str| {
        let mut doc = make(entry, checker, range, feature);
        let prior = format!("checker@{checker}");
        let package = doc["packages"]
            .as_object_mut()
            .unwrap()
            .remove(&prior)
            .unwrap();
        doc["packages"][format!("{actual}@{checker}")] = package;
        let suffix = format!("{checker}(host@2.0.0)");
        let body = doc["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove(&format!("checker@{suffix}"))
            .unwrap();
        let target = format!("{actual}@{suffix}");
        doc["snapshots"][&target] = body;
        doc["snapshots"]["shared@1.0.0(host@2.0.0)"]["dependencies"]["checker"] = target.into();
        parse(doc)
    };
    let base = alias("1.0.0", "1.0.0", "^1", None, "original-checker");
    for actual in ["original-checker", "other-checker"] {
        let installed = alias("2.0.0", "1.1.0", "^1 || ^2", Some(false), actual);
        let result = reconcile(&base, &installed);
        if actual == "original-checker" {
            assert!(result.unwrap().documents_equal(&installed));
        } else {
            assert!(matches!(result, Err(LockfileError::Conflicts(_))));
        }
    }
}

#[test]
fn an_unexplained_new_inherited_peer_keeps_the_shared_parent_in_conflict() {
    let base = parse(make("1.0.0", "1.0.0", "^1", None));
    let mut doc = make("2.0.0", "1.1.0", "^1 || ^2", Some(false));
    doc["packages"]["painter@1.0.0"] = json!({"resolution":{"integrity":INTEGRITY},"peerDependencies":{"palette":"*"},"peerDependenciesMeta":{"palette":{"optional":true}}});
    doc["snapshots"]["painter@1.0.0"] = json!({});
    let body = &mut doc["snapshots"]["checker@1.1.0(host@2.0.0)"];
    body["dependencies"]["painter"] = "1.0.0".into();
    body["transitivePeerDependencies"] = json!(["palette"]);
    for key in ["shared@1.0.0(host@2.0.0)", "bridge@1.0.0"] {
        doc["snapshots"][key]["transitivePeerDependencies"]
            .as_array_mut()
            .unwrap()
            .push("palette".into());
    }
    assert!(matches!(
        reconcile(&base, &parse(doc)),
        Err(LockfileError::Conflicts(_))
    ));
}

#[test]
fn a_v13_shared_child_requires_a_versioned_direct_peer_for_its_wider_range() {
    for host in ["2.0.0", "file:vendor/host.tgz"] {
        let material = |entry: &str, checker: &str, range: &str| {
            let mut published = json!({"integrity":INTEGRITY});
            if host.starts_with("file:") {
                published["tarball"] = host.into();
            }
            parse(json!({
                "lockfileVersion":"13.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
                "projects":{".":{"dependencies":{"bridge":"1.0.0","entry":entry,"host":host}}},
                "packages":{
                    "bridge@1.0.0":{"integrity":INTEGRITY,"dependencies":{"shared":"1.0.0","host":host}},
                    format!("entry@{entry}"):{"integrity":INTEGRITY,"dependencies":{"shared":"1.0.0","host":host}},
                    "shared@1.0.0":{"integrity":INTEGRITY,"dependencies":{"checker":checker},"peerDependencies":{"host":{"version":host,"below":true}}},
                    format!("checker@{checker}"):{"integrity":INTEGRITY,"peerDependencies":{"host":{"specifier":range,"version":host,"optional":true}}},
                    format!("host@{host}"):published
                }
            }))
        };
        let manifest = |entry| json!({"dependencies":{"bridge":"1.0.0","entry":entry,"host":host}});
        let base = material("1.0.0", "1.0.0", "^1");
        let installed = material("2.0.0", "1.1.0", "^1 || ^2");
        let (before, after) = (manifest("1.0.0"), manifest("2.0.0"));
        let changes = [change(".", &before, &after)];
        let config = WorkspaceConfig::default();
        let options = ConvergeOptions {
            configuration: Some(&config),
            ..Default::default()
        };
        let result = converge(&base, &installed, &changes, options);
        if host.starts_with("file:") {
            assert!(matches!(result, Err(LockfileError::Conflicts(_))));
        } else {
            let result = result.unwrap();
            assert!(result.documents_equal(&installed));
            assert!(
                converge(&base, &result, &changes, options)
                    .unwrap()
                    .documents_equal(&result)
            );
        }
    }
}

#[test]
fn a_checked_install_can_replace_an_incompatible_child_and_expose_a_new_unbound_optional_peer() {
    let manifest =
        |entry: &str| json!({"dependencies":{"bridge":"1.0.0","entry":entry,"host":"2.0.0"}});
    let before = manifest("1.0.0");
    let after = manifest("2.0.0");
    let changes = [change(".", &before, &after)];
    let config = WorkspaceConfig::default();
    let options = ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };
    let base = parse(make("1.0.0", "1.0.0", "^1", None));
    let installed = parse(make("2.0.0", "1.1.0", "^1 || ^2", Some(false)));
    let result = converge(&base, &installed, &changes, options).unwrap();
    assert!(result.documents_equal(&installed));
    assert!(
        converge(&base, &result, &changes, options)
            .unwrap()
            .documents_equal(&result)
    );

    let still_unmet = parse(make("2.0.0", "1.1.0", "^1.1", Some(false)));
    assert!(matches!(
        converge(&base, &still_unmet, &changes, options),
        Err(LockfileError::Conflicts(_))
    ));

    let mut required = make("2.0.0", "1.1.0", "^1 || ^2", Some(false));
    required["packages"]["checker@1.1.0"]["peerDependenciesMeta"]
        .as_object_mut()
        .unwrap()
        .remove("feature");
    assert!(matches!(
        converge(&base, &parse(required), &changes, options),
        Err(LockfileError::Conflicts(_))
    ));

    let supplied = make("2.0.0", "1.1.0", "^1 || ^2", Some(true));
    let mut with_local = make("1.0.0", "1.0.0", "^1", None);
    with_local["packages"]["feature@1.0.0"] = supplied["packages"]["feature@1.0.0"].clone();
    with_local["snapshots"]["feature@1.0.0"] = json!({});
    with_local["snapshots"]["shared@1.0.0(host@2.0.0)"]["dependencies"]["feature"] = "1.0.0".into();
    assert!(matches!(
        converge(&parse(with_local), &parse(supplied), &changes, options),
        Err(LockfileError::Conflicts(_))
    ));
}

#[test]
fn a_repacked_ancestor_cannot_lend_its_transitive_peer_list_to_the_baseline_artifact() {
    let base = parse(make("1.0.0", "1.0.0", "^1", None));
    let mut donor = make("2.0.0", "1.1.0", "^1 || ^2", Some(false));
    donor["packages"]["bridge@1.0.0"]["resolution"]["integrity"] = "sha512-repacked".into();
    let installed = parse(donor);
    let result = reconcile(&base, &installed).unwrap();
    let result = result.project().unwrap();
    let installed = installed.project().unwrap();
    assert_eq!(
        result["packages"]["bridge@1.0.0"],
        installed["packages"]["bridge@1.0.0"]
    );
    assert_eq!(
        result["snapshots"]["bridge@1.0.0"],
        installed["snapshots"]["bridge@1.0.0"]
    );
}
#[test]
fn an_inherited_name_with_a_local_provider_is_not_an_unbound_peer_witness() {
    let mut before = make("1.0.0", "1.0.0", "^1", None);
    let mut after = make("2.0.0", "1.1.0", "^1 || ^2", Some(true));
    let parent = "shared@1.0.0(host@2.0.0)";
    before["packages"]["feature@1.0.0"] = after["packages"]["feature@1.0.0"].clone();
    before["snapshots"]["feature@1.0.0"] = json!({});
    before["snapshots"][parent]["dependencies"]["feature"] = "1.0.0".into();
    after["snapshots"][parent]["transitivePeerDependencies"] = json!(["feature", "host"]);
    let old = parse(before);
    let installed = parse(after);
    old.validate(Default::default()).unwrap();
    installed.validate(Default::default()).unwrap();
    assert!(matches!(
        reconcile(&old, &installed),
        Err(LockfileError::Conflicts(_))
    ));
}
