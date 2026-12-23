use super::{INTEGRITY, change, parse, shared_suite};
use locksmith::{
    ConflictKind, ConvergeOptions, Lockfile, LockfileError, ManifestChange, WorkspaceConfig,
    converge,
};
use serde_json::{Value, json};

const SUITE: &str = "suite@1.0.0(browser@1.0.0)";
const GROUP: &str = "group@1.0.0(host@1.0.0)";

fn pin(specifier: &str, version: &str) -> Value {
    json!({"specifier": specifier, "version": version})
}

fn app(tool: &str) -> Value {
    json!({"dependencies":{"suite":"1.0.0","browser":"1.0.0","tool":tool}})
}

fn reconcile(
    old: &Lockfile,
    installed: &Lockfile,
    changes: &[ManifestChange<'_>],
) -> Result<Lockfile, LockfileError> {
    converge(
        old,
        installed,
        changes,
        ConvergeOptions {
            configuration: Some(&WorkspaceConfig::default()),
            ..Default::default()
        },
    )
}

fn assert_shared(error: LockfileError, snapshots: &[&str]) {
    let LockfileError::Conflicts(conflicts) = error else {
        panic!("expected shared dependency conflicts, got {error}");
    };
    assert_eq!(conflicts.len(), snapshots.len(), "{conflicts:?}");
    for &key in snapshots {
        assert!(
            conflicts
                .iter()
                .any(|c| c.kind == ConflictKind::SharedDependency && c.path == ["snapshots", key]),
            "{conflicts:?}"
        );
    }
}

fn retained_manifest(entry: &str) -> Value {
    json!({"dependencies":{
        "entry":entry,"suite":"1.0.0","browser":"1.0.0","tool":"^1"
    }})
}

fn retained_workspace(entry: &str, tool: &str) -> Value {
    let mut doc = shared_suite(tool);
    doc["importers"].as_object_mut().unwrap().remove("stable");
    let root = &mut doc["importers"]["app"]["dependencies"];
    root["tool"]["specifier"] = "^1".into();
    let bound = format!("{entry}(suite@1.0.0)");
    root["entry"] = pin(entry, &bound);
    doc["packages"][format!("entry@{entry}")] = json!({
        "resolution":{"integrity":INTEGRITY},"peerDependencies":{"suite":"1"}
    });
    doc["snapshots"][format!("entry@{bound}")] = json!({
        "dependencies":{"suite":"1.0.0(browser@1.0.0)"}
    });
    doc
}

#[test]
fn an_upgraded_consumer_uses_the_retained_importers_complete_peer_assignment() {
    let base = parse(retained_workspace("1.0.0", "1.0.0"));
    let installed = retained_workspace("2.0.0", "1.1.0");
    let before = retained_manifest("1.0.0");
    let after = retained_manifest("2.0.0");
    let changes = [change("app", &before, &after)];
    let out = reconcile(&base, &parse(installed.clone()), &changes).unwrap();
    assert!(out.documents_equal(&parse(retained_workspace("2.0.0", "1.0.0"))));
    let config = WorkspaceConfig::default();
    let configured = converge(
        &base,
        &parse(installed.clone()),
        &changes,
        ConvergeOptions {
            baseline_configuration: Some(&config),
            configuration: Some(&config),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(configured.documents_equal(&out));
    assert!(
        reconcile(&base, &out, &changes)
            .unwrap()
            .documents_equal(&out)
    );

    // The adopter cannot take the retained browser from a different importer.
    let mut indirect = installed.clone();
    let new_manifest = json!({"dependencies":{"entry":"2.0.0"}});
    indirect["importers"]["new"] = json!({"dependencies":{
        "entry":installed["importers"]["app"]["dependencies"]["entry"]
    }});
    let mut owners = changes.to_vec();
    owners.push(ManifestChange {
        importer: "new",
        before: None,
        after: Some(&new_manifest),
    });
    assert_shared(
        reconcile(&base, &parse(indirect), &owners).unwrap_err(),
        &[SUITE],
    );

    // A nearer dependency can supply another concrete browser even when the
    // workspace still pins the retained version directly.
    let mut shadow = installed.clone();
    shadow["packages"]["browser@2.0.0"] = json!({"resolution":{"integrity":INTEGRITY}});
    shadow["snapshots"]["browser@2.0.0"] = json!({});
    shadow["snapshots"]["entry@2.0.0(suite@1.0.0)"]["dependencies"]["browser"] = "2.0.0".into();
    assert_shared(
        reconcile(&base, &parse(shadow), &changes).unwrap_err(),
        &[SUITE],
    );

    // A second adopter supplies a different concrete browser to the same suite key.
    let mut second = installed;
    second["importers"]["new"] = second["importers"]["app"].clone();
    let mut both = changes.to_vec();
    both.push(ManifestChange {
        importer: "new",
        before: None,
        after: Some(&after),
    });
    assert_shared(
        reconcile(&base, &parse(second), &both).unwrap_err(),
        &[SUITE],
    );
}

#[test]
fn a_file_tarball_child_leaves_a_shared_peer_upgrade_in_conflict() {
    let workspace = |tool: &str| {
        let mut doc = shared_suite(tool);
        let packages = doc["packages"].as_object_mut().unwrap();
        let mut plugin = packages.remove("plugin@1.0.0").unwrap();
        plugin["version"] = "1.0.0".into();
        plugin["resolution"]["tarball"] = "file:vendor/plugin.tgz".into();
        packages.insert("plugin@file:vendor/plugin.tgz".into(), plugin);
        let snapshots = doc["snapshots"].as_object_mut().unwrap();
        let body = snapshots
            .remove(&format!("plugin@1.0.0(tool@{tool})"))
            .unwrap();
        let local = format!("file:vendor/plugin.tgz(tool@{tool})");
        snapshots.insert(format!("plugin@{local}"), body);
        doc["snapshots"][SUITE]["dependencies"]["plugin"] = local.into();
        parse(doc)
    };
    let error = reconcile(
        &workspace("1.0.0"),
        &workspace("1.1.0"),
        &[change("app", &app("1.0.0"), &app("1.1.0"))],
    )
    .unwrap_err();
    assert_shared(error, &[SUITE]);
}

#[test]
fn a_cyclic_peer_group_requires_the_same_tool_instance_at_both_consumers() {
    let workspace = |external_tool: &str, suite_tool: &str| {
        let mut doc = shared_suite(external_tool);
        let browser = format!("browser@1.0.0(suite@1.0.0)(tool@{external_tool})");
        doc["snapshots"][browser]["dependencies"]["plugin"] =
            format!("1.0.0(tool@{external_tool})").into();
        let local_plugin = format!("1.0.0(tool@{suite_tool})");
        doc["snapshots"][SUITE]["dependencies"]["tool"] = suite_tool.into();
        doc["snapshots"][SUITE]["dependencies"]["plugin"] = local_plugin.as_str().into();
        doc["packages"][format!("tool@{suite_tool}")] =
            json!({"resolution":{"integrity":INTEGRITY}});
        doc["snapshots"][format!("tool@{suite_tool}")] = json!({});
        doc["snapshots"][format!("plugin@{local_plugin}")] =
            json!({"dependencies":{"tool":suite_tool}});
        parse(doc)
    };
    let before = app("1.0.0");
    let after = app("1.1.0");
    let changes = [change("app", &before, &after)];
    let old = workspace("1.0.0", "1.0.0");
    let agreed = workspace("1.1.0", "1.1.0");
    assert!(
        reconcile(&old, &agreed, &changes)
            .unwrap()
            .documents_equal(&agreed)
    );
    assert_shared(
        reconcile(&old, &workspace("1.1.0", "1.2.0"), &changes).unwrap_err(),
        &[SUITE],
    );
}

fn group_manifest(entry: &str, seed: &str) -> Value {
    json!({"dependencies":{"group":"1.0.0","entry":entry,"host":"1.0.0","seed":seed}})
}

fn external_group(entry: &str, child: &str, seed: &str) -> Value {
    // The flattened group key stays the same when the host binds a different seed.
    let host = format!("1.0.0(seed@{seed})");
    let group = "1.0.0(host@1.0.0)";
    let adapter = format!("{child}(host@1.0.0)");
    let package = json!({"resolution":{"integrity":INTEGRITY}});
    json!({
        "lockfileVersion":"9.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
        "importers":{".":{"dependencies":{
            "group":pin("1.0.0",group),"entry":pin(entry,entry),
            "host":pin("1.0.0",&host),"seed":pin(seed,seed)}}},
        "packages":{
            "group@1.0.0":{"resolution":{"integrity":INTEGRITY},"peerDependencies":{"host":"1.0.0"}},
            format!("child@{child}"):{"resolution":{"integrity":INTEGRITY},"peerDependencies":{"host":"1.0.0"}},
            "host@1.0.0":{"resolution":{"integrity":INTEGRITY},"peerDependencies":{"seed":"*"}},
            format!("entry@{entry}"):package,format!("seed@{seed}"):package},
        "snapshots":{
            GROUP:{"dependencies":{"host":host,"child":adapter}},
            format!("entry@{entry}"):{"dependencies":{"group":group}},
            format!("child@{adapter}"):{"dependencies":{"host":host}},
            format!("host@{host}"):{"dependencies":{"seed":seed}},format!("seed@{seed}"):{}}
    })
}

#[test]
fn a_transitive_peer_name_leaves_a_nested_provider_change_unresolved() {
    let workspace = |entry, child, seed| {
        let mut doc = external_group(entry, child, seed);
        doc["packages"]["group@1.0.0"]
            .as_object_mut()
            .unwrap()
            .remove("peerDependencies");
        let group = &mut doc["snapshots"][GROUP];
        group["dependencies"]
            .as_object_mut()
            .unwrap()
            .remove("host");
        group["transitivePeerDependencies"] = json!(["host"]);
        parse(doc)
    };
    let error = reconcile(
        &workspace("1.0.0", "1.0.0", "1.0.0"),
        &workspace("2.0.0", "1.1.0", "2.0.0"),
        &[change(
            ".",
            &group_manifest("1.0.0", "1.0.0"),
            &group_manifest("2.0.0", "2.0.0"),
        )],
    )
    .unwrap_err();
    assert_shared(error, &[GROUP]);
}

#[test]
fn an_unbound_optional_child_stays_independent_until_its_direct_provider_is_installed() {
    let source = |entry, child: &str, seed, bound: bool| {
        let mut doc = external_group(entry, child, seed);
        doc["packages"][format!("child@{child}")]["peerDependenciesMeta"] =
            json!({"host":{"optional":true}});
        if !bound {
            doc["snapshots"]
                .as_object_mut()
                .unwrap()
                .remove(&format!("child@{child}(host@1.0.0)"));
            doc["snapshots"][format!("child@{child}")] = json!({});
            doc["snapshots"][GROUP]["dependencies"]["child"] = child.into();
        }
        parse(doc)
    };
    let base = source("1.0.0", "1.0.0", "1.0.0", false);
    let before = group_manifest("1.0.0", "1.0.0");
    let after = group_manifest("2.0.0", "2.0.0");
    let changes = [change(".", &before, &after)];
    for bound in [false, true] {
        let installed = source("2.0.0", "1.1.0", "2.0.0", bound);
        let outcome = reconcile(&base, &installed, &changes);
        if bound {
            assert_shared(outcome.unwrap_err(), &[GROUP]);
        } else {
            let result = outcome.unwrap();
            let deps = &result.project().unwrap()["snapshots"][GROUP]["dependencies"];
            assert_eq!(
                deps["host"],
                installed.project().unwrap()["snapshots"][GROUP]["dependencies"]["host"]
            );
            assert_eq!(
                deps["child"],
                base.project().unwrap()["snapshots"][GROUP]["dependencies"]["child"]
            );
            assert!(
                reconcile(&base, &result, &changes)
                    .unwrap()
                    .documents_equal(&result)
            );
        }
    }
}

#[test]
fn a_new_importers_optional_browser_peer_conflicts_with_the_shared_suite() {
    let without_branch = |tool: &str| {
        let mut doc = shared_suite(tool);
        doc["packages"]["browser@1.0.0"]["peerDependencies"]["extra"] = "*".into();
        doc["packages"]["browser@1.0.0"]["peerDependenciesMeta"] =
            json!({"extra":{"optional":true}});
        doc["importers"]["app"]["dependencies"]
            .as_object_mut()
            .unwrap()
            .remove("browser");
        doc["importers"]["branch"] = json!({});
        doc
    };
    let old = parse(without_branch("1.0.0"));
    let mut installed = without_branch("1.1.0");
    let browser = "1.0.0(extra@1.0.0)(suite@1.0.0)(tool@1.1.0)";
    let snapshots = installed["snapshots"].as_object_mut().unwrap();
    let mut body = snapshots
        .remove("browser@1.0.0(suite@1.0.0)(tool@1.1.0)")
        .unwrap();
    body["dependencies"]["extra"] = "1.0.0".into();
    snapshots.insert(format!("browser@{browser}"), body);
    installed["snapshots"][SUITE]["dependencies"]["browser"] = browser.into();
    installed["packages"]["extra@1.0.0"] = json!({"resolution":{"integrity":INTEGRITY}});
    installed["snapshots"]["extra@1.0.0"] = json!({});
    installed["importers"]["branch"] = json!({"dependencies":{
        "browser":pin("1.0.0",browser),"suite":pin("1.0.0","1.0.0(browser@1.0.0)"),
        "extra":pin("1.0.0","1.0.0"),"tool":pin("1.1.0","1.1.0")}});
    let parent = |tool| json!({"dependencies":{"suite":"1.0.0","tool":tool}});
    let branch =
        json!({"dependencies":{"browser":"1.0.0","suite":"1.0.0","extra":"1.0.0","tool":"1.1.0"}});
    let error = reconcile(
        &old,
        &parse(installed),
        &[
            change("app", &parent("1.0.0"), &parent("1.1.0")),
            change("branch", &json!({}), &branch),
        ],
    )
    .unwrap_err();
    assert_shared(error, &[SUITE]);
}

#[test]
fn an_updated_directory_reports_conflicts_for_itself_and_its_shared_parent() {
    let workspace = |tool: &str, leaf: &str| {
        let mut doc = shared_suite(tool);
        doc["snapshots"][SUITE]["dependencies"]["secondary"] = "lib@file:lib".into();
        doc["packages"]["lib@file:lib"] =
            json!({"version":"1.0.0","resolution":{"type":"directory","directory":"lib"}});
        doc["snapshots"]["lib@file:lib"] = json!({"dependencies":{"leaf":leaf}});
        doc["packages"][format!("leaf@{leaf}")] = json!({"resolution":{"integrity":INTEGRITY}});
        doc["snapshots"][format!("leaf@{leaf}")] = json!({});
        doc["importers"]["lib"] = json!({"dependencies":{"leaf":pin(leaf,leaf)}});
        parse(doc)
    };
    let lib = |leaf| json!({"name":"lib","dependencies":{"leaf":leaf}});
    let error = reconcile(
        &workspace("1.0.0", "1.0.0"),
        &workspace("1.1.0", "2.0.0"),
        &[
            change("app", &app("1.0.0"), &app("1.1.0")),
            change("lib", &lib("1.0.0"), &lib("2.0.0")),
        ],
    )
    .unwrap_err();
    assert_shared(error, &[SUITE, "lib@file:lib"]);
}

#[test]
fn moving_an_ordinary_workspace_link_leaves_its_shared_parent_in_conflict() {
    let workspace = |entry: &str, seed: &str, dir: &str| {
        let mut doc = external_group(entry, "1.0.0", seed);
        let deps = &mut doc["snapshots"][GROUP]["dependencies"];
        deps["a-local"] = format!("link:{dir}").into();
        deps["seed"] = seed.into();
        doc["importers"][dir] = json!({});
        parse(doc)
    };
    let member = json!({"name":"a-local","private":true,"dependencies":{}});
    let error = reconcile(
        &workspace("1.0.0", "1.0.0", "old-dir"),
        &workspace("2.0.0", "2.0.0", "new-dir"),
        &[
            change(
                ".",
                &group_manifest("1.0.0", "1.0.0"),
                &group_manifest("2.0.0", "2.0.0"),
            ),
            ManifestChange {
                importer: "old-dir",
                before: Some(&member),
                after: None,
            },
            ManifestChange {
                importer: "new-dir",
                before: None,
                after: Some(&member),
            },
        ],
    )
    .unwrap_err();
    assert_shared(error, &[GROUP]);
}

#[test]
fn a_retained_v13_peer_group_keeps_the_provider_forwarded_below_an_ancestor() {
    let manifest = |entry| json!({"dependencies":{"suite":"1.0.0","browser":"1.0.0","tool":"^1","entry":entry}});
    let workspace = |entry: &str, tool: &str| {
        parse(json!({
            "lockfileVersion":"13.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "projects":{".":{},"app":{"dependencies":{"suite":"1.0.0","browser":"1.0.0","entry":entry,
                "tool":{"specifier":"^1","version":tool}}}},
            "packages":{
                "suite@1.0.0":{"integrity":INTEGRITY,"peerDependencies":{"browser":{"specifier":"1","version":"1.0.0"}},
                    "dependencies":{"tool":tool,"plugin":"1.0.0"}},
                "browser@1.0.0":{"integrity":INTEGRITY,"peerDependencies":{"suite":{"specifier":"1","version":"1.0.0"},
                    "tool":{"version":tool,"below":true}},"dependencies":{"plugin":"1.0.0"}},
                "plugin@1.0.0":{"integrity":INTEGRITY,"peerDependencies":{"tool":{"specifier":"^1","version":tool}}},
                format!("entry@{entry}"):{"integrity":INTEGRITY,"peerDependencies":{"suite":{"specifier":"1","version":"1.0.0"}}},
                format!("tool@{tool}"):{"integrity":INTEGRITY}
            }
        }))
    };
    let old = workspace("1.0.0", "1.0.0");
    let native = workspace("2.0.0", "1.1.0");
    let out = reconcile(
        &old,
        &native,
        &[change("app", &manifest("1.0.0"), &manifest("2.0.0"))],
    )
    .unwrap();
    assert!(out.documents_equal(&workspace("2.0.0", "1.0.0")));
}

#[test]
fn the_peer_alias_must_select_its_own_recorded_provider() {
    let aliased = |entry: &str, tool: &str, root_alias: &str| {
        let mut doc = retained_workspace(entry, tool);
        let mut manifest = retained_manifest(entry);
        manifest["dependencies"]
            .as_object_mut()
            .unwrap()
            .remove("browser");
        manifest["dependencies"][root_alias] = "npm:browser@1".into();
        manifest["dependencies"]["backup"] = "npm:browser@2".into();
        let root = &mut doc["importers"]["app"]["dependencies"];
        let browser = root.as_object_mut().unwrap().remove("browser").unwrap();
        let raw = browser["version"].as_str().unwrap();
        root[root_alias] = pin("npm:browser@1", &format!("browser@{raw}"));
        root["backup"] = pin("npm:browser@2", "browser@2.0.0");
        doc["packages"]["browser@2.0.0"] = json!({"resolution":{"integrity":INTEGRITY}});
        doc["snapshots"]["browser@2.0.0"] = json!({});
        doc["packages"]["suite@1.0.0"]["peerDependencies"] = json!({"viewer":"npm:browser@1"});
        let deps = &mut doc["snapshots"][SUITE]["dependencies"];
        let raw = deps.as_object_mut().unwrap().remove("browser").unwrap();
        deps["viewer"] = format!("browser@{}", raw.as_str().unwrap()).into();
        (parse(doc), manifest)
    };
    for alias in ["viewer", "preview"] {
        let (base, before) = aliased("1.0.0", "1.0.0", alias);
        let (installed, after) = aliased("2.0.0", "1.1.0", alias);
        let result = reconcile(&base, &installed, &[change("app", &before, &after)]);
        if alias == "viewer" {
            let (expected, _) = aliased("2.0.0", "1.0.0", alias);
            assert!(result.unwrap().documents_equal(&expected));
        } else {
            assert_shared(result.unwrap_err(), &[SUITE]);
        }
    }
}

#[test]
fn a_coupled_provider_can_narrow_node_only_within_every_owners_declared_support() {
    let mut old = shared_suite("1.0.0");
    old["packages"]["tool@1.0.0"]["engines"] = json!({"node":"^18 || ^20 || >=22.0.0"});
    let base = parse(old);
    let root = json!({"engines":{"node":">=22.18.0"}});
    let before = app("1.0.0");
    let after = app("1.1.0");
    for (stable_range, platform, accepted) in [
        (None, None, true),
        (Some(">=18.0.0"), None, false),
        (None, Some(("os", "linux")), false),
        (None, Some(("cpu", "x64")), false),
        (None, Some(("libc", "glibc")), false),
    ] {
        let mut installed = shared_suite("1.1.0");
        installed["packages"]["tool@1.1.0"]["engines"] = json!({"node":"^20.19.0 || >=22.12.0"});
        if let Some((field, value)) = platform {
            installed["packages"]["tool@1.1.0"][field] = json!([value]);
        }
        let mut stable = json!({"dependencies":{"suite":"1.0.0"}});
        if let Some(range) = stable_range {
            stable["engines"] = json!({"node":range});
        }
        let changes = [
            change(".", &root, &root),
            change("app", &before, &after),
            change("stable", &stable, &stable),
        ];
        let native = parse(installed);
        let result = reconcile(&base, &native, &changes);
        if accepted {
            let out = result.unwrap();
            assert!(out.documents_equal(&native));
            assert!(
                reconcile(&base, &out, &changes)
                    .unwrap()
                    .documents_equal(&out)
            );
        } else {
            assert_shared(result.unwrap_err(), &[SUITE]);
        }
    }
}

#[test]
fn a_workspace_that_stops_loading_the_shared_parent_does_not_constrain_its_provider() {
    let mut old = shared_suite("1.0.0");
    let mut installed = shared_suite("1.1.0");
    old["packages"]["tool@1.0.0"]["engines"] = json!({"node":">=18"});
    installed["packages"]["tool@1.1.0"]["engines"] = json!({"node":">=22"});
    old["importers"]["former"] = old["importers"]["stable"].clone();
    installed["importers"]["former"] = json!({});
    let root = json!({"engines":{"node":">=22"}});
    let member = json!({"dependencies":{"suite":"1.0.0"}});
    let leaving = json!({"dependencies":{"suite":"1.0.0"},"engines":{"node":">=18"}});
    let after = json!({"engines":{"node":">=18"}});
    let old_app = app("1.0.0");
    let new_app = app("1.1.0");
    let changes = [
        change(".", &root, &root),
        change("app", &old_app, &new_app),
        change("stable", &member, &member),
        change("former", &leaving, &after),
    ];
    let native = parse(installed);
    let out = reconcile(&parse(old), &native, &changes).unwrap();
    assert!(out.documents_equal(&native));
}

#[test]
fn retaining_a_coupled_provider_preserves_the_owners_declared_node_range() {
    let mut old = retained_workspace("1.0.0", "1.0.0");
    old["packages"]["tool@1.0.0"]["engines"] = json!({"node":">=22.0.0"});
    let mut installed = retained_workspace("2.0.0", "1.1.0");
    installed["packages"]["tool@1.1.0"]["engines"] = json!({"node":">=18.0.0"});
    let mut before = retained_manifest("1.0.0");
    let mut after = retained_manifest("2.0.0");
    for manifest in [&mut before, &mut after] {
        manifest["engines"] = json!({"node":">=22.0.0"});
    }
    let changes = [change("app", &before, &after)];
    let base = parse(old);
    let out = reconcile(&base, &parse(installed), &changes).unwrap();
    let mut expected = retained_workspace("2.0.0", "1.0.0");
    expected["packages"]["tool@1.0.0"]["engines"] = json!({"node":">=22.0.0"});
    assert!(out.documents_equal(&parse(expected)));
    assert!(
        reconcile(&base, &out, &changes)
            .unwrap()
            .documents_equal(&out)
    );
}

#[test]
fn a_v13_below_provider_still_observes_its_workspace_owners_node_contract() {
    let lock = |tool: &str, range: &str| {
        parse(json!({
            "lockfileVersion":"13.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "projects":{".":{},"app":{"dependencies":{"suite":"1.0.0","browser":"1.0.0","tool":tool}},
                       "stable":{"dependencies":{"suite":"1.0.0"}},"broad":{"dependencies":{"bridge":"1.0.0"}}},
            "packages":{
                "suite@1.0.0":{"integrity":INTEGRITY,"peerDependencies":{"browser":{"specifier":"1","version":"1.0.0"}},
                    "dependencies":{"tool":tool,"plugin":"1.0.0"}},
                "browser@1.0.0":{"integrity":INTEGRITY,"peerDependencies":{"suite":{"specifier":"1","version":"1.0.0"},
                    "tool":{"version":tool,"below":true}},"dependencies":{"plugin":"1.0.0"}},
                "plugin@1.0.0":{"integrity":INTEGRITY,"peerDependencies":{"tool":{"specifier":"^1","version":tool}}},
                "bridge@1.0.0":{"integrity":INTEGRITY,"peerDependencies":{"suite":{"version":"1.0.0","below":true}}},
                format!("tool@{tool}"):{"integrity":INTEGRITY,"engines":{"node":range}}
            }
        }))
    };
    let base = lock("1.0.0", ">=18");
    let native = lock("1.1.0", ">=22");
    let root = json!({"engines":{"node":">=22"}});
    let stable = json!({"dependencies":{"suite":"1.0.0"}});
    let before = app("1.0.0");
    let after = app("1.1.0");
    for (range, accepted) in [(">=22", true), (">=18", false)] {
        let broad = json!({"dependencies":{"bridge":"1.0.0"},"engines":{"node":range}});
        let changes = [
            change(".", &root, &root),
            change("app", &before, &after),
            change("stable", &stable, &stable),
            change("broad", &broad, &broad),
        ];
        let result = reconcile(&base, &native, &changes);
        if accepted {
            assert!(result.unwrap().documents_equal(&native));
        } else {
            assert_shared(result.unwrap_err(), &[SUITE]);
        }
    }
}
