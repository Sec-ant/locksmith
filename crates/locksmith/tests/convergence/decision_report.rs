//! A plan must account for the installation as well as the accepted graph.
//! Aggregate counts or an installed-to-result text diff cannot explain both.
mod peer_roles;

use super::*;
use locksmith::{
    ConvergeOptions, ConvergeStrategy, Convergence, DecisionKind, RegistryMetadata, WorkspaceConfig,
};

fn provider_graph(primary: &str) -> (Lockfile, Value) {
    let specifier = if primary == "0.9.0" {
        primary
    } else {
        "^1.0.0"
    };
    let manifest = json!({"dependencies":{"host":specifier,"wrapper":"1.0.0"}});
    let mut importers = json!({".":{}});
    let mut snapshots = json!({});
    for (id, spec, host) in [
        ("a", specifier, primary),
        ("b", "^1.0.0", "1.0.0"),
        ("c", "1.1.0", "1.1.0"),
    ] {
        let reference = format!("1.0.0(host@{host})");
        importers[id] = json!({"dependencies":{
            "host":{"specifier":spec,"version":host},
            "wrapper":{"specifier":"1.0.0","version":reference}
        }});
        snapshots[format!("host@{host}")] = json!({});
        snapshots[format!("wrapper@{reference}")] = json!({
            "dependencies":{"plugin":reference},"transitivePeerDependencies":["host"]
        });
        snapshots[format!("plugin@{reference}")] = json!({"dependencies":{"host":host}});
    }
    let mut project = lock(importers, snapshots).project().unwrap().clone();
    project["settings"] = json!({"autoInstallPeers":true,"excludeLinksFromLockfile":false});
    project["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"host":"*"});
    (parse(project), manifest)
}

#[test]
fn a_required_move_and_a_discretionary_pin_share_the_provider_witness() {
    let (base, before) = provider_graph("0.9.0");
    for installed_pin in ["1.0.0", "1.1.0"] {
        let (candidate, after) = provider_graph(installed_pin);
        let changes = [change("a", &before, &after)];
        for strategy in [ConvergeStrategy::Installed, ConvergeStrategy::Stable] {
            let plan = Convergence::new(
                &base,
                &candidate,
                &changes,
                ConvergeOptions {
                    no_orphans: true,
                    ..Default::default()
                },
            )
            .strategy(strategy)
            .plan()
            .unwrap();
            let selected = if strategy == ConvergeStrategy::Installed {
                installed_pin
            } else {
                "1.1.0"
            };
            let doc = plan.lockfile.project().unwrap();
            assert_eq!(
                doc["importers"]["a"]["dependencies"]["host"]["version"],
                selected
            );
            let report = plan.report;
            assert_eq!(report.strategy, strategy);
            let summary = &report.converged;
            assert_eq!(summary.changed_importers, ["a"]);
            assert!(summary.additional_workspaces.is_empty());
            assert_eq!(summary.version_changes, 1);
            assert_eq!(summary.peer_rebindings, 1);
            assert_eq!(summary.snapshots_removed, 3);
            assert_eq!(summary.snapshots_added, 0);
            assert_eq!(summary.packages_removed, 1);
            assert_eq!(report.groups.len(), 1, "{report:#?}");
            let group = &report.groups[0];
            assert_eq!(group.path, ["importers", "a", "dependencies", "host"]);
            assert_eq!(group.changed_importers, ["a"]);
            let host = format!("host@{selected}");
            let instance = format!("1.0.0({host})");
            assert_eq!(
                group.example_path.as_ref().unwrap(),
                &[
                    "a".to_owned(),
                    format!("wrapper@{instance}"),
                    format!("plugin@{instance}"),
                    host.clone()
                ]
            );
            assert!(
                group
                    .decisions
                    .iter()
                    .any(|d| d.kind == DecisionKind::Required
                        && d.reason.contains("^1.0.0")
                        && d.reason.contains("0.9.0"))
            );
            let choice = group
                .decisions
                .iter()
                .find(|d| d.kind == DecisionKind::Choice)
                .unwrap();
            assert_eq!(choice.alternatives, ["host@1.0.0", "host@1.1.0"]);
            assert_eq!(choice.baseline.as_deref(), Some("host@0.9.0"));
            assert_eq!(choice.installed, Some(format!("host@{installed_pin}")));
            assert_eq!(choice.converged.as_ref(), Some(&host));
            assert!(!choice.limited);
        }
    }
}

#[test]
fn switching_between_retained_peer_contexts_follows_the_consumer() {
    let (base, before) = provider_graph("0.9.0");
    let mut graph = base.project().unwrap().clone();
    graph["importers"]["old"] = graph["importers"]["a"].clone();
    // Neither retained plugin is rewritten when a switches between them.
    for (host, leaf) in [("0.9.0", "1.0.0"), ("1.0.0", "1.1.0"), ("1.1.0", "1.1.0")] {
        graph["packages"][format!("leaf@{leaf}")] =
            json!({"resolution":{"integrity":"sha512-leaf"}});
        graph["snapshots"][format!("leaf@{leaf}")] = json!({});
        graph["snapshots"][format!("plugin@1.0.0(host@{host})")]["dependencies"]["leaf"] =
            json!(leaf);
    }
    let mut after = before.clone();
    after["dependencies"]["host"] = json!("^1.0.0");
    for nested in [false, true] {
        if nested {
            graph["packages"]["bridge@1.0.0"] = graph["packages"]["wrapper@1.0.0"].clone();
            for host in ["0.9.0", "1.0.0", "1.1.0"] {
                let pin = format!("1.0.0(host@{host})");
                let wrapper = format!("wrapper@{pin}");
                graph["snapshots"][format!("bridge@{pin}")] = graph["snapshots"][&wrapper].clone();
                graph["snapshots"][wrapper]["dependencies"] = json!({"bridge":pin});
            }
        }
        let mut installed = graph.clone();
        installed["importers"]["a"] = installed["importers"]["b"].clone();
        let report = Convergence::new(
            &parse(graph.clone()),
            &parse(installed),
            &[change("a", &before, &after)],
            Default::default(),
        )
        .plan()
        .unwrap()
        .report;
        for delta in [&report.installed, &report.converged] {
            assert_eq!(delta.peer_rebindings, 1);
            assert_eq!(delta.version_changes, 1);
            assert_eq!(delta.changed_importers, ["a"]);
            assert!(delta.additional_workspaces.is_empty());
        }
        assert_eq!(report.groups.len(), 1);
        let group = &report.groups[0];
        assert_eq!(group.path, ["importers", "a", "dependencies", "host"]);
        let mut path = vec!["a", "wrapper@1.0.0(host@1.0.0)"];
        if nested {
            path.push("bridge@1.0.0(host@1.0.0)");
        }
        path.extend(["plugin@1.0.0(host@1.0.0)", "host@1.0.0"]);
        assert_eq!(group.example_path.as_ref().unwrap(), &path);
    }
}

#[test]
fn two_installed_peer_switches_can_share_one_converged_rebinding() {
    let (base, before) = provider_graph("0.9.0");
    let mut graph = base.project().unwrap().clone();
    graph["importers"]["z"] = graph["importers"]["a"].clone();
    let mut installed = graph.clone();
    let (_, after) = provider_graph("1.0.0");
    for (id, donor) in [("a", "b"), ("z", "c")] {
        installed["importers"][id] = installed["importers"][donor].clone();
        installed["importers"][id]["dependencies"]["host"]["specifier"] = json!("^1.0.0");
    }
    let changes = ["a", "z"].map(|id| change(id, &before, &after));
    let report = Convergence::new(
        &parse(graph),
        &parse(installed),
        &changes,
        ConvergeOptions {
            no_orphans: true,
            ..Default::default()
        },
    )
    .strategy(ConvergeStrategy::Stable)
    .plan()
    .unwrap()
    .report;
    assert_eq!(report.installed.peer_rebindings, 2);
    assert_eq!(report.converged.peer_rebindings, 1);
    assert_eq!(report.converged.changed_importers, ["a", "z"]);
}

#[test]
fn identical_peer_decisions_trace_back_to_distinct_owners_in_the_same_group() {
    let make = |host: &str, plugins: [&str; 2]| {
        let pin = format!("1.0.0(host@{host})");
        let mut deps = json!({"host":{"specifier":host,"version":host}});
        let mut snapshots = json!({format!("host@{host}"):{}});
        for (name, version) in ["alpha", "beta"].into_iter().zip(plugins) {
            deps[name] = json!({"specifier":"1.0.0","version":pin});
            let plugin = format!("{version}(host@{host})");
            snapshots[format!("{name}@{pin}")] = json!({
                "dependencies":{"plugin":plugin},"transitivePeerDependencies":["host"]
            });
            snapshots[format!("plugin@{plugin}")] = json!({"dependencies":{"host":host}});
        }
        let mut doc = lock(json!({".":{"dependencies":deps}}), snapshots)
            .project()
            .unwrap()
            .clone();
        for version in plugins {
            doc["packages"][format!("plugin@{version}")]["peerDependencies"] = json!({"host":host});
        }
        (
            parse(doc),
            json!({"dependencies":{"alpha":"1.0.0","beta":"1.0.0","host":host}}),
        )
    };
    let (base, before) = make("1.0.0", ["1.0.0", "1.1.0"]);
    let (installed, after) = make("2.0.0", ["1.2.0"; 2]);
    let report = Convergence::new(
        &base,
        &installed,
        &[change(".", &before, &after)],
        Default::default(),
    )
    .keep_installed(".", "alpha")
    .keep_installed(".", "beta")
    .plan()
    .unwrap()
    .report;
    for delta in [&report.installed, &report.converged] {
        assert_eq!(delta.version_changes, 3);
        assert_eq!(delta.peer_rebindings, 2);
    }
    assert_eq!(report.groups.len(), 1);
    let group = &report.groups[0];
    // The host decision is promoted ahead of both consumers in this group.
    assert_eq!(group.path, ["importers", ".", "dependencies", "host"]);
    let decisions = &group.decisions;
    assert!(decisions[0].path.starts_with(&group.path));
    let shared = "plugin@1.2.0(host@2.0.0)";
    let mut origins = Vec::new();
    for binding in decisions
        .iter()
        .filter(|d| d.path == ["snapshots", shared, "dependencies", "host"])
    {
        assert_eq!(binding.baseline.as_deref(), Some("host@1.0.0"));
        assert_eq!(binding.converged.as_deref(), Some("host@2.0.0"));
        let owner = &decisions[binding.parent_decision.unwrap()];
        assert_eq!(owner.installed.as_deref(), Some(shared));
        assert_eq!(owner.converged.as_deref(), Some(shared));
        let entry = &decisions[owner.parent_decision.unwrap()];
        assert_eq!(entry.parent_decision, None);
        assert_eq!(entry.converged.as_ref(), Some(&owner.path[1]));
        origins.push((entry.path[3].as_str(), owner.baseline.as_deref().unwrap()));
    }
    origins.sort_unstable();
    assert_eq!(
        origins,
        [
            ("alpha", "plugin@1.0.0(host@1.0.0)"),
            ("beta", "plugin@1.1.0(host@1.0.0)"),
        ]
    );
}

#[test]
fn unavailable_parent_ranges_are_distinct_from_restored_sibling_drift() {
    let (base, candidate, before, after) = fixture();
    let changes = [change("app", &before, &after)];
    let mut missing = RegistryMetadata::default();
    missing.skip_manifest("foo", "2.0.0");
    for registry in [None, Some(&missing)] {
        let plan = Convergence::new(
            &base,
            &candidate,
            &changes,
            ConvergeOptions {
                registry,
                ..Default::default()
            },
        )
        .plan()
        .unwrap();
        let report = plan.report;
        assert_eq!(report.installed.version_changes, 3);
        assert_eq!(report.converged.version_changes, 2);
        assert_eq!(report.installed.packages_added, 3);
        assert_eq!(report.converged.packages_added, 2);
        let sibling = report
            .groups
            .iter()
            .find(|g| g.path.ends_with(&["bar".into()]))
            .unwrap();
        let d = &sibling.decisions[0];
        assert_eq!(d.kind, DecisionKind::Restored);
        assert_eq!(d.installed.as_deref(), Some("bar@1.1.0"));
        assert_eq!(d.converged.as_deref(), Some("bar@1.0.0"));
        let parent = report
            .groups
            .iter()
            .find(|g| g.path.ends_with(&["foo".into()]))
            .unwrap();
        let child = parent
            .decisions
            .iter()
            .find(|d| d.path.ends_with(&["leaf".into()]))
            .unwrap();
        assert_eq!(child.kind, DecisionKind::Unresolved);
        assert_eq!(child.converged.as_deref(), Some("leaf@2.0.0"));
        assert_eq!(child.reason.contains("unavailable"), registry.is_some());
    }
}

#[test]
fn a_development_dependency_is_visible_only_from_its_own_workspace() {
    let make = |group: &str, version: &str| {
        let mut importers = json!({
            "app":{"dependencies":{"lib":{"specifier":"workspace:*","version":"link:../lib"}}},
            "admin":{"devDependencies":{"app":{"specifier":"workspace:*","version":"link:../app"}}},
            "lib":{group:{"tool":{"specifier":version,"version":version}}}
        });
        for i in 0..65 {
            importers[format!("site-{i:02}")] =
                json!({"dependencies":{"app":{"specifier":"workspace:*","version":"link:../app"}}});
        }
        let project = lock(importers, json!({format!("tool@{version}"): {}}));
        (project, json!({group:{"tool":version}}))
    };
    for group in ["dependencies", "devDependencies"] {
        let (base, before) = make(group, "1.0.0");
        let (installed, after) = make(group, "2.0.0");
        let plan = Convergence::new(
            &base,
            &installed,
            &[change("lib", &before, &after)],
            Default::default(),
        )
        .plan()
        .unwrap();
        let delta = &plan.report.converged;
        assert_eq!(delta.changed_importers, ["lib"]);
        let additional = &delta.additional_workspaces;
        if group == "dependencies" {
            assert_eq!(additional.len(), 67);
            assert!(additional.contains(&"admin".to_owned()));
            assert!(additional.contains(&"app".to_owned()));
            assert!(additional.contains(&"site-64".to_owned()));
        } else {
            assert!(additional.is_empty());
        }
        assert_eq!(&plan.report.groups[0].additional_workspaces, additional);
    }
}

#[test]
fn changing_groups_can_restore_the_pin_and_alter_the_same_snapshot_body() {
    let make = |group: &str, version: &str| {
        lock(
            json!({"app":{group:{"foo":{"specifier":"^1","version":version}}}}),
            json!({format!("foo@{version}"): {}}),
        )
    };
    let base = make("dependencies", "1.0.0");
    let installed = make("optionalDependencies", "1.1.0");
    let before = json!({"dependencies":{"foo":"^1"}});
    let after = json!({"optionalDependencies":{"foo":"^1"}});
    let plan = Convergence::new(
        &base,
        &installed,
        &[change("app", &before, &after)],
        Default::default(),
    )
    .plan()
    .unwrap();
    let report = plan.report;
    assert_eq!(report.converged.role_changes, 1);
    assert_eq!(report.converged.snapshot_changes, 1);
    assert_eq!(report.converged.version_changes, 0);
    let decisions: Vec<_> = report.groups.iter().flat_map(|g| &g.decisions).collect();
    assert!(decisions.iter().any(|d| d.kind == DecisionKind::Required
        && d.converged.as_deref() == Some("optionalDependencies")));
    assert!(
        decisions.iter().any(
            |d| d.kind == DecisionKind::Restored && d.converged.as_deref() == Some("foo@1.0.0")
        )
    );
    assert!(
        decisions.iter().any(|d| d.kind == DecisionKind::Required
            && d.path == ["snapshots", "foo@1.0.0", "optional"])
    );
}

#[test]
fn unchanged_importer_records_can_reach_changed_snapshot_bodies() {
    let make = |version: &str| {
        let mut doc=lock(json!({
            "a":{"dependencies":{"parent":{"specifier":"1.0.0","version":"1.0.0"}}},
            "b":{"dependencies":{"a":{"specifier":"workspace:*","version":"link:../a"}}},
            "c":{"devDependencies":{"alias":{"specifier":"npm:parent@1.0.0","version":"parent@1.0.0"}}}
        }),json!({
            "parent@1.0.0":{"dependencies":{"child":version}},
            format!("child@{version}"):{}
        })).project().unwrap().clone();
        doc["overrides"] = json!({"parent>child":version});
        let config = WorkspaceConfig::from_pnpm(&json!({"overrides":doc["overrides"]})).unwrap();
        (parse(doc), config)
    };
    let (base, before) = make("1.0.0");
    let (installed, after) = make("2.0.0");
    let plan = Convergence::new(
        &base,
        &installed,
        &[],
        ConvergeOptions {
            baseline_configuration: Some(&before),
            configuration: Some(&after),
            ..Default::default()
        },
    )
    .plan()
    .unwrap();
    assert!(plan.report.converged.changed_importers.is_empty());
    assert_eq!(plan.report.converged.additional_workspaces, ["a", "b", "c"]);
    assert_eq!(plan.report.converged.version_changes, 1);
    assert_eq!(plan.report.converged.snapshot_changes, 1);
    let group = &plan.report.groups[0];
    assert_eq!(
        group.example_path.as_ref().unwrap(),
        &["a", "parent@1.0.0", "child@2.0.0"]
    );
}

#[test]
fn a_verified_publication_distinguishes_a_forced_child_from_a_reusable_one() {
    let (base, candidate, before, after) = fixture();
    let mut doc = candidate.project().unwrap().clone();
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    doc["packages"]["foo@2.0.0"]["resolution"]["integrity"] = integrity.into();
    let candidate = parse(doc);
    for (range, kind, expected) in [
        ("^1 || ^2", DecisionKind::Restored, "leaf@1.0.0"),
        ("^2", DecisionKind::Required, "leaf@2.0.0"),
        ("^1", DecisionKind::Unresolved, "leaf@2.0.0"),
    ] {
        let mut registry = RegistryMetadata::default();
        registry
            .insert(
                &locksmith::RegistryRequest::Manifest {
                    name: "foo".into(),
                    version: "2.0.0".into(),
                },
                json!({"name":"foo","version":"2.0.0","dependencies":{"leaf":range},
                "optionalDependencies":if kind==DecisionKind::Unresolved {json!(false)} else {json!({})},
                "dist":{"integrity":integrity,"tarball":"https://example.org/foo.tgz"}}),
                "https://example.org/",
                false,
            )
            .unwrap();
        let plan = Convergence::new(
            &base,
            &candidate,
            &[change("app", &before, &after)],
            ConvergeOptions {
                registry: Some(&registry),
                ..Default::default()
            },
        )
        .plan()
        .unwrap();
        let child = plan
            .report
            .groups
            .iter()
            .flat_map(|g| &g.decisions)
            .find(|d| d.path == ["snapshots", "foo@2.0.0", "dependencies", "leaf"])
            .unwrap();
        assert_eq!(child.kind, kind);
        assert_eq!(child.converged.as_deref(), Some(expected));
        assert_eq!(
            child.reason.contains(range),
            kind != DecisionKind::Unresolved,
            "{child:?}"
        );
    }
}

#[test]
fn declaration_and_target_changes_are_independent() {
    let make = |spec: &str| {
        let importer = json!({"dependencies":{"tool":{"specifier":spec,"version":"1.0.0"}}});
        (
            lock(json!({".":importer}), json!({"tool@1.0.0":{}})),
            json!({"dependencies":{"tool":spec}}),
        )
    };
    let (base, before) = make("1.0.0");
    let (installed, after) = make("^1");
    let report = Convergence::new(
        &base,
        &installed,
        &[change(".", &before, &after)],
        Default::default(),
    )
    .plan()
    .unwrap()
    .report;
    assert_eq!(report.converged.version_changes, 0);
    assert_eq!(report.groups.len(), 1);
    assert_eq!(report.groups[0].decisions.len(), 1);
    assert_eq!(
        report.groups[0].decisions[0].converged.as_deref(),
        Some("^1")
    );
    let removed = lock(json!({".":{}}), json!({}));
    let report = Convergence::new(
        &base,
        &removed,
        &[change(".", &before, &json!({}))],
        Default::default(),
    )
    .plan()
    .unwrap()
    .report;
    assert!(
        report.groups[0]
            .decisions
            .iter()
            .all(|d| d.converged.is_none() && d.kind == DecisionKind::Required)
    );
    assert_eq!(
        report.groups[0].example_path.as_ref().unwrap(),
        &[".", "tool@1.0.0"]
    );
    let clean = Convergence::new(&base, &base, &[], Default::default())
        .plan()
        .unwrap()
        .report;
    assert!(clean.groups.is_empty());
    assert_eq!(clean.converged, Default::default());
}

#[test]
fn a_noisy_install_reverted_to_the_baseline_keeps_no_changes_in_the_final_delta() {
    let base = lock(
        json!({".":{"dependencies":{"tool":{"specifier":"^1","version":"1.0.0"}}}}),
        json!({"tool@1.0.0":{"dependencies":{"child":"1.0.0"}},"child@1.0.0":{}}),
    );
    let installed = lock(
        json!({".":{"devDependencies":{"tool":{"specifier":"^1.0.0","version":"1.1.0"}}}}),
        json!({"tool@1.1.0":{"optionalDependencies":{"child":"1.1.0"}},"child@1.1.0":{"optional":true}}),
    );
    let registry = RegistryMetadata::default();
    let plan = Convergence::new(
        &base,
        &installed,
        &[],
        ConvergeOptions {
            registry: Some(&registry),
            ..Default::default()
        },
    )
    .plan()
    .unwrap();
    assert!(plan.lockfile.documents_equal(&base));
    assert_eq!(plan.report.converged, Default::default());
    assert_eq!(plan.report.installed.role_changes, 2);
    assert_eq!(plan.report.installed.version_changes, 2);
    assert!(
        plan.report
            .groups
            .iter()
            .flat_map(|g| &g.decisions)
            .all(|d| d.kind == DecisionKind::Restored)
    );
}

#[test]
fn local_switches_and_private_tarball_urls_have_safe_reports() {
    let url = "https://user:secret@registry.example.com/local.tgz?token=private";
    let make = |target: &str| {
        let mut project = json!({
            "lockfileVersion":"9.0",
            "importers":{".":{"dependencies":{"local":{"specifier":target,"version":target}}}},
            "packages":{},"snapshots":{}
        });
        if target == url {
            project["packages"][target] = json!({"resolution":{"tarball":url}});
            project["snapshots"][target] = json!({});
        }
        (parse(project), json!({"dependencies":{"local":target}}))
    };
    let (base, before) = make("link:../external");
    let (installed, after) = make(url);
    let plan = Convergence::new(
        &base,
        &installed,
        &[change(".", &before, &after)],
        Default::default(),
    )
    .plan()
    .unwrap();
    let text = serde_json::to_string(&plan.report).unwrap();
    assert!(
        !text.contains("secret") && !text.contains("private"),
        "{text}"
    );
    assert_eq!(plan.report.converged.packages_added, 1);
    assert!(
        plan.report.groups[0]
            .decisions
            .iter()
            .any(|d| d.baseline.as_deref() == Some("link:../external"))
    );
}

#[test]
fn catalog_and_override_changes_name_the_rule_that_excludes_the_old_release() {
    for catalog in [true, false] {
        let make = |pin: &str| {
            let spec = if catalog { "catalog:" } else { pin };
            let mut doc = lock(
                json!({".":{"dependencies":{"tool":{"specifier":spec,"version":pin}}}}),
                json!({format!("tool@{pin}"): {}}),
            )
            .project()
            .unwrap()
            .clone();
            doc["settings"] = json!({"autoInstallPeers":true,"excludeLinksFromLockfile":false});
            let settings = if catalog {
                doc["catalogs"] = json!({"default":{"tool":{"specifier":pin,"version":pin}}});
                json!({"catalog":{"tool":pin}})
            } else {
                doc["overrides"] = json!({"tool":pin});
                json!({"overrides":{"tool":pin}})
            };
            (parse(doc), WorkspaceConfig::from_pnpm(&settings).unwrap())
        };
        let (base, before) = make("1.0.0");
        let (installed, after) = make("2.0.0");
        let manifest = json!({"dependencies":{"tool":if catalog{"catalog:"}else{"*"}}});
        let plan = Convergence::new(
            &base,
            &installed,
            &[change(".", &manifest, &manifest)],
            ConvergeOptions {
                baseline_configuration: Some(&before),
                configuration: Some(&after),
                ..Default::default()
            },
        )
        .plan()
        .unwrap();
        let group = &plan.report.groups[0];
        if catalog {
            assert_eq!(group.path, ["catalogs", "default", "tool"]);
        } else {
            assert_eq!(group.path, ["overrides", "tool"]);
        }
        assert!(
            group
                .decisions
                .iter()
                .any(|d| d.kind == DecisionKind::Required
                    && d.reason.contains("1.0.0")
                    && d.reason.contains("2.0.0"))
        );
    }
}

#[test]
fn a_native_forwarded_binding_retains_its_concrete_instance_in_the_report() {
    let make = |engine: &str| {
        let manifest = json!({"dependencies":{"app":"1.0.0","engine":engine}});
        let lock = parse(json!({
            "lockfileVersion":"13.0","settings":{
                "autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":true,
                "dedupePeerDependents":true,"dedupePeers":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":false
            },
            "projects":{".":manifest},
            "packages":{
                "app@1.0.0":{"integrity":"sha512-app","dependencies":{"layer":"1.0.0"},
                    "peerDependencies":{"widget":{"version":"1.0.0","below":true}}},
                "layer@1.0.0":{"integrity":"sha512-layer","peerDependencies":{"widget":{"specifier":"^1","version":"1.0.0"}}},
                "widget@1.0.0":{"integrity":"sha512-widget","peerDependencies":{"engine":{"specifier":"*","version":engine}}},
                format!("engine@{engine}"):{"integrity":format!("sha512-{engine}")}
            }
        }));
        (lock, manifest)
    };
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"},"dedupePeers":true}),
        &"12.30.1".parse().unwrap(),
    )
    .unwrap();
    let (base, before) = make("1.0.0");
    let (installed, after) = make("2.0.0");
    let plan = Convergence::new(
        &base,
        &installed,
        &[change(".", &before, &after)],
        ConvergeOptions {
            baseline_configuration: Some(&config),
            configuration: Some(&config),
            ..Default::default()
        },
    )
    .plan()
    .unwrap();
    assert!(plan.lockfile.documents_equal(&installed));
    let forwarded = plan
        .report
        .groups
        .iter()
        .flat_map(|g| &g.decisions)
        .find(|d| d.path.ends_with(&["below".into(), "widget".into()]))
        .unwrap();
    assert!(
        forwarded
            .baseline
            .as_ref()
            .unwrap()
            .contains("engine@1.0.0")
    );
    assert!(
        forwarded
            .converged
            .as_ref()
            .unwrap()
            .contains("engine@2.0.0")
    );
}

#[test]
fn a_local_supplier_shadows_the_workspace_provider() {
    let make = |version: &str| {
        let inner = format!("1.0.0(host@{version})");
        let mut doc = lock(
            json!({".":{"dependencies":{
                "host":{"specifier":version,"version":version},
                "suite":{"specifier":version,"version":version}
            }}}),
            json!({
                format!("host@{version}"): {},
                format!("suite@{version}"):{"dependencies":{"host":version,"adapter":inner}},
                format!("adapter@{inner}"):{"optionalDependencies":{"host":version}}
            }),
        )
        .project()
        .unwrap()
        .clone();
        doc["packages"]["adapter@1.0.0"]["peerDependencies"] = json!({"host":"*"});
        doc["packages"]["adapter@1.0.0"]["peerDependenciesMeta"] =
            json!({"host":{"optional":true}});
        (
            parse(doc),
            json!({"dependencies":{"host":version,"suite":version}}),
        )
    };
    let (base, before) = make("1.0.0");
    let (installed, after) = make("2.0.0");
    let plan = Convergence::new(
        &base,
        &installed,
        &[change(".", &before, &after)],
        Default::default(),
    )
    .plan()
    .unwrap();
    let suite = plan
        .report
        .groups
        .iter()
        .find(|g| g.path.last().unwrap() == "suite")
        .unwrap();
    assert_eq!(
        suite.example_path.as_ref().unwrap(),
        &[
            ".",
            "suite@2.0.0",
            "adapter@1.0.0(host@2.0.0)",
            "host@2.0.0"
        ]
    );
    let binding = suite
        .decisions
        .iter()
        .find(|d| {
            d.path
                .ends_with(&["optionalDependencies".into(), "host".into()])
        })
        .unwrap();
    assert_eq!(binding.kind, DecisionKind::Unresolved);
    assert_eq!(plan.report.converged.peer_rebindings, 1);
}

#[test]
fn inherited_providers_explain_otherwise_unchanged_workspace_consumers() {
    let make = |version: &str| {
        let plugin = format!("1.0.0(host@{version})");
        let mut doc=lock(
            json!({".":{"dependencies":{"host":{"specifier":version,"version":version}}},
                "client":{"dependencies":{"plugin":{"specifier":"1.0.0","version":plugin}}}}),
            json!({format!("host@{version}"): {},format!("plugin@{plugin}"):{"dependencies":{"host":version}}})
        ).project().unwrap().clone();
        doc["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"host":"*"});
        (parse(doc), json!({"dependencies":{"host":version}}))
    };
    let (base, before) = make("1.0.0");
    let (installed, after) = make("2.0.0");
    let plan = Convergence::new(
        &base,
        &installed,
        &[change(".", &before, &after)],
        Default::default(),
    )
    .plan()
    .unwrap();
    assert_eq!(plan.report.groups.len(), 1);
    let group = &plan.report.groups[0];
    assert_eq!(group.path, ["importers", ".", "dependencies", "host"]);
    assert_eq!(group.changed_importers, [".", "client"]);
    assert_eq!(
        group.example_path.as_ref().unwrap(),
        &["client", "plugin@1.0.0(host@2.0.0)", "host@2.0.0"]
    );
}

#[test]
fn an_override_is_the_reason_even_when_an_importer_also_selects_the_same_release() {
    let make = |version: &str| {
        let make_host = || json!({"specifier":version,"version":version});
        let mut doc=lock(json!({
            "app":{"dependencies":{"host":make_host(),"parent":{"specifier":"1.0.0","version":"1.0.0"}}},
            "other":{"dependencies":{"host":make_host()}},
            "observer":{"dependencies":{"parent":{"specifier":"1.0.0","version":"1.0.0"}}}
        }),json!({
            "parent@1.0.0":{"dependencies":{"host":version}},
            format!("host@{version}"):{}
        })).project().unwrap().clone();
        doc["overrides"] = json!({"parent>host":version});
        let config = WorkspaceConfig::from_pnpm(&json!({"overrides":doc["overrides"]})).unwrap();
        (
            parse(doc),
            config,
            json!({"dependencies":{"host":version,"parent":"1.0.0"}}),
            json!({"dependencies":{"host":version}}),
        )
    };
    let (base, old_config, before, old_other) = make("1.0.0");
    let (installed, config, after, new_other) = make("2.0.0");
    let changes = [
        change("app", &before, &after),
        change("other", &old_other, &new_other),
    ];
    let plan = Convergence::new(
        &base,
        &installed,
        &changes,
        ConvergeOptions {
            configuration: Some(&config),
            baseline_configuration: Some(&old_config),
            ..Default::default()
        },
    )
    .plan()
    .unwrap();
    let group = plan
        .report
        .groups
        .iter()
        .find(|g| g.path == ["overrides", "parent>host"])
        .unwrap();
    assert_eq!(group.additional_workspaces, ["app", "observer"]);
    assert!(
        group
            .decisions
            .iter()
            .all(|d| d.kind == DecisionKind::Required)
    );
    assert_eq!(plan.report.converged.additional_workspaces, ["observer"]);
}

#[test]
fn detached_installation_records_do_not_invent_a_workspace_path() {
    let base = lock(
        json!({".":{"dependencies":{"tool":{"specifier":"^1","version":"1.0.0"}}}}),
        json!({"tool@1.0.0":{},"archived@1.0.0":{}}),
    );
    let installed = lock(
        json!({".":{"dependencies":{"tool":{"specifier":"^1","version":"1.1.0"}}}}),
        json!({"tool@1.1.0":{},"archived@1.0.0":{"dependencies":{"missing":"1.0.0"},"optional":true}}),
    );
    let plan = Convergence::new(&base, &installed, &[], Default::default())
        .plan()
        .unwrap();
    assert!(plan.lockfile.documents_equal(&base));
    let archived = plan
        .report
        .groups
        .iter()
        .filter(|g| g.path[1] == "archived@1.0.0")
        .collect::<Vec<_>>();
    assert_eq!(archived.len(), 2);
    assert!(
        archived
            .iter()
            .all(|g| g.example_path.is_none() && g.additional_workspaces.is_empty())
    );
    assert_eq!(plan.report.installed.snapshot_changes, 1);
    assert_eq!(plan.report.converged, Default::default());
}

#[test]
fn the_parent_release_can_move_an_ordinary_child_between_groups() {
    let make = |version: &str, group: &str| {
        let mut parent = json!({"dependencies":{"other":"1.0.0"}});
        parent[group]["helper"] = "1.0.0".into();
        (
            lock(
                json!({"app":{"dependencies":{"tool":{"specifier":version,"version":version}}}}),
                json!({format!("tool@{version}"):parent,
                    "helper@1.0.0":{},"other@1.0.0":{}}),
            ),
            json!({"dependencies":{"tool":version}}),
        )
    };
    let (base, before) = make("1.0.0", "optionalDependencies");
    let (candidate, after) = make("2.0.0", "dependencies");
    let plan = Convergence::new(
        &base,
        &candidate,
        &[change("app", &before, &after)],
        Default::default(),
    )
    .plan()
    .unwrap();
    assert_eq!(plan.report.converged.role_changes, 1);
    let d = plan.report.groups[0]
        .decisions
        .iter()
        .find(|d| d.path.ends_with(&["helper".into(), "role".into()]))
        .unwrap();
    assert_eq!(d.kind, DecisionKind::Unresolved);
    assert_eq!(d.baseline.as_deref(), Some("optionalDependencies"));
    assert_eq!(d.converged.as_deref(), Some("dependencies"));
}

#[test]
fn a_declared_link_and_a_snapshot_link_have_different_path_origins() {
    let make =
        |name: &str| {
            let link = format!("link:../{name}");
            let plugin = format!("1.0.0(host@{name})");
            let mut doc=lock(
            json!({"app":{"dependencies":{
                "host":{"specifier":link,"version":link},
                "plugin":{"specifier":"1.0.0","version":plugin}
            }},"left":{},"right":{}}),
            json!({format!("plugin@{plugin}"):{"dependencies":{"host":format!("link:{name}")}}})
        ).project().unwrap().clone();
            doc["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"host":"*"});
            (
                parse(doc),
                json!({"dependencies":{"host":link,"plugin":"1.0.0"}}),
            )
        };
    let (base, before) = make("left");
    let (candidate, after) = make("right");
    let plan = Convergence::new(
        &base,
        &candidate,
        &[change("app", &before, &after)],
        Default::default(),
    )
    .plan()
    .unwrap();
    assert_eq!(plan.report.groups.len(), 1);
    let group = &plan.report.groups[0];
    assert_eq!(group.path, ["importers", "app", "dependencies", "host"]);
    assert_eq!(
        group.example_path.as_ref().unwrap(),
        &["app", "plugin@1.0.0(host@right)", "link:right"]
    );
}

#[test]
fn adopting_a_catalog_can_leave_the_selected_release_unchanged() {
    let before = json!({"dependencies":{"tool":"1.0.0"}});
    let after = json!({"dependencies":{"tool":"catalog:tools"}});
    let config =
        WorkspaceConfig::from_pnpm(&json!({"catalogs":{"tools":{"tool":"1.0.0"}}})).unwrap();
    let make = |spec: &str| {
        lock(
            json!({"app":{"dependencies":{"tool":{"specifier":spec,"version":"1.0.0"}}}}),
            json!({"tool@1.0.0":{}}),
        )
    };
    let plan = Convergence::new(
        &make("1.0.0"),
        &make("catalog:tools"),
        &[change("app", &before, &after)],
        ConvergeOptions {
            baseline_configuration: Some(&config),
            configuration: Some(&config),
            ..Default::default()
        },
    )
    .plan()
    .unwrap();
    assert_eq!(plan.report.converged.version_changes, 0);
    let d = &plan.report.groups[0].decisions[0];
    assert_eq!(d.converged.as_deref(), Some("catalog:tools"));
    assert!(d.reason.contains("1.0.0"));
}

#[test]
fn changes_to_importer_metadata_are_distinct_from_new_pins() {
    let make = |directory: &str| {
        let doc = lock(
            json!({"lib":{"publishDirectory":directory,"x-directory":directory}}),
            json!({}),
        );
        (doc, json!({"publishConfig":{"directory":directory}}))
    };
    let (base, before) = make("dist");
    let (installed, after) = make("out");
    let plan = Convergence::new(
        &base,
        &installed,
        &[change("lib", &before, &after)],
        Default::default(),
    )
    .plan()
    .unwrap();
    assert_eq!(plan.report.converged.changed_importers, ["lib"]);
    assert_eq!(plan.report.converged.version_changes, 0);
    let decision = |name: &str| {
        plan.report
            .groups
            .iter()
            .flat_map(|g| &g.decisions)
            .find(|d| d.path == ["importers", "lib", name])
            .unwrap()
    };
    assert!(
        !serde_json::to_string(&plan.report)
            .unwrap()
            .contains("x-directory")
    );
    let d = decision("publishDirectory");
    assert_eq!(d.kind, DecisionKind::Required);
    assert_eq!(d.converged.as_deref(), Some("out"));
}

#[test]
fn shared_optionality_does_not_pick_one_of_two_edits_as_its_owner() {
    let make = |group: &str| {
        let dep = json!({group:{"x":{"specifier":"1.0.0","version":"1.0.0"}}});
        let body = if group == "dependencies" {
            json!({})
        } else {
            json!({"optional":true})
        };
        (
            lock(json!({"a":dep,"b":dep}), json!({"x@1.0.0":body})),
            json!({group:{"x":"1.0.0"}}),
        )
    };
    let (base, before) = make("dependencies");
    let (candidate, after) = make("optionalDependencies");
    let edits = [change("a", &before, &after), change("b", &before, &after)];
    let report = Convergence::new(&base, &candidate, &edits, Default::default())
        .plan()
        .unwrap()
        .report;
    let shared = report
        .groups
        .iter()
        .find(|g| g.path == ["snapshots", "x@1.0.0", "optional"])
        .unwrap();
    assert_eq!(shared.additional_workspaces, ["a", "b"]);
    assert!(report.converged.additional_workspaces.is_empty());
    assert_eq!(report.converged.role_changes, 2);
}

#[test]
fn the_selected_patch_is_separate_from_a_version_upgrade() {
    use sha2::{Digest, Sha256};
    let patch =
        "diff --git a/feature b/feature\n--- a/feature\n+++ b/feature\n@@ -1 +1 @@\n-old\n+new\n";
    let files = std::collections::BTreeMap::from([("tool.patch".into(), patch.to_owned())]);
    for selector in ["tool@1.0.0", "tool@^1"] {
        let config = WorkspaceConfig::from_pnpm_version(
            &json!({"patchedDependencies":{selector:"tool.patch"}}),
            &"12.18.0".parse().unwrap(),
        )
        .unwrap();
        let make = |text: &str| {
            let hash = format!("{:x}", Sha256::digest(text));
            let reference = format!("1.0.0(patch_hash={hash})");
            let mut doc = lock(
                json!({".":{"dependencies":{"tool":{"specifier":"1.0.0","version":reference}}}}),
                json!({format!("tool@{reference}"):{}}),
            )
            .project()
            .unwrap()
            .clone();
            doc["settings"] = json!({"autoInstallPeers":true,"excludeLinksFromLockfile":false});
            doc["patchedDependencies"] = json!({selector:hash});
            parse(doc)
        };
        let manifest = json!({"dependencies":{"tool":"1.0.0"}});
        let report = Convergence::new(
            &make(&patch.replace("+new", "+old")),
            &make(patch),
            &[change(".", &manifest, &manifest)],
            ConvergeOptions {
                configuration: Some(&config),
                patches: Some(&files),
                ..Default::default()
            },
        )
        .plan()
        .unwrap()
        .report;
        assert_eq!(report.converged.version_changes, 0);
        assert_eq!(report.converged.peer_rebindings, 0);
        let group = &report.groups[0];
        assert_eq!(group.path[0], "patchedDependencies");
        assert_eq!(group.decisions[0].kind, DecisionKind::Required);
    }
}

#[test]
fn a_narrower_peer_range_explains_the_provider_upgrade_unless_policy_exempts_it() {
    let make = |version: &str, root: &str, keep: bool| {
        let specifier = if keep { "^18" } else { version };
        let pin = format!("{version}(react@{version})");
        let mut snapshots = json!({
            format!("react@{version}"): {},
            format!("react-dom@{pin}"):{"dependencies":{"react":version}}
        });
        let target = if root == "renderer" {
            // Keeping the renderer can adopt a new consumer under the same renderer release.
            let renderer = if keep { "18.2.0" } else { version };
            let target = format!("{renderer}(react@{version})");
            snapshots[format!("renderer@{target}")] =
                json!({"dependencies":{"react-dom":pin},"transitivePeerDependencies":["react"]});
            target
        } else {
            pin
        };
        let app = json!({"dependencies":{
            "react":{"specifier":"^18","version":version},
            root:{"specifier":specifier,"version":target}
        }});
        let mut doc = lock(json!({".":app}), snapshots).project().unwrap().clone();
        doc["packages"][format!("react-dom@{version}")]["peerDependencies"] =
            json!({"react":format!("^{version}")});
        (
            parse(doc),
            json!({"dependencies":{"react":"^18",root:specifier}}),
        )
    };
    for cause in ["react-dom", "renderer"] {
        for (keep, allowed) in [(false, false), (false, true), (true, false)] {
            let (base, before) = make("18.2.0", cause, keep);
            let (installed, after) = make("18.3.1", cause, keep);
            let changes = [change(".", &before, &after)];
            let exceptions = if allowed { vec!["react"] } else { vec![] };
            let config = WorkspaceConfig::from_pnpm_version(
                &json!({"peerDependencyRules":{"allowAny":exceptions}}),
                &"12.30.1".parse().unwrap(),
            )
            .unwrap();
            let request = || {
                let request = Convergence::new(
                    &base,
                    &installed,
                    &changes,
                    ConvergeOptions {
                        configuration: Some(&config),
                        ..Default::default()
                    },
                );
                if keep {
                    request.keep_installed(".", cause)
                } else {
                    request
                }
            };
            let plan = request().plan().unwrap();
            let (group, d) = plan
                .report
                .groups
                .iter()
                .find_map(|g| {
                    g.decisions
                        .iter()
                        .find(|d| d.path == ["importers", ".", "dependencies", "react", "version"])
                        .map(|d| (g, d))
                })
                .unwrap();
            let kept = request().keep_installed(".", "react").plan().unwrap();
            assert!(
                kept.report
                    .groups
                    .iter()
                    .flat_map(|g| &g.decisions)
                    .any(|d| d.kind == DecisionKind::Choice
                        && d.path == ["importers", ".", "dependencies", "react", "version"])
            );
            if allowed {
                assert_eq!(d.kind, DecisionKind::Restored);
                assert_eq!(d.converged.as_deref(), Some("react@18.2.0"));
            } else {
                assert_eq!(group.path, ["importers", ".", "dependencies", cause]);
                assert_eq!(d.kind, DecisionKind::Required);
                assert!(
                    d.reason.contains("react-dom@18.3.1")
                        && d.reason.contains("^18.3.1")
                        && d.reason.contains("18.2.0")
                );
                assert_eq!(d.converged.as_deref(), Some("react@18.3.1"));
                let mut path = vec!["."];
                if cause == "renderer" {
                    path.push(if keep {
                        "renderer@18.2.0(react@18.3.1)"
                    } else {
                        "renderer@18.3.1(react@18.3.1)"
                    });
                }
                path.extend(["react-dom@18.3.1(react@18.3.1)", "react@18.3.1"]);
                assert_eq!(group.example_path.as_ref().unwrap(), &path);
            }
        }
    }
}

#[test]
fn a_different_distribution_under_the_same_key_is_counted_once_for_all_consumers() {
    let make = |label: &str| {
        let mut project=lock(json!({
            "a":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"}}},
            "viewer":{"dependencies":{"owner":{"specifier":"workspace:*","version":"link:../a"}}}
        }),json!({"host@1.0.0":{},"orphan@1.0.0":{}})).project().unwrap().clone();
        project["snapshots"]["host@1.0.0(other@1.0.0)"] = json!({});
        project["packages"]["unused@1.0.0"] = json!({"resolution":{"opaque":label}});
        for key in ["host@1.0.0", "orphan@1.0.0"] {
            project["packages"][key]["resolution"] = json!({
                "integrity":format!("sha512-{label}"),
                "tarball":format!("https://user:secret@registry.invalid/{label}?token=private"),
                "opaque":format!("unsafe-{label}")
            });
        }
        parse(project)
    };
    let base = make("original");
    let installed = make("update");
    let manifest = json!({"dependencies":{"host":"1.0.0"}});
    let changes = [change("a", &manifest, &manifest)];
    for keep in [false, true] {
        let request = Convergence::new(&base, &installed, &changes, Default::default());
        let plan = if keep {
            request.keep_installed("a", "host")
        } else {
            request
        }
        .plan()
        .unwrap();
        assert_eq!(plan.report.installed.artifact_changes, 1);
        assert_eq!(plan.report.converged.artifact_changes, usize::from(keep));
        assert_eq!(plan.report.converged.version_changes, 0);
        assert_eq!(plan.report.converged.snapshot_changes, 0);
        assert!(plan.report.converged.changed_importers.is_empty());
        assert_eq!(plan.report.groups.len(), 1, "{:?}", plan.report);
        let group = &plan.report.groups[0];
        assert_eq!(group.path, ["packages", "host@1.0.0", "resolution"]);
        assert_eq!(group.additional_workspaces, ["a", "viewer"]);
        assert_eq!(group.example_path.as_ref().unwrap(), &["a", "host@1.0.0"]);
        let hash = group
            .decisions
            .iter()
            .find(|d| d.path.last().unwrap() == "integrity")
            .unwrap();
        assert_eq!(
            hash.kind,
            if keep {
                DecisionKind::Choice
            } else {
                DecisionKind::Restored
            }
        );
        assert_eq!(
            hash.converged.as_deref(),
            Some(if keep {
                "sha512-update"
            } else {
                "sha512-original"
            })
        );
        let source = group
            .decisions
            .iter()
            .find(|d| d.path.last().unwrap() == "tarball")
            .unwrap();
        assert_ne!(source.baseline, source.installed);
        assert_eq!(source.baseline == source.converged, !keep);
        let text = serde_json::to_string(&plan.report).unwrap();
        for sensitive in [
            "unsafe-",
            "opaque",
            "secret",
            "private",
            "registry.invalid",
            "orphan@",
        ] {
            assert!(!text.contains(sensitive), "{text}");
        }
    }
}

#[test]
fn a_catalog_range_change_is_visible_even_when_the_importers_and_pins_are_unchanged() {
    let make =
        |spec: &str| {
            let mut project=lock(json!({
            "a":{"devDependencies":{"tool":{"specifier":"catalog:","version":"1.0.0"}}},
            "b":{"dependencies":{"tool":{"specifier":"catalog:","version":"1.0.0"}}},
            "client-a":{"dependencies":{"a":{"specifier":"workspace:*","version":"link:../a"}}},
            "client-b":{"dependencies":{"b":{"specifier":"workspace:*","version":"link:../b"}}}
        }),json!({"tool@1.0.0":{}})).project().unwrap().clone();
            project["catalogs"] = json!({"default":{"tool":{"specifier":spec,"version":"1.0.0"}}});
            let config = WorkspaceConfig::from_pnpm(&json!({"catalog":{"tool":spec}})).unwrap();
            (parse(project), config)
        };
    let (base, before) = make("^1");
    let (installed, after) = make("~1.0.0");
    let plan = Convergence::new(
        &base,
        &installed,
        &[],
        ConvergeOptions {
            baseline_configuration: Some(&before),
            configuration: Some(&after),
            ..Default::default()
        },
    )
    .plan()
    .unwrap();
    assert_eq!(plan.report.converged.catalog_changes, 1);
    assert!(plan.report.converged.changed_importers.is_empty());
    assert_eq!(
        plan.report.converged.additional_workspaces,
        ["a", "b", "client-b"]
    );
    assert_eq!(plan.report.converged.version_changes, 0);
    let group = &plan.report.groups[0];
    assert_eq!(group.path, ["catalogs", "default", "tool"]);
    assert_eq!(group.example_path.as_ref().unwrap(), &["a", "tool@1.0.0"]);
    let rule = &group.decisions[0];
    assert_eq!(rule.kind, DecisionKind::Required);
    assert_eq!(rule.baseline.as_deref(), Some("^1"));
    assert_eq!(rule.converged.as_deref(), Some("~1.0.0"));
}

#[test]
fn newly_declared_providers_have_no_old_pin_to_exclude() {
    let base = lock(json!({".":{}}), json!({}));
    let mut project = lock(
        json!({".":{"dependencies":{
        "host":{"specifier":"1.0.0","version":"1.0.0"},
        "plugin":{"specifier":"1.0.0","version":"1.0.0(host@1.0.0)"}
    },"dependenciesMeta":{"host":{"opaque":"sensitive"}}}}),
        json!({"host@1.0.0":{},"plugin@1.0.0(host@1.0.0)":{"dependencies":{"host":"1.0.0"}}}),
    )
    .project()
    .unwrap()
    .clone();
    project["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"host":"^1"});
    let installed = parse(project);
    let manifest = json!({"dependencies":{"host":"1.0.0","plugin":"1.0.0"},"dependenciesMeta":{"host":{"opaque":"sensitive"}}});
    let plan = Convergence::new(
        &base,
        &installed,
        &[change(".", &json!({}), &manifest)],
        Default::default(),
    )
    .plan()
    .unwrap();
    let text = serde_json::to_string(&plan.report).unwrap();
    assert!(!text.contains("sensitive") && !text.contains("excludes"));
    assert_eq!(plan.report.converged.packages_added, 2);
}

#[test]
fn a_restored_catalog_selection_keeps_unchanged_slots_out_of_the_report() {
    let make = |version: &str| {
        let pin = |version| json!({"specifier":"catalog:","version":version});
        let mut doc = lock(
            json!({".":{"dependencies":{"tool":pin(version),"other":pin("1.0.0")}}}),
            json!({format!("tool@{version}"):{},"other@1.0.0":{}}),
        )
        .project()
        .unwrap()
        .clone();
        doc["catalogs"] = json!({"default":{"tool":{"specifier":"^1","version":version},"other":{"specifier":"^1","version":"1.0.0"}}});
        parse(doc)
    };
    let config =
        WorkspaceConfig::from_pnpm(&json!({"catalog":{"tool":"^1","other":"^1"}})).unwrap();
    let manifest = json!({"dependencies":{"tool":"catalog:","other":"catalog:"}});
    let report = Convergence::new(
        &make("1.0.0"),
        &make("1.1.0"),
        &[change(".", &manifest, &manifest)],
        ConvergeOptions {
            configuration: Some(&config),
            baseline_configuration: Some(&config),
            ..Default::default()
        },
    )
    .plan()
    .unwrap()
    .report;
    assert_eq!(report.installed.catalog_changes, 1);
    assert_eq!(report.converged.catalog_changes, 0);
    let changed = report
        .groups
        .iter()
        .find(|g| g.path == ["catalogs", "default", "tool"])
        .unwrap();
    assert_eq!(changed.changed_importers, ["."]);
    assert!(
        changed
            .decisions
            .iter()
            .all(|d| d.kind == DecisionKind::Restored)
    );
}

#[test]
fn a_peer_can_move_a_catalog_pin_without_changing_its_declaration() {
    let make = |version: &str, added: bool| {
        let mut doc = lock(
            json!({"app":{"dependencies":{"host":{"specifier":"catalog:","version":version}}}}),
            json!({format!("host@{version}"): {}}),
        )
        .project()
        .unwrap()
        .clone();
        doc["catalogs"] = json!({"default":{"host":{"specifier":"^1","version":version}}});
        if added {
            let pin = format!("1.0.0(host@{version})");
            doc["importers"]["app"]["dependencies"]["plugin"] =
                json!({"specifier":"1.0.0","version":pin});
            doc["packages"]["plugin@1.0.0"] = json!({"resolution":{"integrity":"sha512-plugin"},"peerDependencies":{"host":"^1.1.0"}});
            doc["snapshots"][format!("plugin@{pin}")] = json!({"dependencies":{"host":version}});
        }
        parse(doc)
    };
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"catalog":{"host":"^1"}}),
        &"12.30.1".parse().unwrap(),
    )
    .unwrap();
    let before = json!({"dependencies":{"host":"catalog:"}});
    let after = json!({"dependencies":{"host":"catalog:","plugin":"1.0.0"}});
    let report = Convergence::new(
        &make("1.0.0", false),
        &make("1.1.0", true),
        &[change("app", &before, &after)],
        ConvergeOptions {
            baseline_configuration: Some(&config),
            configuration: Some(&config),
            ..Default::default()
        },
    )
    .plan()
    .unwrap()
    .report;
    let group = report
        .groups
        .iter()
        .find(|g| g.path == ["catalogs", "default", "host"])
        .unwrap();
    assert_eq!(group.changed_importers, ["app"]);
    assert!(
        !group
            .decisions
            .iter()
            .any(|d| d.path.last().unwrap() == "specifier"),
        "{group:?}"
    );
    let version = group
        .decisions
        .iter()
        .find(|d| d.path == ["importers", "app", "dependencies", "host", "version"])
        .unwrap();
    assert_eq!(version.converged.as_deref(), Some("host@1.1.0"));
    assert_eq!(version.kind, DecisionKind::Required);
    assert!(version.reason.contains("plugin@1.0.0") && version.reason.contains("^1.1.0"));
}

#[test]
fn a_new_alias_can_expose_an_unexplained_artifact_change_without_a_version_change() {
    let make = |name: &str, digest: &str| {
        let manifest = json!({"dependencies": {name:"npm:tool@1.0.0"}});
        let lockfile = parse(json!({
            "lockfileVersion":"9.0",
            "importers":{".":{"dependencies":{name:{"specifier":"npm:tool@1.0.0","version":"tool@1.0.0"}}}},
            "packages":{"tool@1.0.0":{"resolution":{"integrity":digest}}},
            "snapshots":{"tool@1.0.0":{}}
        }));
        (manifest, lockfile)
    };
    let (before, base) = make("first", "sha512-first");
    let (after, candidate) = make("next", "sha512-second");
    let plan = Convergence::new(
        &base,
        &candidate,
        &[change(".", &before, &after)],
        Default::default(),
    )
    .plan()
    .unwrap();
    assert_eq!(plan.report.converged.packages_added, 0);
    assert_eq!(plan.report.converged.artifact_changes, 1);
    let digest = plan
        .report
        .groups
        .iter()
        .flat_map(|group| &group.decisions)
        .find(|decision| decision.path == ["packages", "tool@1.0.0", "resolution", "integrity"])
        .unwrap();
    assert_eq!(digest.kind, DecisionKind::Unresolved);
    assert_eq!(digest.baseline.as_deref(), Some("sha512-first"));
    assert_eq!(digest.converged.as_deref(), Some("sha512-second"));
}
