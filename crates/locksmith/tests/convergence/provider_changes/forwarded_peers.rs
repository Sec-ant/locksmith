use super::{change, parse};
use locksmith::{
    ConvergeOptions, ConvergeStrategy, Convergence, Lockfile, ValidateOptions, Value,
    WorkspaceConfig, converge,
};
use serde_json::json;

// pnpm 12.30 flattens the widget's engine out of its consumers' keys with
// dedupePeers. The concrete widget still changes when the engine moves.
fn workspace(engine: &str, leaf: &str, depth: usize, explicit: bool) -> (Lockfile, Value) {
    let mut manifest = json!({"dependencies":{"app":"1.0.0","engine":engine,"leaf":"^1"}});
    if explicit {
        manifest["dependencies"]["widget"] = "1.0.0".into();
    }
    let mut project = manifest.clone();
    project["dependencies"]["leaf"] = json!({"specifier":"^1","version":leaf});
    let mut packages = json!({
        format!("engine@{engine}"):{"integrity":format!("sha512-engine-{engine}")},
        format!("leaf@{leaf}"):{"integrity":format!("sha512-leaf-{leaf}")},
        "widget@1.0.0":{"integrity":"sha512-widget","peerDependencies":{
            "engine":{"specifier":"*","version":engine}
        }}
    });
    let mut parent = "app".to_owned();
    for level in 0..depth {
        let child = format!("layer-{level}");
        packages[format!("{parent}@1.0.0")] = json!({
            "integrity":format!("sha512-{parent}"),"dependencies":{&child:"1.0.0"},
            "peerDependencies":{"widget":{"version":"1.0.0","below":true}}
        });
        parent = child;
    }
    packages[format!("{parent}@1.0.0")] = json!({
        "integrity":format!("sha512-{parent}"),
        "peerDependencies":{"widget":{"specifier":"^1","version":"1.0.0"}}
    });
    let lock = parse(json!({
        "lockfileVersion":"13.0",
        "settings":{
            "autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":true,
            "dedupePeerDependents":true,"dedupePeers":true,"excludeLinksFromLockfile":false,
            "linkWorkspacePackages":false
        },
        "projects":{".":project},"packages":packages
    }));
    (lock, manifest)
}

#[test]
fn a_flattened_widget_keeps_its_engine_through_direct_and_forwarded_peers() {
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"},"dedupePeers":true}),
        &"12.30.1".parse().unwrap(),
    )
    .unwrap();
    for depth in [1, 0, 3] {
        for explicit in [false, true] {
            let (base, before) = workspace("1.0.0", "1.0.0", depth, explicit);
            let (installed, after) = workspace("2.0.0", "1.1.0", depth, explicit);
            let (expected, _) = workspace("2.0.0", "1.0.0", depth, explicit);
            let edits = [change(".", &before, &after)];
            let options = ConvergeOptions {
                baseline_configuration: Some(&config),
                configuration: Some(&config),
                no_orphans: true,
                ..Default::default()
            };
            let out = converge(&base, &installed, &edits, options).unwrap();
            let rendered = out.to_yaml(Default::default()).unwrap();
            let parsed = Lockfile::parse(&rendered).unwrap();
            assert!(
                out.documents_equal(&expected),
                "depth={depth}, explicit={explicit}"
            );
            assert!(out.documents_equal(&parsed));
            parsed
                .validate(ValidateOptions {
                    no_orphans: true,
                    ..Default::default()
                })
                .unwrap();
            let repeated = converge(&base, &parsed, &edits, options).unwrap();
            assert!(repeated.documents_equal(&out));
        }
    }
}

// pnpm 12.30 can select widget(engine 1) for the flattened Below role
// independently of the widget(engine 2) selected by the direct reader.
// Removing one owner changes how the bare wire version is interpreted.
fn independent(owner: Option<&str>, bridge_engine: Option<&str>) -> (Lockfile, Value, Value) {
    let mut a = json!({"dependencies":{"engine":"1.0.0","widget":"0.9.0"}});
    let d = if owner == Some("d") {
        json!({"dependencies":{"engine":"1.0.0","widget":"1.0.0"}})
    } else {
        json!({})
    };
    let mut doc = json!({
        "lockfileVersion":"13.0",
        "settings":{
            "autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":true,
            "dedupePeerDependents":true,"dedupePeers":true,"excludeLinksFromLockfile":false,
            "linkWorkspacePackages":false
        },
        "projects":{
            ".":{}, "a":a, "d":d,
            "b":{"dependencies":{"widget":"1.1.0","engine":"1.0.0"}},
            "c":{"dependencies":{"bridge":"1.0.0","engine":"2.0.0"}}
        },
        "packages":{
            "engine@1.0.0":{"integrity":"sha512-one"},
            "engine@2.0.0":{"integrity":"sha512-two"},
            "bridge@1.0.0":{"integrity":"sha512-bridge","dependencies":{"mid":"1.0.0"},
                "peerDependencies":{"widget":{"version":"1.0.0","below":true}}},
            "mid@1.0.0":{"integrity":"sha512-mid",
                "peerDependencies":{"widget":{"version":"1.0.0","specifier":"1.0.0"}}},
            "widget@1.0.0":{"integrity":"sha512-widget",
                "peerDependencies":{"engine":{"specifier":"*","version":"2.0.0"}}},
            "widget@1.1.0":{"integrity":"sha512-new",
                "peerDependencies":{"engine":{"specifier":"*","version":"1.0.0"}}}
        }
    });
    if owner == Some("a") {
        a["dependencies"]["widget"] = "^1.0.0".into();
        doc["projects"]["a"]["dependencies"]["widget"] =
            json!({"specifier":"^1.0.0","version":"1.0.0"});
    } else {
        doc["packages"]["widget@0.9.0"] = json!({"integrity":"sha512-old",
            "peerDependencies":{"engine":{"specifier":"*","version":"1.0.0"}}});
    }
    if owner.is_some() {
        doc["packages"]["mid@1.0.0"]["peerDependencies"]["widget"]["with"] =
            json!({"engine":"2.0.0"});
        let widget = &mut doc["packages"]["widget@1.0.0"];
        widget["peerDependencies"]["engine"] = "*".into();
        widget["snapshots"] = json!([
            {"peerDependencies":{"engine":{"version":"1.0.0"}}},
            {"peerDependencies":{"engine":{"version":"2.0.0"}}}
        ]);
    }
    if let Some(engine) = bridge_engine {
        doc["packages"]["bridge@1.0.0"]["peerDependencies"]["widget"]["with"] =
            json!({"engine":engine});
    }
    (parse(doc), a, d)
}

#[test]
fn removing_the_last_owner_uses_the_installed_below_selection() {
    let (base, _, before) = independent(Some("d"), None);
    let (installed, _, after) = independent(None, None);
    let result = converge(
        &base,
        &installed,
        &[change("d", &before, &after)],
        Default::default(),
    )
    .unwrap();
    let parsed = Lockfile::parse(&result.to_yaml(Default::default()).unwrap()).unwrap();
    assert!(result.documents_equal(&installed));
    assert!(parsed.documents_equal(&installed));
}

#[test]
fn a_live_independent_below_selection_does_not_follow_a_direct_reader() {
    let (base, a, d) = independent(Some("d"), None);
    let (installed, next_a, next_d) = independent(Some("a"), Some("2.0.0"));
    let (expected, _, _) = independent(Some("a"), Some("1.0.0"));
    let edits = [change("a", &a, &next_a), change("d", &d, &next_d)];
    let out = converge(&base, &installed, &edits, Default::default()).unwrap();
    let parsed = Lockfile::parse(&out.to_yaml(Default::default()).unwrap()).unwrap();
    assert!(out.documents_equal(&expected));
    assert!(parsed.documents_equal(&expected));
}

#[test]
fn stable_keeps_the_last_root_of_an_independent_below_selection() {
    let (base, a, d) = independent(Some("d"), None);
    let (installed, next_a, next_d) = independent(Some("a"), None);
    let edits = [change("a", &a, &next_a), change("d", &d, &next_d)];
    let plan = Convergence::new(
        &base,
        &installed,
        &edits,
        ConvergeOptions {
            no_orphans: true,
            ..Default::default()
        },
    )
    .strategy(ConvergeStrategy::Stable)
    .plan()
    .unwrap();
    let parsed = Lockfile::parse(&plan.lockfile.to_yaml(Default::default()).unwrap()).unwrap();
    assert!(plan.lockfile.documents_equal(&installed));
    assert!(parsed.documents_equal(&installed));
}
