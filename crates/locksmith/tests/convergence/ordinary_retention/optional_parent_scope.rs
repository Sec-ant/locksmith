use super::super::{change, lock, parse};
use locksmith::{ConflictKind, Lockfile, LockfileError, ValidateOptions, converge};
use serde_json::{Value, json};

fn project(
    installed: bool,
    previously_exposed: bool,
    required: bool,
    consuming_project: bool,
) -> Value {
    let helper = if installed { "1.1.0" } else { "1.0.0" };
    let helper_exposes = installed != previously_exposed;
    let advertises = previously_exposed || installed;
    let mut bodies = json!({
        "shell@1.0.0":{"dependencies":{"plugin":"1.0.0"}},
        "plugin@1.0.0":{"dependencies":{"helper":helper}},
        format!("helper@{helper}"):{},
        "color@5.0.0":{}
    });
    if helper_exposes {
        bodies[format!("helper@{helper}")] =
            json!({"dependencies":{"debug":"4.4.0"},"transitivePeerDependencies":["color"]});
    }
    if previously_exposed {
        // Independently of helper, the parent requires debug on both sides.
        let direct = if installed { "4.4.0" } else { "4.3.7" };
        bodies["plugin@1.0.0"]["dependencies"]["debug"] = direct.into();
        bodies[format!("debug@{direct}")] = json!({});
    }
    if advertises {
        for key in ["plugin@1.0.0", "shell@1.0.0"] {
            bodies[key]["transitivePeerDependencies"] = json!(["color"]);
        }
        bodies["debug@4.4.0"] = json!({});
    }
    let pinned = json!({"dependencies":{"shell":{"specifier":"1.0.0","version":"1.0.0"}}});
    let mut projects = json!({".":{},"stable":pinned,"feature": if installed {pinned.clone()} else {json!({})},
        "tools":{"dependencies":{"palette":{"specifier":"npm:color@5","version":"color@5.0.0"}}}});
    if consuming_project {
        projects["tools"]["dependencies"]["stable"] =
            json!({"specifier":"workspace:*","version":"link:../stable"});
    }
    let graph = lock(projects, bodies);
    let mut doc = graph.project().unwrap().clone();
    for version in ["4.3.7", "4.4.0"] {
        if let Some(pkg) = doc["packages"].get_mut(format!("debug@{version}")) {
            pkg["peerDependencies"] = json!({"color":"*"});
            if !required {
                pkg["peerDependenciesMeta"] = json!({"color":{"optional":true}});
            }
        }
    }
    doc
}

fn adopt_shell(base: &Lockfile, installed: &Lockfile) -> Result<Lockfile, LockfileError> {
    converge(
        base,
        installed,
        &[change(
            "feature",
            &json!({}),
            &json!({"dependencies":{"shell":"1.0.0"}}),
        )],
        Default::default(),
    )
}

fn assert_plugin_conflict(result: Result<Lockfile, LockfileError>) {
    let Err(LockfileError::Conflicts(conflicts)) = result else {
        panic!("expected the shared plugin to conflict, got {result:?}");
    };
    assert!(
        conflicts.iter().any(|conflict| {
            conflict.kind == ConflictKind::SharedDependency
                && conflict.path == ["snapshots", "plugin@1.0.0"]
        }),
        "{conflicts:?}"
    );
}

#[test]
fn an_unrelated_provider_does_not_change_an_optional_peer_on_the_shared_parents_paths() {
    let before = json!({});
    let after = json!({"dependencies":{"shell":"1.0.0"}});
    let changes = [change("feature", &before, &after)];
    for previously_exposed in [false, true] {
        for (required, consuming_project) in [(false, false), (true, false), (false, true)] {
            let baseline = parse(project(
                false,
                previously_exposed,
                required,
                consuming_project,
            ));
            let installed = parse(project(
                true,
                previously_exposed,
                required,
                consuming_project,
            ));
            let result = converge(&baseline, &installed, &changes, Default::default());
            if required || consuming_project {
                assert_plugin_conflict(result);
            } else {
                let output = result.unwrap();
                assert_eq!(
                    output.project().unwrap()["snapshots"],
                    baseline.project().unwrap()["snapshots"]
                );
                assert_eq!(
                    output.project().unwrap()["packages"],
                    baseline.project().unwrap()["packages"]
                );
                output
                    .validate(ValidateOptions {
                        no_orphans: true,
                        ..Default::default()
                    })
                    .unwrap();
                assert!(
                    converge(&baseline, &output, &changes, Default::default())
                        .unwrap()
                        .documents_equal(&output)
                );
            }
        }
    }
}

#[test]
fn a_new_ancestor_keeps_an_inherited_name_only_with_a_surviving_consumer() {
    let baseline = parse(project(false, false, false, false));
    let before = json!({});
    let after = json!({"dependencies":{"app":"2.0.0"}});
    let changes = [change("feature", &before, &after)];
    for independent in [false, true] {
        let mut doc = project(true, false, false, false);
        doc["importers"]["feature"] =
            json!({"dependencies":{"app":{"specifier":"2.0.0","version":"2.0.0"}}});
        doc["packages"]["app@2.0.0"] = doc["packages"]["shell@1.0.0"].clone();
        doc["snapshots"]["app@2.0.0"] =
            json!({"dependencies":{"shell":"1.0.0"},"transitivePeerDependencies":["color"]});
        if independent {
            doc["snapshots"]["app@2.0.0"]["dependencies"]["debug"] = "4.4.0".into();
        }
        let result = converge(&baseline, &parse(doc), &changes, Default::default());
        if independent {
            let output = result.unwrap();
            let snapshots = &output.project().unwrap()["snapshots"];
            assert_eq!(
                snapshots["app@2.0.0"]["transitivePeerDependencies"],
                json!(["color"])
            );
            assert!(
                snapshots["shell@1.0.0"]
                    .get("transitivePeerDependencies")
                    .is_none()
            );
            assert_eq!(snapshots["plugin@1.0.0"]["dependencies"]["helper"], "1.0.0");
        } else {
            assert_plugin_conflict(result);
        }
    }
}

#[test]
fn root_peer_inheritance_controls_whether_the_unbound_child_can_be_retained() {
    let make = |installed| {
        let mut doc = project(installed, false, false, false);
        doc["importers"]["."] = doc["importers"]["tools"].clone();
        doc["importers"].as_object_mut().unwrap().remove("tools");
        parse(doc)
    };
    let baseline = make(false);
    let installed = make(true);
    let before = json!({});
    let after = json!({"dependencies":{"shell":"1.0.0"}});
    for inherits in [false, true] {
        let mut config = locksmith::WorkspaceConfig::default();
        config.resolution.workspace_root_peers = inherits;
        let result = converge(
            &baseline,
            &installed,
            &[change("feature", &before, &after)],
            locksmith::ConvergeOptions {
                configuration: Some(&config),
                ..Default::default()
            },
        );
        if inherits {
            assert_plugin_conflict(result);
        } else {
            assert_eq!(
                result.unwrap().project().unwrap()["snapshots"],
                baseline.project().unwrap()["snapshots"]
            );
        }
    }
}

#[test]
fn an_alias_next_to_a_shared_ancestor_supplies_its_optional_peer() {
    let make = |installed| {
        let mut doc = project(installed, false, false, false);
        doc["snapshots"]["shell@1.0.0"]["dependencies"]["palette"] = "color@5.0.0".into();
        parse(doc)
    };
    let result = adopt_shell(&make(false), &make(true));
    assert_plugin_conflict(result);
}

#[test]
fn a_mutable_directory_cannot_witness_an_unbound_optional_peer() {
    let baseline = parse(project(false, false, false, false));
    let mut doc = project(true, false, false, false);
    let mut debug = doc["packages"]
        .as_object_mut()
        .unwrap()
        .remove("debug@4.4.0")
        .unwrap();
    debug["resolution"] = json!({"type":"directory","directory":"debug"});
    debug["version"] = "4.4.0".into();
    doc["packages"]["debug@file:debug"] = debug;
    doc["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("debug@4.4.0");
    doc["snapshots"]["debug@file:debug"] = json!({});
    doc["snapshots"]["helper@1.1.0"]["dependencies"]["debug"] = "file:debug".into();
    let result = adopt_shell(&baseline, &parse(doc));
    assert_plugin_conflict(result);
}

#[test]
fn a_provider_reaches_the_shared_parent_through_a_link_and_a_directory_dependency() {
    let make = |installed, linked| {
        let mut doc = project(installed, true, false, false);
        doc["importers"]["stable"]["dependencies"]["plugin"] =
            json!({"specifier":"1.0.0","version":"1.0.0"});
        doc["packages"]["stable@file:stable"] =
            json!({"resolution":{"type":"directory","directory":"stable"},"version":"1.0.0"});
        doc["snapshots"]["stable@file:stable"] = json!({
            "dependencies":{"shell":"1.0.0","plugin":"1.0.0"},
            "transitivePeerDependencies":["color"]
        });
        doc["importers"]["preview"] = json!({
            "dependencies":{"stable":{"specifier":"file:../stable","version":"file:stable"}}
        });
        if linked {
            doc["importers"]["tools"]["dependencies"]["preview"] =
                json!({"specifier":"workspace:*","version":"link:../preview"});
        }
        parse(doc)
    };
    for linked in [false, true] {
        let baseline = make(false, linked);
        let result = adopt_shell(&baseline, &make(true, linked));
        if linked {
            assert_plugin_conflict(result);
        } else {
            assert_eq!(
                result.unwrap().project().unwrap()["snapshots"],
                baseline.project().unwrap()["snapshots"]
            );
        }
    }
}

#[test]
fn an_unpinned_sibling_prevents_restoring_a_shared_snapshot_or_its_changed_ancestor() {
    for parent in ["plugin@1.0.0", "shell@1.0.0"] {
        let make = |installed| {
            let mut doc = project(installed, false, false, false);
            doc["packages"]["theme@file:theme"] =
                json!({"resolution":{"type":"directory","directory":"theme"},"version":"1.0.0"});
            doc["snapshots"]["theme@file:theme"] = json!({});
            doc["snapshots"][parent]["dependencies"]["theme"] = "file:theme".into();
            parse(doc)
        };
        let result = adopt_shell(&make(false), &make(true));
        assert_plugin_conflict(result);
    }
}

#[test]
fn a_v13_binding_below_a_sibling_is_evidence_for_that_peer_only() {
    let make = |installed, peer| {
        let helper = if installed { "1.1.0" } else { "1.0.0" };
        let shell = json!({"dependencies":{"shell":"1.0.0"}});
        let mut doc = json!({
            "lockfileVersion":"13.0",
            "projects":{".":{},"stable":shell,"feature":if installed {shell.clone()} else {json!({})},
                "tools":{"dependencies":{"color":"5.0.0","logger":"1.0.0"}}},
            "packages":{
                "color@5.0.0":{"integrity":"sha512-color"},
                "logger@1.0.0":{"integrity":"sha512-logger"},
                "shell@1.0.0":{"integrity":"sha512-shell","dependencies":{"plugin":"1.0.0","adapter":"1.0.0"}},
                "adapter@1.0.0":{"integrity":"sha512-adapter"},
                "plugin@1.0.0":{"integrity":"sha512-plugin","dependencies":{"helper":helper}},
                format!("helper@{helper}"):{"integrity":"sha512-helper"}
            }
        });
        let bound = if peer == "color" { "5.0.0" } else { "1.0.0" };
        doc["packages"]["shell@1.0.0"]["peerDependencies"][peer] =
            json!({"below":true,"version":bound});
        doc["packages"]["adapter@1.0.0"]["peerDependencies"][peer] =
            json!({"specifier":"*","version":bound});
        if installed {
            doc["packages"][format!("helper@{helper}")]["dependencies"] = json!({"debug":"4.4.0"});
            doc["packages"]["debug@4.4.0"] = json!({"integrity":"sha512-debug","peerDependencies":{"color":{"specifier":"*","optional":true}}});
        }
        parse(doc)
    };
    for peer in ["logger", "color"] {
        let baseline = make(false, peer);
        let result = adopt_shell(&baseline, &make(true, peer));
        if peer == "color" {
            assert_plugin_conflict(result);
        } else {
            assert_eq!(
                result.unwrap().project().unwrap()["snapshots"],
                baseline.project().unwrap()["snapshots"]
            );
        }
    }
}

#[test]
fn an_optional_peer_on_one_edge_does_not_explain_another_peers_removal() {
    let make = |installed| {
        let mut doc = project(installed, false, false, false);
        doc["snapshots"]["plugin@1.0.0"]["dependencies"]["reporter"] = "1.0.0".into();
        doc["packages"]["reporter@1.0.0"] = json!({"resolution":{"integrity":"sha512-reporter"}});
        let reader = if installed { "2.0.0" } else { "1.0.0" };
        doc["snapshots"]["reporter@1.0.0"] = json!({"dependencies":{"reader":reader}});
        doc["packages"][format!("reader@{reader}")] =
            json!({"resolution":{"integrity":"sha512-reader"}});
        doc["snapshots"][format!("reader@{reader}")] = json!({});
        if !installed {
            doc["packages"]["reader@1.0.0"]["peerDependencies"] = json!({"logger":"*"});
            doc["packages"]["reader@1.0.0"]["peerDependenciesMeta"] =
                json!({"logger":{"optional":true}});
            for key in ["reporter@1.0.0", "plugin@1.0.0", "shell@1.0.0"] {
                doc["snapshots"][key]["transitivePeerDependencies"] = json!(["logger"]);
            }
        }
        parse(doc)
    };
    let result = adopt_shell(&make(false), &make(true));
    assert_plugin_conflict(result);
}

#[test]
fn a_workspace_link_cannot_witness_the_old_release_of_an_optional_child() {
    let mut doc = project(false, false, false, false);
    doc["snapshots"]["plugin@1.0.0"]["dependencies"]["helper"] = "link:../helper".into();
    doc["packages"]
        .as_object_mut()
        .unwrap()
        .remove("helper@1.0.0");
    doc["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("helper@1.0.0");
    let result = adopt_shell(&parse(doc), &parse(project(true, false, false, false)));
    assert_plugin_conflict(result);
}

#[test]
fn a_retained_publish_directory_exposes_a_provider_only_in_the_assembled_workspace() {
    let make = |installed| {
        let mut doc = project(installed, false, false, false);
        doc["importers"]["feature"]["publishDirectory"] = "dist".into();
        let version = if installed {
            "1.0.0"
        } else {
            "file:feature/dist"
        };
        doc["importers"]["tools"]["dependencies"]["feature"] =
            json!({"specifier":"^1","version":version});
        let key = format!("feature@{version}");
        doc["packages"][&key] = if installed {
            json!({"resolution":{"integrity":"sha512-feature"}})
        } else {
            json!({"version":"1.0.0","resolution":{"type":"directory","directory":"feature/dist"}})
        };
        doc["snapshots"][&key] = json!({});
        parse(doc)
    };
    let before = json!({"publishConfig":{"directory":"dist"}});
    let after = json!({"publishConfig":{"directory":"dist"},"dependencies":{"shell":"1.0.0"}});
    let result = converge(
        &make(false),
        &make(true),
        &[change("feature", &before, &after)],
        Default::default(),
    );
    assert_plugin_conflict(result);
}

#[test]
fn reusing_an_existing_ancestor_requires_its_original_peer_interface() {
    let app = json!({"dependencies":{"app":{"specifier":"2.0.0","version":"2.0.0"}}});
    let make = |installed| {
        let mut doc = project(installed, false, false, false);
        let owner = if installed { "feature" } else { "old" };
        doc["importers"][owner] = app.clone();
        doc["packages"]["app@2.0.0"] = json!({"resolution":{"integrity":"sha512-app"}});
        doc["snapshots"]["app@2.0.0"] = json!({"dependencies":{"shell":"1.0.0"}});
        if installed {
            doc["importers"]["old"] = json!({});
            doc["snapshots"]["app@2.0.0"]["transitivePeerDependencies"] = json!(["color"]);
        }
        parse(doc)
    };
    let before = json!({});
    let after = json!({"dependencies":{"app":"2.0.0"}});
    let changes = [
        change("feature", &before, &after),
        change("old", &after, &before),
    ];
    let result = converge(&make(false), &make(true), &changes, Default::default());
    assert_plugin_conflict(result);
}
