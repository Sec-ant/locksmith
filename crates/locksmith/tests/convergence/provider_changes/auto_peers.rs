use super::super::{change, lock, parse};
use locksmith::{
    ConvergeOptions, Lockfile, MergeContext, MergeTarget, WorkspaceConfig, converge, merge,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug)]
enum HostRequirement {
    Compatible,
    RequiresNew,
    ProvidedBySuite,
    ProvidedByRoot,
}

// The target installs widget@1, while an incoming suite adds widget@2 and addon.
// Host publishes one different child per release, so changing the provider must
// also select the whole closure of that release.
fn branch(
    stable: bool,
    feature: bool,
    host: &str,
    requirement: HostRequirement,
    flat: bool,
) -> (Lockfile, BTreeMap<String, Value>) {
    let mut importers = json!({".":{},"stable":{},"feature":{}});
    let mut snapshots = json!({});
    let mut manifests = BTreeMap::from([
        (".".into(), json!({})),
        ("stable".into(), json!({})),
        ("feature".into(), json!({})),
    ]);
    let mut direct = |id: &str, name: &str, spec: &str, pin: &str| {
        importers[id]["dependencies"][name] = json!({"specifier":spec,"version":pin});
        manifests.get_mut(id).unwrap()["dependencies"][name] = spec.into();
    };
    let bound = |version: &str, host: &str| format!("{version}(host@{host})");
    if stable {
        direct("stable", "widget", "1.0.0", &bound("1.0.0", "1.0.0"));
        // Keep the stable importer's local provider when the edited workspace root supplies another.
        if matches!(requirement, HostRequirement::ProvidedByRoot) {
            direct("stable", "host", "1.0.0", "1.0.0");
        }
    }
    let suite = if matches!(requirement, HostRequirement::ProvidedBySuite) {
        "1.0.0".into()
    } else {
        bound("1.0.0", host)
    };
    if feature {
        direct("feature", "suite", "1.0.0", &suite);
        if matches!(requirement, HostRequirement::ProvidedByRoot) {
            direct(".", "host", "2.0.0", "2.0.0");
        }
    }
    if stable {
        snapshots = json!({
            "leaf@1.0.0":{},
            "host@1.0.0":{"dependencies":{"leaf":"1.0.0"}},
            "widget@1.0.0(host@1.0.0)":{"dependencies":{"host":"1.0.0"}}
        });
    }
    if feature {
        let plugin = bound("2.0.0", host);
        let addon = bound("1.0.0", host);
        snapshots[format!("leaf@{host}")] = json!({});
        snapshots[format!("host@{host}")] = json!({"dependencies":{"leaf":host}});
        snapshots["utility@1.0.0"] = json!({});
        snapshots[format!("widget@{plugin}")] =
            json!({"dependencies":{"host":host,"utility":"1.0.0"}});
        snapshots[format!("addon@{addon}")] = json!({"dependencies":{"host":host}});
        let mut body = json!({"dependencies":{"widget":plugin,"addon":addon}});
        if matches!(requirement, HostRequirement::ProvidedBySuite) {
            body["dependencies"]["host"] = host.into();
        } else {
            body["transitivePeerDependencies"] = json!(["host"]);
        }
        snapshots[format!("suite@{suite}")] = body;
    }
    let mut doc = lock(importers, snapshots).project().unwrap().clone();
    doc["settings"] = json!({"autoInstallPeers":true,"excludeLinksFromLockfile":false});
    if flat {
        doc["settings"]["dedupePeers"] = true.into();
    }
    if stable {
        doc["packages"]["widget@1.0.0"]["peerDependencies"] = json!({"host":"^1"});
    }
    if feature {
        doc["packages"]["widget@2.0.0"]["peerDependencies"] = json!({"host":"*"});
        let range = if matches!(requirement, HostRequirement::RequiresNew) {
            "^2"
        } else {
            "*"
        };
        doc["packages"]["addon@1.0.0"]["peerDependencies"] = json!({"host":range});
    }
    (parse(doc), manifests)
}

#[test]
fn new_consumers_share_a_compatible_target_provider_across_convergence_and_both_merge_targets() {
    for (requirement, flat) in [
        (HostRequirement::RequiresNew, true),
        (HostRequirement::ProvidedBySuite, false),
        (HostRequirement::ProvidedByRoot, true),
        (HostRequirement::Compatible, false),
        (HostRequirement::Compatible, true),
    ] {
        let mut config = WorkspaceConfig::default();
        config.resolution.lock.dedupe_peers = flat;
        let options = ConvergeOptions {
            configuration: Some(&config),
            no_orphans: true,
            ..Default::default()
        };
        let branch = |stable, feature, host| branch(stable, feature, host, requirement, flat);
        let (ancestor, _) = branch(false, false, "2.0.0");
        let (target, before) = branch(true, false, "2.0.0");
        let (incoming, _) = branch(false, true, "2.0.0");
        let (installed, manifests) = branch(true, true, "2.0.0");
        let expected_host = if matches!(requirement, HostRequirement::Compatible) {
            "1.0.0"
        } else {
            "2.0.0"
        };
        let (expected, _) = branch(true, true, expected_host);
        let changes: Vec<_> = manifests
            .iter()
            .filter(|(id, manifest)| before.get(*id) != Some(*manifest))
            .map(|(id, manifest)| change(id, &before[id], manifest))
            .collect();
        let converged = converge(&target, &installed, &changes, options).unwrap();
        assert_eq!(
            converged.project(),
            expected.project(),
            "{requirement:?} converge"
        );
        assert!(
            converge(&target, &installed, &changes, Default::default())
                .unwrap()
                .documents_equal(&expected),
            "{requirement:?} with inferred lock settings (dedupePeers={flat})"
        );
        assert!(
            converge(&target, &converged, &changes, options)
                .unwrap()
                .documents_equal(&converged)
        );
        for (left, right, preferred) in [
            (&target, &incoming, MergeTarget::Ours),
            (&incoming, &target, MergeTarget::Theirs),
        ] {
            let context = MergeContext {
                target: preferred,
                manifests: &manifests,
                configuration: &config,
                configurations: [&config; 3],
                patches: &BTreeMap::new(),
                registry: None,
            };
            let result = merge(&ancestor, left, right, Some(&context)).unwrap();
            assert_eq!(
                result.project(),
                expected.project(),
                "{requirement:?} {preferred:?}"
            );
            result.validate(Default::default()).unwrap();
            let (left, right) = match preferred {
                MergeTarget::Ours => (&target, &result),
                MergeTarget::Theirs => (&result, &target),
            };
            assert!(
                merge(&ancestor, left, right, Some(&context))
                    .unwrap()
                    .documents_equal(&result),
                "{requirement:?} {preferred:?}"
            );
        }
    }
}

#[test]
fn the_selected_parent_override_admits_an_existing_automatic_peer() {
    let by_parent = json!({"addon>host":"^2","addon@1.0.0>host":"*"});
    let nonmatching_artifact = json!({"addon>host@^3":"npm:alt@1.0.0"});
    let matching_artifact = json!({"addon>host@^1 || ^2":"npm:alt@1.0.0"});
    let deletion = json!({"addon>host@^3":"-"});
    let catalog = |range| json!({"overrides":{"addon>host@^2":"catalog:peer-host"},"catalogs":{"peer-host":{"host":range}}});
    // pnpm writes the effective catalog value to both the qualified override
    // and the peer declaration, where the published addon originally had ^2.
    for (settings, locked_rules, range, expected) in [
        (json!({"overrides":by_parent}), by_parent, "*", "1.0.0"),
        (json!({"overrides":deletion}), deletion, "^1 || ^2", "1.0.0"),
        (
            json!({"overrides":nonmatching_artifact}),
            nonmatching_artifact,
            "^1 || ^2",
            "1.0.0",
        ),
        (
            json!({"overrides":matching_artifact}),
            matching_artifact,
            "^1 || ^2",
            "1.0.0",
        ),
        (
            catalog(">=1"),
            json!({"addon>host@^2":">=1"}),
            ">=1",
            "1.0.0",
        ),
        (
            catalog(">=2"),
            json!({"addon>host@^2":">=2"}),
            ">=2",
            "2.0.0",
        ),
    ] {
        let config =
            WorkspaceConfig::from_pnpm_version(&settings, &"12.29.0".parse().unwrap()).unwrap();
        let make = |feature, host| {
            let (lock, manifests) = branch(true, feature, host, HostRequirement::Compatible, false);
            let mut document = lock.project().unwrap().clone();
            document["overrides"] = locked_rules.clone();
            if feature {
                document["packages"]["addon@1.0.0"]["peerDependencies"]["host"] = range.into();
            }
            (parse(document), manifests)
        };
        let (target, before) = make(false, "1.0.0");
        let (installed, after) = make(true, "2.0.0");
        let result = converge(
            &target,
            &installed,
            &[change("feature", &before["feature"], &after["feature"])],
            ConvergeOptions {
                configuration: Some(&config),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            result.documents_equal(&make(true, expected).0),
            "{settings}"
        );
    }
}

#[test]
fn a_new_consumer_keeps_its_chosen_host_when_two_target_versions_are_equally_suitable() {
    for (range, expected) in [("*", "2.0.0"), (">=1.5.0", "1.5.0")] {
        let make = |added| {
            let (lock, manifests) =
                branch(true, added, "2.0.0", HostRequirement::Compatible, false);
            let mut doc = lock.project().unwrap().clone();
            doc["importers"]["pinned"] =
                json!({"dependencies":{"host":{"specifier":"1.5.0","version":"1.5.0"}}});
            doc["packages"]["host@1.5.0"] = json!({"resolution":{"integrity":"sha512-target"}});
            doc["snapshots"]["host@1.5.0"] = json!({});
            if added {
                doc["packages"]["addon@1.0.0"]["peerDependencies"]["host"] = range.into();
            }
            (parse(doc), manifests)
        };
        let (target, before) = make(false);
        let (installed, after) = make(true);
        let result = converge(
            &target,
            &installed,
            &[change("feature", &before["feature"], &after["feature"])],
            Default::default(),
        )
        .unwrap();
        let doc = result.project().unwrap();
        let suite = doc["importers"]["feature"]["dependencies"]["suite"]["version"]
            .as_str()
            .unwrap();
        let addon = doc["snapshots"][format!("suite@{suite}")]["dependencies"]["addon"]
            .as_str()
            .unwrap();
        assert_eq!(
            doc["snapshots"][format!("addon@{addon}")]["dependencies"]["host"],
            expected
        );
    }
}

#[test]
fn crossing_the_peer_suffix_limit_uses_the_hash_format_of_the_selected_pnpm() {
    let make = |added| {
        let mut projects = json!({"stable":{"dependencies":{"collector":{"specifier":"1.0.0","version":"1.0.0"}}},"feature":{}});
        let mut records =
            json!({"collector@1.0.0":{"dependencies":{"host":"1.23.456"}},"host@1.23.456":{}});
        if added {
            projects["feature"]["dependencies"] =
                json!({"widget":{"specifier":"1.0.0","version":"1.0.0(host@2.0.0)"}});
            records["widget@1.0.0(host@2.0.0)"] = json!({"dependencies":{"host":"2.0.0"}});
            records["host@2.0.0"] = json!({});
        }
        let mut doc = lock(projects, records).project().unwrap().clone();
        doc["settings"] = json!({"autoInstallPeers":true,"excludeLinksFromLockfile":false,"peersSuffixMaxLength":10});
        if added {
            doc["packages"]["widget@1.0.0"]["peerDependencies"] = json!({"host":"*"});
        }
        parse(doc)
    };
    let target = make(false);
    let incoming = make(true);
    let before = json!({});
    let after = json!({"dependencies":{"widget":"1.0.0"}});
    // Both pnpm versions spell the shorter installed key identically. The
    // longer target token crosses their configured ten-character threshold.
    for (runner, widget, host) in [
        (
            Some("9.15.9"),
            "1.0.0(ciffulvxutndbmtown6vubipua)",
            "1.23.456",
        ),
        (
            Some("12.29.0"),
            "1.0.0(8f3a1932ef46e7fad535b65c793c6cc0)",
            "1.23.456",
        ),
        (None, "1.0.0(host@2.0.0)", "2.0.0"),
    ] {
        let config = runner.map(|v| {
            WorkspaceConfig::from_pnpm_version(
                &json!({"peersSuffixMaxLength":10}),
                &v.parse().unwrap(),
            )
            .unwrap()
        });
        let out = converge(
            &target,
            &incoming,
            &[change("feature", &before, &after)],
            ConvergeOptions {
                configuration: config.as_ref(),
                ..Default::default()
            },
        )
        .unwrap();
        let graph = out.project().unwrap();
        assert_eq!(
            graph["importers"]["feature"]["dependencies"]["widget"]["version"],
            widget
        );
        assert_eq!(
            graph["snapshots"][format!("widget@{widget}")]["dependencies"]["host"],
            host
        );
    }
}

#[test]
fn a_text_merge_reuses_the_target_provider_only_with_its_witnessed_child_artifact() {
    let (target, _) = branch(true, false, "2.0.0", HostRequirement::Compatible, false);
    let (incoming, manifests) = branch(true, true, "2.0.0", HostRequirement::Compatible, false);
    let config = WorkspaceConfig::default();
    let context = MergeContext {
        target: MergeTarget::Ours,
        manifests: &manifests,
        configurations: [&config; 3],
        configuration: &config,
        patches: &BTreeMap::new(),
        registry: None,
    };
    for replaced in [false, true] {
        let mut doc = incoming.project().unwrap().clone();
        let leaf = &mut doc["packages"]["leaf@1.0.0"];
        if replaced {
            leaf["resolution"]["integrity"] = "sha512-replaced".into();
        } else {
            leaf["deprecated"] = "use a newer release".into();
        }
        let candidate = parse(doc);
        let out = context
            .resolve_candidate(&candidate, [&target, &target, &candidate], |_| Ok(None))
            .unwrap()
            .unwrap();
        let graph = out.project().unwrap();
        assert_eq!(
            graph["packages"]["leaf@1.0.0"],
            candidate.project().unwrap()["packages"]["leaf@1.0.0"]
        );
        let expected = if replaced { "2.0.0" } else { "1.0.0" };
        let suite = graph["importers"]["feature"]["dependencies"]["suite"]["version"]
            .as_str()
            .unwrap();
        let widget = graph["snapshots"][format!("suite@{suite}")]["dependencies"]["widget"]
            .as_str()
            .unwrap();
        assert_eq!(
            graph["snapshots"][format!("widget@{widget}")]["dependencies"]["host"],
            expected
        );
    }
}

#[test]
fn a_siblings_peer_and_its_ordinary_child_observe_the_same_concrete_provider() {
    let make = |added: bool| {
        let mut projects = json!({
            "stable":{"dependencies":{"alpha":{"specifier":"1.0.0","version":"1.0.0(host@1.0.0)"}}},
            "guard":{"dependencies":{"host":{"specifier":"2.0.0","version":"2.0.0"}}},"feature":{}
        });
        let mut records = json!({"host@1.0.0":{},"host@2.0.0":{},"alpha@1.0.0(host@1.0.0)":{"dependencies":{"host":"1.0.0"}}});
        if added {
            let alpha = "1.0.0(host@2.0.0)";
            let reader = format!("1.0.0(alpha@{alpha})");
            projects["feature"]["dependencies"] =
                json!({"suite":{"specifier":"1.0.0","version":alpha}});
            records[format!("suite@{alpha}")] = json!({"dependencies":{"alpha":alpha,"reader":reader},"transitivePeerDependencies":["host"]});
            records[format!("alpha@{alpha}")] = json!({"dependencies":{"host":"2.0.0"}});
            records[format!("reader@{reader}")] =
                json!({"dependencies":{"alpha":alpha,"observer":reader}});
            records[format!("observer@{reader}")] = json!({"dependencies":{"alpha":alpha}});
        }
        let mut doc = lock(projects, records).project().unwrap().clone();
        doc["packages"]["alpha@1.0.0"]["peerDependencies"] = json!({"host":"*"});
        if added {
            for pkg in ["reader@1.0.0", "observer@1.0.0"] {
                doc["packages"][pkg]["peerDependencies"] = json!({"alpha":"*"});
            }
        }
        parse(doc)
    };
    let result = converge(
        &make(false),
        &make(true),
        &[change(
            "feature",
            &json!({}),
            &json!({"dependencies":{"suite":"1.0.0"}}),
        )],
        Default::default(),
    )
    .unwrap();
    let graph = result.project().unwrap();
    let suite = graph["importers"]["feature"]["dependencies"]["suite"]["version"]
        .as_str()
        .unwrap();
    let subtree = &graph["snapshots"][format!("suite@{suite}")]["dependencies"];
    let supplied = subtree["alpha"].as_str().unwrap();
    let reader = subtree["reader"].as_str().unwrap();
    let reader = &graph["snapshots"][format!("reader@{reader}")]["dependencies"];
    let observer = reader["observer"].as_str().unwrap();
    assert_eq!(reader["alpha"], supplied);
    assert_eq!(
        graph["snapshots"][format!("observer@{observer}")]["dependencies"]["alpha"],
        supplied
    );
    assert_eq!(
        graph["importers"]["guard"]["dependencies"]["host"]["version"],
        "2.0.0"
    );
}

#[test]
fn v13_keeps_a_bound_optional_peer_with_the_required_peer_that_supplies_it() {
    let make = |added: bool, provider: &str| {
        let mut doc = json!({
            "lockfileVersion":"13.0","projects":{"stable":{"dependencies":{"widget":"1.0.0"}},"feature":{},"packages/local":{}},
            "packages":{
                "widget@1.0.0":{"integrity":"sha512-old","peerDependencies":{"host":{"specifier":"^1","version":"1.0.0"}}},
                "host@1.0.0":{"integrity":"sha512-one"},
                "adapter@1.0.0":{"integrity":"sha512-adapter","peerDependencies":{"engine":{"specifier":"^3","version":"3.0.0"}}},
                "engine@3.0.0":{"integrity":"sha512-engine"}
            }
        });
        if added {
            doc["projects"]["feature"]["dependencies"] = json!({"suite":"1.0.0"});
            doc["packages"]["suite@1.0.0"] = json!({"integrity":"sha512-suite","dependencies":{"widget":"2.0.0","addon":"1.0.0"},
                "peerDependencies":{"host":{"version":provider,"below":true}}});
            doc["packages"]["widget@2.0.0"] = json!({"integrity":"sha512-new","peerDependencies":{"host":{"specifier":"*","version":provider}}});
            doc["packages"]["addon@1.0.0"] = json!({"integrity":"sha512-addon","peerDependencies":{"host":{"specifier":"*","version":provider,"optional":true}}});
            if provider == "2.0.0" {
                doc["packages"]["host@2.0.0"] = json!({"integrity":"sha512-two"});
            }
        }
        for release in ["host@1.0.0", "host@2.0.0"] {
            if let Some(host) = doc["packages"].get_mut(release) {
                host["dependencies"] = json!({"adapter":"1.0.0","local":"link:packages/local"});
                host["peerDependencies"] = json!({"engine":{"version":"3.0.0","below":true}});
            }
        }
        parse(doc)
    };
    let out = converge(
        &make(false, "1.0.0"),
        &make(true, "2.0.0"),
        &[change(
            "feature",
            &json!({}),
            &json!({"dependencies":{"suite":"1.0.0"}}),
        )],
        Default::default(),
    )
    .unwrap();
    let serialized = out.to_yaml(Default::default()).unwrap();
    assert!(
        Lockfile::parse(&serialized)
            .unwrap()
            .documents_equal(&make(true, "1.0.0"))
    );
}

#[derive(Clone, Copy, Debug)]
enum EnginePeer {
    Undeclared,
    Required,
    OptionalUnbound,
}

#[test]
fn a_reused_hosts_own_peers_must_fit_the_new_consumer_scope() {
    use EnginePeer::{OptionalUnbound, Required, Undeclared};
    // host@1.0.0 is already locked under the stable consumer. Its own optional
    // peer can stay unbound only in a feature workspace that supplies no engine.
    for (old_engine, new_engine, supplied, reuse) in [
        (Required, Required, None, true),
        (Required, Undeclared, Some("3.0.0"), true),
        (Required, Undeclared, Some("4.0.0"), false),
        (OptionalUnbound, OptionalUnbound, None, true),
        (OptionalUnbound, Undeclared, None, true),
        (OptionalUnbound, Undeclared, Some("3.0.0"), false),
    ] {
        let make = |added: bool| {
            let mut projects = json!({"stable":{},"feature":{}});
            let mut snapshots = json!({});
            let mut feature = json!({});
            for (id, host, engine) in [
                ("stable", "1.0.0", old_engine),
                ("feature", "2.0.0", new_engine),
            ] {
                if id == "feature" && !added {
                    continue;
                }
                let host_pin = match engine {
                    Required => {
                        snapshots["engine@3.0.0"] = json!({});
                        let pin = format!("{host}(engine@3.0.0)");
                        snapshots[format!("host@{pin}")] =
                            json!({"dependencies":{"engine":"3.0.0"}});
                        pin
                    }
                    Undeclared | OptionalUnbound => {
                        snapshots[format!("host@{host}")] = json!({});
                        host.to_owned()
                    }
                };
                let widget = format!("{host}(host@{host_pin})");
                snapshots[format!("widget@{widget}")] = json!({"dependencies":{"host":host_pin}});
                projects[id]["dependencies"]["widget"] = json!({"specifier":host,"version":widget});
                if id == "feature" {
                    feature["dependencies"]["widget"] = host.into();
                    if let Some(engine) = supplied {
                        snapshots[format!("engine@{engine}")] = json!({});
                        projects[id]["dependencies"]["engine"] =
                            json!({"specifier":engine,"version":engine});
                        feature["dependencies"]["engine"] = engine.into();
                    }
                }
            }
            let mut doc = lock(projects, snapshots).project().unwrap().clone();
            for (version, engine) in [("1.0.0", old_engine), ("2.0.0", new_engine)] {
                if version == "2.0.0" && !added {
                    continue;
                }
                doc["packages"][format!("widget@{version}")]["peerDependencies"] =
                    json!({"host":"*"});
                let host = &mut doc["packages"][format!("host@{version}")];
                if !matches!(engine, Undeclared) {
                    host["peerDependencies"] = json!({"engine":"^3"});
                }
                if matches!(engine, OptionalUnbound) {
                    host["peerDependenciesMeta"] = json!({"engine":{"optional":true}});
                }
            }
            (parse(doc), feature)
        };
        let (target, before) = make(false);
        let (installed, after) = make(true);
        let result = converge(
            &target,
            &installed,
            &[change("feature", &before, &after)],
            Default::default(),
        )
        .unwrap();
        let graph = result.project().unwrap();
        let widget = graph["importers"]["feature"]["dependencies"]["widget"]["version"]
            .as_str()
            .unwrap();
        let expected = if reuse {
            if matches!(old_engine, Required) {
                "1.0.0(engine@3.0.0)"
            } else {
                "1.0.0"
            }
        } else {
            "2.0.0"
        };
        assert_eq!(
            graph["snapshots"][format!("widget@{widget}")]["dependencies"]["host"],
            expected,
            "{old_engine:?}, {new_engine:?}, supplied={supplied:?}"
        );
    }
}

#[test]
fn a_reused_host_must_preserve_the_engine_independently_inherited_by_its_suite() {
    let make = |added, linked| {
        let (token, engine) = if linked {
            ("apps+engine", "link:apps/engine")
        } else {
            ("3.0.0", "3.0.0")
        };
        let host = format!("1.0.0(engine@{token})");
        let widget = format!("1.0.0(host@{host})");
        let mut projects = json!({
            "stable":{"dependencies":{"widget":{"specifier":"1.0.0","version":widget}}},
            "feature":{}
        });
        let mut snapshots = json!({
            format!("host@{host}"):{"dependencies":{"engine":engine}},
            format!("widget@{widget}"):{"dependencies":{"host":host}}
        });
        if linked {
            projects["apps/engine"] = json!({});
            projects["stable"]["dependencies"]["engine"] =
                json!({"specifier":"workspace:*","version":"link:../apps/engine"});
        } else {
            snapshots["engine@3.0.0"] = json!({});
            projects["stable"]["dependencies"]["engine"] =
                json!({"specifier":engine,"version":engine});
        }
        if added {
            let host = "2.0.0(engine@4.0.0)";
            let widget = format!("2.0.0(host@{host})");
            let suite = format!("1.0.0(engine@4.0.0)(host@{host})");
            projects["feature"]["dependencies"] =
                json!({"suite":{"specifier":"1.0.0","version":suite}});
            snapshots["engine@4.0.0"] = json!({});
            snapshots[format!("host@{host}")] = json!({"dependencies":{"engine":"4.0.0"}});
            snapshots["tool@1.0.0(engine@4.0.0)"] = json!({"dependencies":{"engine":"4.0.0"}});
            snapshots[format!("widget@{widget}")] = json!({"dependencies":{"host":host}});
            snapshots[format!("suite@{suite}")] = json!({"dependencies":{"widget":widget,"tool":"1.0.0(engine@4.0.0)"},"transitivePeerDependencies":["engine","host"]});
        }
        let mut doc = lock(projects, snapshots).project().unwrap().clone();
        doc["packages"]["widget@1.0.0"]["peerDependencies"] = json!({"host":"^1"});
        doc["packages"]["host@1.0.0"]["peerDependencies"] = json!({"engine":"*"});
        if added {
            doc["packages"]["widget@2.0.0"]["peerDependencies"] = json!({"host":"*"});
            doc["packages"]["host@2.0.0"]["peerDependencies"] = json!({"engine":"*"});
            doc["packages"]["tool@1.0.0"]["peerDependencies"] = json!({"engine":"^4"});
        }
        parse(doc)
    };
    for linked in [false, true] {
        let output = converge(
            &make(false, linked),
            &make(true, linked),
            &[change(
                "feature",
                &json!({}),
                &json!({"dependencies":{"suite":"1.0.0"}}),
            )],
            Default::default(),
        )
        .unwrap();
        let graph = output.project().unwrap();
        let suite = graph["importers"]["feature"]["dependencies"]["suite"]["version"]
            .as_str()
            .unwrap();
        let children = &graph["snapshots"][format!("suite@{suite}")]["dependencies"];
        let child = |owner: &str, pin: &Value, name: &str| {
            &graph["snapshots"][format!("{owner}@{}", pin.as_str().unwrap())]["dependencies"][name]
        };
        let host = child("widget", &children["widget"], "host");
        assert_eq!(child("host", host, "engine"), "4.0.0");
        assert_eq!(child("tool", &children["tool"], "engine"), "4.0.0");
        let stable_widget = &graph["importers"]["stable"]["dependencies"]["widget"]["version"];
        let stable_host = child("widget", stable_widget, "host");
        assert_eq!(
            child("host", stable_host, "engine"),
            if linked { "link:apps/engine" } else { "3.0.0" }
        );
    }
}

#[test]
fn a_read_package_install_keeps_an_automatic_peer_when_new_consumers_lack_target_instances() {
    let (target, before) = branch(true, false, "1.0.0", HostRequirement::Compatible, true);
    let (native, after) = branch(true, true, "2.0.0", HostRequirement::Compatible, true);
    let settings = json!({"dedupePeers":true});
    let config = WorkspaceConfig::from_pnpm(&settings).unwrap();
    let changes = [change("feature", &before["feature"], &after["feature"])];
    let result = locksmith::converge_in_with_read_package(
        locksmith::FileRoots {
            lockfile_dir: std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
            home_dir: None,
        },
        &target,
        &native,
        &changes,
        ConvergeOptions {
            configuration: Some(&config),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(result.documents_equal(&native));
    config
        .verify_converged_publications(&result, &target, &native, None)
        .unwrap();

    let (ancestor, _) = branch(false, false, "2.0.0", HostRequirement::Compatible, true);
    let (incoming, _) = branch(false, true, "2.0.0", HostRequirement::Compatible, true);
    let (sources, final_config, merge) = MergeTarget::Ours
        .workspace_configurations(
            after.get("."),
            [&ancestor, &target, &incoming].map(Into::into),
            [&settings; 3],
            &settings,
        )
        .unwrap();
    let context = MergeContext {
        target: MergeTarget::Ours,
        manifests: &after,
        configuration: &final_config,
        configurations: sources.each_ref(),
        patches: &BTreeMap::new(),
        registry: None,
    };
    let (reused, _) = branch(true, true, "1.0.0", HostRequirement::Compatible, true);
    assert!(merge.merge(&context).unwrap().documents_equal(&reused));
    let witnessed = |candidate: &Lockfile| {
        Ok(config
            .verify_converged_publications(candidate, &target, &native, None)
            .is_ok())
    };
    let merged = merge
        .merge_with_verified_subtrees(
            &context,
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
            |_| Ok(None),
            Some(&witnessed),
        )
        .unwrap();
    assert!(merged.documents_equal(&result));
}
