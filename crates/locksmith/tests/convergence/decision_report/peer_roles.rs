//! A direct peer and a forwarded peer can identify the same provider.
//! An ordinary fallback can coexist with a different forwarded provider.
use super::*;
use locksmith::{PeerRules, inspect};

fn native(wrapper: &str, role: Value) -> (Lockfile, Value) {
    let manifest = json!({"dependencies":{"wrapper":wrapper}});
    let mut package = role;
    package["integrity"] = "sha512-wrapper".into();
    package["dependencies"]["inner"] = "1.0.0".into();
    let doc = json!({
        "lockfileVersion":"13.0",
        "settings":{"autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":true,
            "dedupePeerDependents":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":false},
        "projects":{".":manifest,"anchor":{"dependencies":{"widget":"2.0.0"}}},
        "packages":{
            format!("wrapper@{wrapper}"):package,
            "inner@1.0.0":{"integrity":"sha512-inner","peerDependencies":{
                "widget":{"specifier":"*","version":"1.0.0"},"extra":{"specifier":"*","optional":true}
            }},
            "widget@1.0.0":{"integrity":"sha512-one"},
            "widget@2.0.0":{"integrity":"sha512-two"}
        }
    });
    (parse(doc), manifest)
}

fn forwarded(provider: &str) -> Value {
    json!({"peerDependencies":{"widget":{"below":true,"version":provider}}})
}

#[test]
fn migrating_the_same_direct_and_forwarded_peers_changes_no_snapshot() {
    let (compact, manifest) = native("1.0.0", forwarded("1.0.0"));
    let legacy = parse(json!({
        "lockfileVersion":"9.0",
        "importers":{
            ".":{"dependencies":{"wrapper":{"specifier":"1.0.0","version":"1.0.0(widget@1.0.0)"}}},
            "anchor":{"dependencies":{"widget":{"specifier":"2.0.0","version":"2.0.0"}}}
        },
        "packages":{
            "wrapper@1.0.0":{"resolution":{"integrity":"sha512-wrapper"}},
            "inner@1.0.0":{"resolution":{"integrity":"sha512-inner"},"peerDependencies":{"widget":"*","extra":"*"},
                "peerDependenciesMeta":{"extra":{"optional":true}}},
            "widget@1.0.0":{"resolution":{"integrity":"sha512-one"}},
            "widget@2.0.0":{"resolution":{"integrity":"sha512-two"}}
        },
        "snapshots":{
            "wrapper@1.0.0(widget@1.0.0)":{"dependencies":{"inner":"1.0.0(widget@1.0.0)"},"transitivePeerDependencies":["extra","widget"]},
            "inner@1.0.0(widget@1.0.0)":{"dependencies":{"widget":"1.0.0"}},
            "widget@1.0.0":{},"widget@2.0.0":{}
        }
    }));
    let anchor = json!({"dependencies":{"widget":"2.0.0"}});
    let edits = [
        change(".", &manifest, &manifest),
        change("anchor", &anchor, &anchor),
    ];
    let config = WorkspaceConfig::default();
    let options = ConvergeOptions {
        baseline_configuration: Some(&config),
        configuration: Some(&config),
        ..Default::default()
    };
    for (base, installed) in [(&compact, &legacy), (&legacy, &compact)] {
        let plan = Convergence::new(base, installed, &edits, options)
            .plan()
            .unwrap();
        for delta in [&plan.report.installed, &plan.report.converged] {
            assert_eq!(delta.snapshot_changes, 0);
            assert_eq!(delta.peer_rebindings, 0);
            assert_eq!(delta.role_changes, 0);
        }
        assert!(plan.report.groups.is_empty(), "{:?}", plan.report.groups);
    }
}

#[test]
fn losing_a_fallback_does_not_rebind_the_forwarded_peer() {
    let mut both = forwarded("1.0.0");
    both["dependencies"]["widget"] = "2.0.0".into();
    let below = forwarded("1.0.0");
    let direct = json!({"peerDependencies":{"widget":{"specifier":"*","version":"1.0.0"}}});
    let ordinary = json!({"dependencies":{"widget":"1.0.0"}});
    for (first, second, changes) in [
        (&both, &below, 0),
        (&both, &direct, 1),
        (&direct, &below, 1),
        (&direct, &ordinary, 1),
    ] {
        for (a, b) in [(first, second), (second, first)] {
            let (base, before) = native("1.0.0", a.clone());
            let (candidate, after) = native("2.0.0", b.clone());
            let plan = Convergence::new(
                &base,
                &candidate,
                &[change(".", &before, &after)],
                Default::default(),
            )
            .plan()
            .unwrap();
            for delta in [&plan.report.installed, &plan.report.converged] {
                assert_eq!(delta.peer_rebindings, 0, "{a} -> {b}");
                assert_eq!(delta.role_changes, changes, "{a} -> {b}");
            }
            let decisions = &plan.report.groups[0].decisions;
            if changes == 0 {
                assert!(
                    !decisions
                        .iter()
                        .any(|d| d.path.iter().any(|part| part == "below"))
                );
                assert!(
                    decisions
                        .iter()
                        .any(|d| d.path.ends_with(&["dependencies".into(), "widget".into()]))
                );
            } else {
                assert!(decisions.iter().any(|d| d.path.last().unwrap() == "role"));
            }
        }
    }
}

#[test]
fn switching_a_forwarded_provider_counts_one_rebinding() {
    let (base, before) = native("1.0.0", forwarded("1.0.0"));
    let (candidate, after) = native("2.0.0", forwarded("2.0.0"));
    let report = Convergence::new(
        &base,
        &candidate,
        &[change(".", &before, &after)],
        Default::default(),
    )
    .plan()
    .unwrap()
    .report;
    assert_eq!(report.converged.peer_rebindings, 1);
    assert_eq!(report.converged.role_changes, 0);
    let binding = report.groups[0]
        .decisions
        .iter()
        .find(|d| d.path.ends_with(&["below".into(), "widget".into()]))
        .unwrap();
    assert_eq!(binding.baseline.as_deref(), Some("widget@1.0.0"));
    assert_eq!(binding.converged.as_deref(), Some("widget@2.0.0"));
}

#[test]
fn independent_forwarded_instances_are_reachable_in_both_reports() {
    let make = |integrity: &str, forwarded: &str| {
        parse(json!({
            "lockfileVersion":"13.0",
            "settings":{"autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":true,
                "dedupePeerDependents":true,"dedupePeers":true,"excludeLinksFromLockfile":false,
                "linkWorkspacePackages":false},
            "projects":{
                "reader":{"dependencies":{"mid":"1.0.0","engine":"2.0.0"}},
                "viewer":{"dependencies":{"bridge":"1.0.0","engine":"2.0.0"}},
                "owner":{"dependencies":{"widget":"1.0.0","engine":"1.0.0"}}
            },
            "packages":{
                "bridge@1.0.0":{"integrity":"sha512-bridge","dependencies":{"mid":"1.0.0"},
                    "peerDependencies":{"widget":{"version":"1.0.0","below":true,"with":{"engine":forwarded}}}},
                "mid@1.0.0":{"integrity":"sha512-mid",
                    "peerDependencies":{"widget":{"version":"1.0.0","specifier":"^1","with":{"engine":"2.0.0"}}}},
                "widget@1.0.0":{"integrity":"sha512-widget","peerDependencies":{"engine":"^2"},
                    "snapshots":[{"peerDependencies":{"engine":{"version":"1.0.0"}}},
                                 {"peerDependencies":{"engine":{"version":"2.0.0"}}}]},
                "engine@1.0.0":{"integrity":integrity},"engine@2.0.0":{"integrity":"sha512-two"}
            }
        }))
    };
    let base = make("sha512-before", "1.0.0");
    let installed = make("sha512-after", "1.0.0");
    let plan = Convergence::new(&base, &installed, &[], Default::default())
        .plan()
        .unwrap();
    assert_eq!(
        plan.report.installed.additional_workspaces,
        ["owner", "viewer"]
    );
    let findings = inspect(&installed, &PeerRules::default(), None).unwrap();
    let issue = findings
        .peers
        .iter()
        .find(|f| f.requirement.peer == "engine")
        .unwrap();
    assert_eq!(issue.direct_workspaces, ["owner"]);
    assert_eq!(issue.reachable_workspaces, ["owner", "viewer"]);

    // The bridge key stays flat. Only its selected concrete widget changes.
    let redirected = make("sha512-before", "2.0.0");
    let delta = Convergence::new(&base, &redirected, &[], Default::default())
        .plan()
        .unwrap()
        .report
        .installed;
    assert_eq!(delta.snapshot_changes, 1);
    assert_eq!(delta.peer_rebindings, 1);
    assert_eq!(delta.additional_workspaces, ["viewer"]);
}

#[test]
fn a_real_role_change_under_one_instance_key_still_changes_the_snapshot() {
    let (base, _) = native("1.0.0", forwarded("1.0.0"));
    let (candidate, _) = native(
        "1.0.0",
        json!({"peerDependencies":{"widget":{"specifier":"*","version":"1.0.0"}}}),
    );
    let report = Convergence::new(&base, &candidate, &[], Default::default())
        .plan()
        .unwrap()
        .report;
    assert_eq!(report.installed.snapshot_changes, 1);
    assert_eq!(report.installed.role_changes, 1);
    assert_eq!(report.installed.peer_rebindings, 0);
    assert_eq!(report.converged, Default::default());
    let change = report
        .groups
        .iter()
        .flat_map(|g| &g.decisions)
        .find(|d| d.path.last().unwrap() == "role")
        .unwrap();
    assert_eq!(change.baseline.as_deref(), Some("below"));
    assert_eq!(change.installed.as_deref(), Some("peer"));
    assert_eq!(change.kind, DecisionKind::Restored);
}

#[test]
fn v9_transitive_peer_names_are_metadata_even_without_a_concrete_binding() {
    let make = |names: &[&str]| {
        let mut wrapper = json!({"dependencies":{"reader":"1.0.0"}});
        if !names.is_empty() {
            wrapper["transitivePeerDependencies"] = json!(names);
        }
        parse(json!({
            "lockfileVersion":"9.0",
            "importers":{".":{"dependencies":{"wrapper":{"specifier":"1.0.0","version":"1.0.0"}}}},
            "packages":{"wrapper@1.0.0":{"resolution":{"integrity":"sha512-wrapper"}},
                "reader@1.0.0":{"resolution":{"integrity":"sha512-reader"},
                    "peerDependencies":{"first":"*","second":"*"},
                    "peerDependenciesMeta":{"first":{"optional":true},"second":{"optional":true}}}},
            "snapshots":{"wrapper@1.0.0":wrapper,"reader@1.0.0":{}}
        }))
    };
    let both = make(&["first", "second"]);
    let missing = make(&[]);
    for (before, after) in [(&both, &missing), (&missing, &both)] {
        let plan = Convergence::new(before, after, &[], Default::default())
            .plan()
            .unwrap();
        assert_eq!(plan.report.installed.snapshot_changes, 1);
        assert_eq!(plan.report.installed.peer_rebindings, 0);
        assert_eq!(plan.report.converged.snapshot_changes, 0);
        assert!(
            plan.report
                .groups
                .iter()
                .flat_map(|g| &g.decisions)
                .any(
                    |d| d.path == ["snapshots", "wrapper@1.0.0", "transitivePeerDependencies"]
                        && d.kind == DecisionKind::Restored
                        && d.installed != d.baseline
                        && d.converged == d.baseline
                )
        );
    }
    let reversed = make(&["second", "first"]);
    let plan = Convergence::new(&both, &reversed, &[], Default::default())
        .plan()
        .unwrap();
    assert_eq!(plan.report.installed.peer_rebindings, 0);
}
