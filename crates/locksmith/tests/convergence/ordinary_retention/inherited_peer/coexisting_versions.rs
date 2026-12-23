mod installed_layout;

use super::{change, lock, parse};
use locksmith::{
    ConflictKind, ConvergeOptions, Lockfile, LockfileError, ValidateOptions, WorkspaceConfig,
    converge,
};
use serde_json::{Value, json};

fn workspace(added: bool, painter: &str, changed_bridge: bool) -> Value {
    let logger = if added { "1.1.0" } else { "1.0.0" };
    let bridge = if changed_bridge { "2.0.0" } else { "1.0.0" };
    let debug = format!("4.0.0(painter@{painter})");
    let tracer = format!("1.0.0(debug@{debug})");
    let exact = |pin: &str| json!({"specifier":pin,"version":pin});
    let stable = json!({"dependencies":{"sdk":exact("1.0.0")}});
    let mut feature = json!({});
    if added {
        feature = stable.clone();
        feature["dependencies"]["tracer"] = json!({"specifier":"1.0.0","version":tracer});
    }
    let importers = json!({".":{}, "stable":stable, "feature":feature,
        "old-logger":{"dependencies":{"logger":exact("1.0.0")}},
        "new-logger":{"dependencies":{"logger":exact("1.1.0")}}
    });
    let snapshots = json!({
        "sdk@1.0.0":{"dependencies":{"logger":logger,"bridge":bridge},"transitivePeerDependencies":["color","debug"]},
        format!("bridge@{bridge}"):{"dependencies":{"probe":"1.0.0"},"transitivePeerDependencies":["color"]},
        "probe@1.0.0":{},
        "logger@1.0.0":{"dependencies":{"tracer":tracer},"transitivePeerDependencies":["debug"]},
        "logger@1.1.0":{"dependencies":{"tracer":tracer,"probe":"1.0.0"},"transitivePeerDependencies":["color","debug"]},
        format!("tracer@{tracer}"):{"optionalDependencies":{"debug":debug}},
        format!("debug@{debug}"):{"dependencies":{"painter":painter},"optional":true},
        format!("painter@{painter}"):{"optional":true}
    });
    let graph = lock(importers, snapshots);
    let mut doc = graph.project().unwrap().clone();
    for (package, peer, range) in [
        ("probe@1.0.0", "color", "^1"),
        ("tracer@1.0.0", "debug", "^4"),
    ] {
        doc["packages"][package]["peerDependencies"] = json!({peer:range});
        doc["packages"][package]["peerDependenciesMeta"] = json!({peer:{"optional":true}});
    }
    doc["packages"]["debug@4.0.0"]["peerDependencies"] = json!({"painter":"*"});
    doc
}

fn reconcile(
    base: &Lockfile,
    installed: &Lockfile,
    dependencies: &Value,
) -> Result<Lockfile, LockfileError> {
    converge(
        base,
        installed,
        &[change(
            "feature",
            &json!({}),
            &json!({"dependencies":dependencies}),
        )],
        ConvergeOptions {
            configuration: Some(&WorkspaceConfig::default()),
            ..Default::default()
        },
    )
}

fn sdk_conflict(result: &Result<Lockfile, LockfileError>) -> bool {
    matches!(result, Err(LockfileError::Conflicts(rows)) if rows.iter().any(|c| c.kind == ConflictKind::SharedDependency && c.path == ["snapshots","sdk@1.0.0"]))
}

#[test]
fn coexisting_logger_releases_keep_the_current_installs_concrete_tracer() {
    let base = parse(workspace(false, "1.0.0", false));
    let manifest = json!({"sdk":"1.0.0","tracer":"1.0.0"});
    for changed_bridge in [false, true] {
        let installed = parse(workspace(true, "2.0.0", changed_bridge));
        let r = reconcile(&base, &installed, &manifest);
        if changed_bridge {
            assert!(sdk_conflict(&r));
        } else {
            let out = r.unwrap();
            let doc = out.project().unwrap();
            assert_eq!(
                doc["snapshots"]["sdk@1.0.0"]["dependencies"]["logger"],
                "1.1.0"
            );
            for logger in ["logger@1.0.0", "logger@1.1.0"] {
                assert_eq!(
                    doc["snapshots"][logger]["dependencies"]["tracer"],
                    "1.0.0(debug@4.0.0(painter@2.0.0))"
                );
            }
            assert!(
                reconcile(&base, &out, &manifest)
                    .unwrap()
                    .documents_equal(&out)
            );
        }
    }
}

#[test]
fn coexisting_releases_respect_providers_on_each_owning_path() {
    for (owner_version, peer, expected_conflict) in [
        ("1.0.0", "color", false),
        ("1.1.0", "color", true),
        ("1.0.0", "debug", true),
        ("1.1.0", "debug", true),
    ] {
        for importer_provider in [false, true] {
            let source = |added, painter| {
                let mut doc = workspace(added, painter, false);
                let provider = format!("{peer}@3.0.0");
                doc["packages"][&provider] = doc["packages"]["sdk@1.0.0"].clone();
                doc["snapshots"][&provider] = json!({});
                let importer = if owner_version == "1.0.0" {
                    "old-logger"
                } else {
                    "new-logger"
                };
                let deps = &mut doc["importers"][importer]["dependencies"];
                if importer_provider {
                    deps["palette"] =
                        json!({"specifier":format!("npm:{provider}"), "version":provider});
                } else {
                    *deps = json!({"owner":{"specifier":"1.0.0","version":"1.0.0"}});
                    doc["packages"]["owner@1.0.0"] = doc["packages"]["sdk@1.0.0"].clone();
                    doc["snapshots"]["owner@1.0.0"] =
                        json!({"dependencies":{"logger":owner_version, "palette":provider}});
                }
                parse(doc)
            };
            let installed = source(true, "2.0.0");
            let result = reconcile(
                &source(false, "1.0.0"),
                &installed,
                &json!({"sdk":"1.0.0","tracer":"1.0.0"}),
            );
            if expected_conflict {
                assert!(
                    sdk_conflict(&result),
                    "{owner_version} / {peer} / importer={importer_provider}"
                );
            } else {
                let result = result.unwrap();
                for version in ["1.0.0", "1.1.0"] {
                    let key = format!("logger@{version}");
                    assert_eq!(
                        result.project().unwrap()["snapshots"][&key],
                        installed.project().unwrap()["snapshots"][&key]
                    );
                }
            }
        }
    }
}

#[test]
fn two_shared_parents_can_select_the_same_installed_layout_and_keep_an_unrelated_pin() {
    let source = |added, painter, tool| {
        let mut doc = workspace(added, painter, false);
        // Both logger releases also expose an optional peer that stays unbound
        // while debug's concrete provider changes between installations.
        doc["packages"]["metrics@1.0.0"] = json!({
            "resolution":doc["packages"]["sdk@1.0.0"]["resolution"],
            "peerDependencies":{"metrics-host":"*"},
            "peerDependenciesMeta":{"metrics-host":{"optional":true}}
        });
        doc["snapshots"]["metrics@1.0.0"] = json!({});
        for key in ["logger@1.0.0", "logger@1.1.0"] {
            doc["snapshots"][key]["dependencies"]["metrics"] = "1.0.0".into();
            doc["snapshots"][key]["transitivePeerDependencies"]
                .as_array_mut()
                .unwrap()
                .push("metrics-host".into());
        }
        doc["snapshots"]["sdk@1.0.0"]["transitivePeerDependencies"]
            .as_array_mut()
            .unwrap()
            .push("metrics-host".into());
        // A separate workspace link in the parent supplies neither inherited peer.
        doc["importers"]["member"] = json!({});
        doc["snapshots"]["sdk@1.0.0"]["dependencies"]["member"] = "link:member".into();
        for section in ["packages", "snapshots"] {
            doc[section]["other-sdk@1.0.0"] = doc[section]["sdk@1.0.0"].clone();
        }
        for id in if added {
            &["stable", "feature"][..]
        } else {
            &["stable"][..]
        } {
            doc["importers"][id]["dependencies"]["other-sdk"] =
                doc["importers"][id]["dependencies"]["sdk"].clone();
        }
        doc["importers"]["independent"] =
            json!({"dependencies":{"tool":{"specifier":"^1", "version":tool}}});
        doc["packages"][format!("tool@{tool}")] = doc["packages"]["sdk@1.0.0"].clone();
        doc["snapshots"][format!("tool@{tool}")] = json!({});
        parse(doc)
    };
    let base = source(false, "1.0.0", "1.0.0");
    let installed = source(true, "2.0.0", "1.2.0");
    let manifest = json!({"sdk":"1.0.0","other-sdk":"1.0.0","tracer":"1.0.0"});
    let result = reconcile(&base, &installed, &manifest).unwrap();
    let output = result.project().unwrap();
    assert_eq!(
        output["importers"]["independent"],
        base.project().unwrap()["importers"]["independent"]
    );
    for key in [
        "sdk@1.0.0",
        "other-sdk@1.0.0",
        "logger@1.0.0",
        "logger@1.1.0",
    ] {
        assert_eq!(
            output["snapshots"][key],
            installed.project().unwrap()["snapshots"][key],
            "{key}"
        );
    }
    result
        .validate(ValidateOptions {
            no_orphans: true,
            ..Default::default()
        })
        .unwrap();
    assert!(
        reconcile(&base, &result, &manifest)
            .unwrap()
            .documents_equal(&result)
    );
}

#[test]
fn a_record_without_an_owner_cannot_attest_to_a_coexisting_version() {
    let installed = parse(workspace(true, "2.0.0", false));
    for keep_unused_record in [false, true] {
        let mut base = workspace(false, "1.0.0", false);
        base["importers"]["new-logger"] = json!({});
        if !keep_unused_record {
            for section in ["snapshots", "packages"] {
                base[section]
                    .as_object_mut()
                    .unwrap()
                    .remove("logger@1.1.0");
            }
        }
        let result = reconcile(
            &parse(base),
            &installed,
            &json!({"sdk":"1.0.0","tracer":"1.0.0"}),
        );
        assert!(sdk_conflict(&result));
    }
}

#[test]
fn an_additional_consumer_with_an_unbound_debug_peer_prevents_an_ambiguous_replacement() {
    let source = |added, painter| {
        let mut doc = workspace(added, painter, false);
        doc["packages"]["probe-debug@1.0.0"] = doc["packages"]["tracer@1.0.0"].clone();
        doc["snapshots"]["probe-debug@1.0.0"] = json!({});
        for key in ["logger@1.0.0", "logger@1.1.0"] {
            doc["snapshots"][key]["dependencies"]["probe-debug"] = "1.0.0".into();
        }
        parse(doc)
    };
    let result = reconcile(
        &source(false, "1.0.0"),
        &source(true, "2.0.0"),
        &json!({"sdk":"1.0.0","tracer":"1.0.0"}),
    );
    assert!(sdk_conflict(&result));
}

#[test]
fn both_logger_releases_keep_a_shared_descendants_installed_peer() {
    let source = |added: bool, painter: &str, theme: &str| {
        let mut doc = workspace(added, painter, false);
        let resolution = doc["packages"]["sdk@1.0.0"]["resolution"].clone();
        for key in ["logger@1.0.0", "logger@1.1.0"] {
            doc["snapshots"][key]["dependencies"]["dashboard"] = "1.0.0".into();
        }
        doc["packages"]["dashboard@1.0.0"] = json!({"resolution":resolution});
        doc["packages"]["display@1.0.0"] =
            json!({"resolution":resolution,"peerDependencies":{"theme":"*"}});
        doc["packages"][format!("theme@{theme}")] = json!({"resolution":resolution});
        doc["snapshots"]["dashboard@1.0.0"] =
            json!({"dependencies":{"display":format!("1.0.0(theme@{theme})"),"theme":theme}});
        doc["snapshots"][format!("display@1.0.0(theme@{theme})")] =
            json!({"dependencies":{"theme":theme}});
        doc["snapshots"][format!("theme@{theme}")] = json!({});
        parse(doc)
    };
    let base = source(false, "1.0.0", "1.0.0");
    let installed = source(true, "2.0.0", "1.1.0");
    let manifest = json!({"sdk":"1.0.0","tracer":"1.0.0"});
    let result = reconcile(&base, &installed, &manifest).unwrap();
    let doc = result.project().unwrap();
    for key in ["logger@1.0.0", "logger@1.1.0", "dashboard@1.0.0"] {
        assert_eq!(
            doc["snapshots"][key],
            installed.project().unwrap()["snapshots"][key],
            "{key}"
        );
    }
    assert!(
        reconcile(&base, &result, &manifest)
            .unwrap()
            .documents_equal(&result)
    );
}

#[test]
fn a_retained_ordinary_child_keeps_its_pin_while_its_sibling_rebinds_an_inherited_peer() {
    let source = |added, painter, writer| {
        let mut doc = workspace(added, painter, false);
        doc["snapshots"]["logger@1.0.0"]["dependencies"]["writer"] = Value::from(writer);
        doc["packages"][format!("writer@{writer}")] = doc["packages"]["sdk@1.0.0"].clone();
        doc["snapshots"][format!("writer@{writer}")] = json!({});
        parse(doc)
    };
    let base = source(false, "1.0.0", "1.0.0");
    let installed = source(true, "2.0.0", "1.1.0");
    let manifest = json!({"sdk":"1.0.0","tracer":"1.0.0"});
    let result = reconcile(&base, &installed, &manifest).unwrap();
    let children = &result.project().unwrap()["snapshots"]["logger@1.0.0"]["dependencies"];
    assert_eq!(
        children["writer"],
        base.project().unwrap()["snapshots"]["logger@1.0.0"]["dependencies"]["writer"]
    );
    assert_eq!(
        children["tracer"],
        installed.project().unwrap()["snapshots"]["logger@1.0.0"]["dependencies"]["tracer"]
    );
    assert!(
        reconcile(&base, &result, &manifest)
            .unwrap()
            .documents_equal(&result)
    );
}

#[test]
fn a_version_whose_transitive_peer_contract_changed_cannot_supply_the_other_version() {
    let source = |added, painter, reporter: &str| {
        let mut doc = workspace(added, painter, false);
        let package = format!("reporter@{reporter}");
        doc["packages"][&package] = doc["packages"]["sdk@1.0.0"].clone();
        doc["snapshots"][&package] = json!({});
        doc["snapshots"]["logger@1.1.0"]["dependencies"]["reporter"] = reporter.into();
        if !added {
            doc["packages"][&package]["peerDependencies"] = json!({"metrics-host":"*"});
            doc["packages"][&package]["peerDependenciesMeta"] =
                json!({"metrics-host":{"optional":true}});
            doc["snapshots"]["logger@1.1.0"]["transitivePeerDependencies"]
                .as_array_mut()
                .unwrap()
                .push("metrics-host".into());
        }
        parse(doc)
    };
    let result = reconcile(
        &source(false, "1.0.0", "1.0.0"),
        &source(true, "2.0.0", "1.1.0"),
        &json!({"sdk":"1.0.0","tracer":"1.0.0"}),
    );
    assert!(sdk_conflict(&result));
}

#[test]
fn a_workspace_link_under_the_old_logger_leaves_its_peer_outcomes_unverified() {
    let source = |added, painter| {
        let mut doc = workspace(added, painter, false);
        doc["importers"]["member"] = json!({});
        doc["snapshots"]["logger@1.0.0"]["dependencies"]["member"] = "link:member".into();
        parse(doc)
    };
    let result = reconcile(
        &source(false, "1.0.0"),
        &source(true, "2.0.0"),
        &json!({"sdk":"1.0.0","tracer":"1.0.0"}),
    );
    assert!(sdk_conflict(&result));
}

#[test]
fn a_workspace_link_and_an_opaque_snapshot_with_the_same_spelling_have_distinct_owners() {
    const LINK: &str = "link:member";
    const SNAPSHOT: &str = "member@link:member";
    let make = |added: bool, reference: &str, separate_owner: bool| {
        let mut doc = workspace(added, if added { "2.0.0" } else { "1.0.0" }, false);
        doc["importers"]["member"] = json!({});
        doc["snapshots"]["logger@1.0.0"]["dependencies"]["member"] = reference.into();
        let key = if reference == "1.0.0" {
            "member@1.0.0"
        } else {
            SNAPSHOT
        };
        doc["packages"][key] = doc["packages"]["sdk@1.0.0"].clone();
        doc["snapshots"][key] = json!({});
        if separate_owner {
            doc["importers"]["owner"] = json!({"dependencies":{"alias":{
                "specifier":"npm:member@1", "version":SNAPSHOT
            }}});
        }
        let lock = parse(doc);
        lock.validate(ValidateOptions::default()).unwrap();
        lock
    };
    let empty = json!({});
    let feature = json!({"dependencies":{"sdk":"1.0.0","tracer":"1.0.0"}});
    let changes = [change("feature", &empty, &feature)];
    let config = WorkspaceConfig::default();
    for (before, after, owned) in [
        (LINK, LINK, false),
        (LINK, LINK, true),
        (LINK, "1.0.0", false),
        (SNAPSHOT, SNAPSHOT, true),
    ] {
        let base = make(false, before, owned);
        let installed = make(true, after, owned);
        for no_orphans in [false, true] {
            let options = ConvergeOptions {
                configuration: Some(&config),
                no_orphans,
                ..Default::default()
            };
            let result = converge(&base, &installed, &changes, options);
            if before == LINK {
                assert!(
                    sdk_conflict(&result),
                    "{before}, {after}, {owned}, {no_orphans}"
                );
            } else {
                let out = result.unwrap();
                let doc = out.project().unwrap();
                assert_eq!(
                    doc["snapshots"]["logger@1.0.0"]["dependencies"]["member"],
                    SNAPSHOT
                );
                assert_eq!(
                    doc["importers"]["owner"]["dependencies"]["alias"]["version"],
                    SNAPSHOT
                );
                assert!(doc["snapshots"].get(SNAPSHOT).is_some());
                let again = converge(&base, &out, &changes, options).unwrap();
                assert_eq!(
                    out.to_yaml(Default::default()).unwrap(),
                    again.to_yaml(Default::default()).unwrap()
                );
            }
        }
    }
}
