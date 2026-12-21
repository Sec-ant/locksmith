use super::{change, ordinary_retention::shared_suite, parse};
use locksmith::{
    ConflictKind, ConvergeOptions, Lockfile, LockfileError, ValidateOptions, WorkspaceConfig,
    converge,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const SUITE: &str = "suite@1.0.0(browser@1.0.0)";
const OLD_BROWSER: &str = "1.0.0(suite@1.0.0)(tool@1.0.0)";

fn app(tool: &str) -> Value {
    json!({"dependencies":{"suite":"1.0.0","browser":"1.0.0","tool":tool}})
}

fn assert_shared_conflict(error: LockfileError) {
    assert!(
        matches!(&error, LockfileError::Conflicts(conflicts) if conflicts.iter().any(|c|
            c.kind == ConflictKind::SharedDependency && c.path == ["snapshots", SUITE])),
        "{error}"
    );
}

fn check_workspace(output: &Lockfile, mut manifests: BTreeMap<String, Value>) {
    manifests.insert(".".into(), json!({}));
    manifests.insert("stable".into(), json!({"dependencies":{"suite":"1.0.0"}}));
    manifests.insert("app".into(), app("1.1.0"));
    output
        .validate_workspace(
            &manifests,
            &Default::default(),
            &WorkspaceConfig::default(),
            &Default::default(),
            ValidateOptions {
                no_orphans: true,
                ..Default::default()
            },
            |_| Ok(None),
        )
        .unwrap();
}

#[test]
fn an_independent_subtree_can_keep_the_old_tool_but_not_the_retired_browser_binding() {
    let original = shared_suite("1.0.0");
    let before = app("1.0.0");
    let after = app("1.1.0");
    let compat = json!({"dependencies":{"compat":"1.0.0"}});
    let empty = json!({});
    let config = WorkspaceConfig::default();
    let options = ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };

    // The second workspace can retain an old binding or introduce it through a new root.
    for already_present in [false, true] {
        for needs_old_browser in [false, true] {
            let add_compat = |doc: &mut Value| {
                doc["importers"]["legacy"] =
                    json!({"dependencies":{"compat":{"specifier":"1.0.0","version":"1.0.0"}}});
                doc["packages"]["compat@1.0.0"] = original["packages"]["tool@1.0.0"].clone();
                doc["snapshots"]["compat@1.0.0"] = json!({"dependencies":{"tool":"1.0.0"}});
                doc["packages"]["tool@1.0.0"] = original["packages"]["tool@1.0.0"].clone();
                doc["snapshots"]["tool@1.0.0"] = json!({});
                if needs_old_browser {
                    doc["snapshots"]["compat@1.0.0"]["dependencies"]["browser"] =
                        OLD_BROWSER.into();
                    let old = format!("browser@{OLD_BROWSER}");
                    doc["snapshots"][&old] = original["snapshots"][&old].clone();
                }
            };
            let mut base = original.clone();
            base["importers"]["legacy"] = json!({});
            if already_present {
                add_compat(&mut base);
            }
            let mut installed = shared_suite("1.1.0");
            add_compat(&mut installed);
            let (base, installed) = (parse(base), parse(installed));
            let mut changes = vec![change("app", &before, &after)];
            if !already_present {
                changes.push(change("legacy", &empty, &compat));
            }
            let result = converge(&base, &installed, &changes, options);
            if needs_old_browser {
                assert_shared_conflict(result.unwrap_err());
                continue;
            }
            let output = result.unwrap();
            let graph = output.project().unwrap();
            assert_eq!(graph["snapshots"][SUITE]["dependencies"]["tool"], "1.1.0");
            assert_eq!(
                graph["snapshots"][SUITE]["dependencies"]["plugin"],
                "1.0.0(tool@1.1.0)"
            );
            assert_eq!(
                graph["snapshots"]["compat@1.0.0"]["dependencies"]["tool"],
                "1.0.0"
            );
            assert!(
                graph["snapshots"]
                    .get(format!("browser@{OLD_BROWSER}"))
                    .is_none()
            );
            check_workspace(&output, BTreeMap::from([("legacy".into(), compat.clone())]));
            assert!(
                converge(&base, &output, &changes, options)
                    .unwrap()
                    .documents_equal(&output)
            );
        }
    }
}

#[test]
fn a_platform_specific_optional_child_can_follow_a_shared_peer_group() {
    let base = parse(shared_suite("1.0.0"));
    let before = app("1.0.0");
    let after = app("1.1.0");
    let changes = [change("app", &before, &after)];
    let config = WorkspaceConfig::default();
    let options = ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };
    for group in ["dependencies", "optionalDependencies"] {
        let mut donor = shared_suite("1.1.0");
        donor["packages"]["native@1.0.0"] =
            json!({"resolution": {"integrity":"sha512-native"}, "os":["linux"]});
        donor["snapshots"]["tool@1.1.0"][group] = json!({"native":"1.0.0"});
        donor["snapshots"]["native@1.0.0"] = if group == "optionalDependencies" {
            json!({"optional":true})
        } else {
            json!({})
        };
        let installed = parse(donor);
        let result = converge(&base, &installed, &changes, options);
        if group == "dependencies" {
            assert_shared_conflict(result.unwrap_err());
        } else {
            let output = result.unwrap();
            assert!(output.documents_equal(&installed));
            check_workspace(&output, BTreeMap::new());
            assert!(
                converge(&base, &output, &changes, options)
                    .unwrap()
                    .documents_equal(&output)
            );
        }
    }
}

#[test]
fn a_shared_tool_upgrade_can_restore_an_unrelated_child_alongside_an_unchanged_peer_binding() {
    let workspace = |tool: &str, matcher: &str| {
        let mut doc = shared_suite(tool);
        let resolution = doc["packages"]["browser@1.0.0"]["resolution"].clone();
        let deps = &mut doc["snapshots"][SUITE]["dependencies"];
        deps["matcher"] = matcher.into();
        deps["assertions"] = "1.0.0(formatter@1.0.0)".into();
        deps["formatter"] = "1.0.0".into();
        doc["packages"][format!("matcher@{matcher}")] = json!({"resolution":resolution});
        doc["snapshots"][format!("matcher@{matcher}")] = json!({});
        doc["packages"]["formatter@1.0.0"] = json!({"resolution":resolution});
        doc["snapshots"]["formatter@1.0.0"] = json!({});
        doc["packages"]["assertions@1.0.0"] =
            json!({"resolution":resolution,"peerDependencies":{"formatter":"^1"}});
        doc["snapshots"]["assertions@1.0.0(formatter@1.0.0)"] =
            json!({"dependencies":{"formatter":"1.0.0"}});
        parse(doc)
    };
    let baseline = workspace("1.0.0", "2.0.0");
    let installed = workspace("1.1.0", "2.0.1");
    let before = app("1.0.0");
    let after = app("1.1.0");
    let changes = [change("app", &before, &after)];
    let config = WorkspaceConfig::default();
    let options = ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };
    let result = converge(&baseline, &installed, &changes, options).unwrap();
    let expected = workspace("1.1.0", "2.0.0");
    assert!(result.documents_equal(&expected));
    check_workspace(&result, BTreeMap::new());
    assert!(
        converge(&baseline, &result, &changes, options)
            .unwrap()
            .documents_equal(&result)
    );
}

#[test]
fn restoring_a_parsers_local_runtime_preserves_the_reporters_concrete_peer() {
    let workspace = |entry: &str, runtime: &str, reporter_peer: &str| {
        let parser = format!("1.0.0(runtime@{runtime})");
        // With flattened peer suffixes, the reporter has the same key even when
        // parser@1.0.0 was installed against a different runtime.
        let reporter = format!("1.0.0({reporter_peer}@1.0.0)");
        let reporter_provider = if reporter_peer == "parser" {
            parser.as_str()
        } else {
            "1.0.0"
        };
        let graph = super::lock(
            json!({".":{"dependencies":{"entry":{"specifier":entry,"version":entry}}}}),
            json!({
                format!("entry@{entry}"):{"dependencies":{"lint":"1.0.0"}},
                "lint@1.0.0":{"dependencies":{
                    "formatter":"1.0.0","parser":parser,"reporter":reporter,"runtime":runtime}},
                format!("parser@{parser}"):{"dependencies":{"runtime":runtime}},
                format!("reporter@{reporter}"):{"dependencies":{reporter_peer:reporter_provider}},
                "formatter@1.0.0":{}, format!("runtime@{runtime}"): {}
            }),
        );
        let mut doc = graph.project().unwrap().clone();
        doc["packages"]["parser@1.0.0"]["peerDependencies"] = json!({"runtime":"^1"});
        doc["packages"]["reporter@1.0.0"]["peerDependencies"] = json!({reporter_peer:"^1"});
        parse(doc)
    };
    let before = json!({"dependencies":{"entry":"1.0.0"}});
    let after = json!({"dependencies":{"entry":"2.0.0"}});
    let changes = [change(".", &before, &after)];
    for (reporter_peer, expected_runtime) in [("formatter", "1.0.0"), ("parser", "1.1.0")] {
        let base = workspace("1.0.0", "1.0.0", reporter_peer);
        let installed = workspace("2.0.0", "1.1.0", reporter_peer);
        let result = converge(&base, &installed, &changes, Default::default()).unwrap();
        assert!(
            result.documents_equal(&workspace("2.0.0", expected_runtime, reporter_peer)),
            "{reporter_peer}: {}",
            result.to_yaml(Default::default()).unwrap()
        );
        result
            .validate(ValidateOptions {
                no_orphans: true,
                ..Default::default()
            })
            .unwrap();
        assert!(
            converge(&base, &result, &changes, Default::default())
                .unwrap()
                .documents_equal(&result)
        );
    }
}
