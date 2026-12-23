mod shared_range_replacements;

mod corrected_peer_instance;
mod cycle_layout;
mod evidence;
mod external_peer_closure;
mod group_transitives;
mod inherited_peer;
mod install_group_engines;
mod optional_parent_scope;
mod required_peers;
mod retained_owner;
mod root_cycle;
mod shared_provider_evidence;
mod shared_provider_move;

use super::{change, parse};
use locksmith::{
    ConvergeOptions, FormatOptions, Lockfile, RegistryMetadata, RegistryRequest, converge,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const INTEGRITY: &str = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";

fn document(parent: &str, adapter: &str, host: &str, hash: bool) -> Value {
    let peer = format!("host@{host}");
    let suffix = if hash {
        format!("{:x}", Sha256::digest(peer.as_bytes()))[..32].to_owned()
    } else {
        peer
    };
    let bound = format!("{adapter}({suffix})");
    json!({
        "lockfileVersion":"9.0",
        "importers":{".":{"dependencies":{"parent":{"specifier":parent,"version":parent}}}},
        "packages":{
            format!("parent@{parent}"):{"resolution":{"integrity":INTEGRITY}},
            format!("adapter@{adapter}"):{"resolution":{"integrity":INTEGRITY},"peerDependencies":{"host":"^1"}},
            format!("host@{host}"):{"resolution":{"integrity":INTEGRITY}}
        },
        "snapshots":{
            format!("parent@{parent}"):{"dependencies":{"adapter":bound,"host":host}},
            format!("adapter@{bound}"):{"dependencies":{"host":host}},
            format!("host@{host}"):{}
        }
    })
}

fn published(mut manifest: Value) -> RegistryMetadata {
    let mut registry = RegistryMetadata::default();
    manifest["name"] = "parent".into();
    manifest["version"] = "2.0.0".into();
    manifest["dist"] = json!({"integrity":INTEGRITY,"tarball":"https://example.org/parent.tgz"});
    registry
        .insert(
            &RegistryRequest::Manifest {
                name: "parent".into(),
                version: "2.0.0".into(),
            },
            manifest,
            "https://example.org/",
            false,
        )
        .unwrap();
    registry
}

fn upgrade(baseline: &Lockfile, installed: &Lockfile, declaration: Option<Value>) -> Lockfile {
    let registry = declaration.map(published);
    let before = json!({"dependencies":{"parent":"1.0.0"}});
    let after = json!({"dependencies":{"parent":"2.0.0"}});
    let changes = [change(".", &before, &after)];
    let options = ConvergeOptions {
        registry: registry.as_ref(),
        no_orphans: true,
        ..Default::default()
    };
    let result = converge(baseline, installed, &changes, options).unwrap();
    result
        .validate(locksmith::ValidateOptions {
            no_orphans: true,
            ..Default::default()
        })
        .unwrap();
    let again = converge(baseline, &result, &changes, options).unwrap();
    assert_eq!(
        result.to_yaml(FormatOptions::default()).unwrap(),
        again.to_yaml(FormatOptions::default()).unwrap()
    );
    result
}

#[test]
fn a_published_range_reuses_the_target_subtree_with_the_same_concrete_peer() {
    let declaration = json!({"dependencies":{"adapter":"^1","host":"^1"}});
    for (prior_hash, installed_hash) in [(false, false), (false, true), (true, false), (true, true)]
    {
        let base = parse(document("1.0.0", "1.0.0", "1.0.0", prior_hash));
        let installed = parse(document("2.0.0", "1.1.0", "1.0.0", installed_hash));
        let result = upgrade(&base, &installed, Some(declaration.clone()));
        let p = result.project().unwrap();
        assert_eq!(
            p["snapshots"]["parent@2.0.0"],
            base.project().unwrap()["snapshots"]["parent@1.0.0"]
        );
        let no_evidence = upgrade(&base, &installed, None);
        assert!(no_evidence.documents_equal(&installed));
        let pinned = upgrade(
            &base,
            &installed,
            Some(json!({"dependencies":{"adapter":"~1.1.0","host":"^1"}})),
        );
        assert!(pinned.documents_equal(&installed));
    }
}

#[test]
fn a_sibling_peer_keeps_its_local_provider_and_a_different_binding_cannot_fold() {
    let declaration = json!({"dependencies":{"adapter":"^1","host":"^1"}});
    for hash in [false, true] {
        let base = parse(document("1.0.0", "1.0.0", "1.0.0", hash));
        let installed = parse(document("2.0.0", "1.1.0", "1.1.0", hash));
        let result = upgrade(&base, &installed, Some(declaration.clone()));
        assert!(result.documents_equal(&installed));
    }
}

#[test]
fn final_parent_override_limits_the_published_ordinary_edge() {
    let make = |parent, adapter| {
        let mut doc = document(parent, adapter, "1.0.0", false);
        doc["overrides"] = json!({"parent@2.0.0>adapter":"1.1.0"});
        parse(doc)
    };
    let base = make("1.0.0", "1.0.0");
    let installed = make("2.0.0", "1.1.0");
    let result = upgrade(
        &base,
        &installed,
        Some(json!({"dependencies":{"adapter":"^1","host":"^1"}})),
    );
    assert!(result.documents_equal(&installed));
}

#[test]
fn the_restored_subtree_owns_records_reachable_only_through_the_discarded_donor_edge() {
    let make = |parent, adapter, group: &str| {
        let mut doc = document(parent, adapter, "1.0.0", false);
        let key = format!("adapter@{adapter}(host@1.0.0)");
        doc["snapshots"][key]["dependencies"]["shared"] = "1.0.0".into();
        for name in ["shared@1.0.0", "leaf@1.0.0"] {
            doc["packages"][name] = json!({"resolution":{"integrity":INTEGRITY}});
        }
        doc["snapshots"]["shared@1.0.0"] = json!({group:{"leaf":"1.0.0"}});
        doc["snapshots"]["leaf@1.0.0"] = json!({});
        if group == "optionalDependencies" {
            doc["snapshots"]["leaf@1.0.0"]["optional"] = true.into();
        }
        parse(doc)
    };
    let base = make("1.0.0", "1.0.0", "dependencies");
    let installed = make("2.0.0", "1.1.0", "optionalDependencies");
    let result = upgrade(
        &base,
        &installed,
        Some(json!({"dependencies":{"adapter":"^1","host":"^1"}})),
    );
    assert_eq!(
        result.project().unwrap()["snapshots"]["shared@1.0.0"],
        base.project().unwrap()["snapshots"]["shared@1.0.0"]
    );
}

#[test]
fn contextual_merge_prefers_a_reachable_target_child_in_an_adopted_subtree() {
    use locksmith::{MergeContext, MergeTarget, WorkspaceConfig, merge};
    use std::collections::BTreeMap;
    let importers = json!({".":{}, "stable":{}, "feature":{}});
    let settings = json!({"autoInstallPeers":true,"excludeLinksFromLockfile":false});
    let ancestor =
        parse(json!({"lockfileVersion":"9.0","settings":settings,"importers":importers}));
    let branch = |id: &str, parent, adapter| {
        let mut doc = document(parent, adapter, "1.0.0", false);
        let selected = doc["importers"]["."].take();
        doc["importers"] = importers.clone();
        doc["importers"][id] = selected;
        doc["settings"] = settings.clone();
        parse(doc)
    };
    let stable = branch("stable", "1.0.0", "1.0.0");
    let feature = branch("feature", "2.0.0", "1.1.0");
    let manifests = BTreeMap::from([
        (".".into(), json!({})),
        ("stable".into(), json!({"dependencies":{"parent":"1.0.0"}})),
        ("feature".into(), json!({"dependencies":{"parent":"2.0.0"}})),
    ]);
    let registry = published(json!({"dependencies":{"adapter":"^1","host":"^1"}}));
    let empty = RegistryMetadata::default();
    let config = WorkspaceConfig::default();
    for (left, right, preferred) in [
        (&stable, &feature, MergeTarget::Ours),
        (&feature, &stable, MergeTarget::Theirs),
    ] {
        for (evidence, expected) in [
            (&empty, "1.1.0(host@1.0.0)"),
            (&registry, "1.0.0(host@1.0.0)"),
        ] {
            let context = MergeContext {
                target: preferred,
                manifests: &manifests,
                configuration: &config,
                configurations: [&config; 3],
                patches: &BTreeMap::new(),
                registry: Some(evidence),
            };
            let result = merge(&ancestor, left, right, Some(&context)).unwrap();
            assert_eq!(
                result.project().unwrap()["snapshots"]["parent@2.0.0"]["dependencies"]["adapter"],
                expected
            );
            result
                .validate(locksmith::ValidateOptions {
                    no_orphans: true,
                    ..Default::default()
                })
                .unwrap();
            let (left, right) = match preferred {
                MergeTarget::Ours => (&stable, &result),
                MergeTarget::Theirs => (&result, &stable),
            };
            assert!(
                merge(&ancestor, left, right, Some(&context))
                    .unwrap()
                    .documents_equal(&result)
            );
        }
    }
}

#[test]
fn a_flattened_child_suffix_preserves_the_concrete_provider_instance() {
    let make = |parent, adapter, seed: &str, hash| {
        let mut doc = document(parent, adapter, "1.0.0", hash);
        let host = format!("1.0.0(seed@{seed})");
        doc["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove("host@1.0.0");
        doc["packages"]["host@1.0.0"]["peerDependencies"] = json!({"seed":"*"});
        doc["packages"][format!("seed@{seed}")] = json!({"resolution":{"integrity":INTEGRITY}});
        doc["snapshots"][format!("seed@{seed}")] = json!({});
        doc["snapshots"][format!("host@{host}")] = json!({"dependencies":{"seed":seed}});
        let root = format!("parent@{parent}");
        let child = format!(
            "adapter@{}",
            doc["snapshots"][&root]["dependencies"]["adapter"]
                .as_str()
                .unwrap()
        );
        doc["snapshots"][&root]["dependencies"]["seed"] = seed.into();
        doc["snapshots"][&root]["dependencies"]["host"] = host.clone().into();
        doc["snapshots"][&child]["dependencies"]["host"] = host.into();
        parse(doc)
    };
    for hash in [false, true] {
        let base = make("1.0.0", "1.0.0", "1.0.0", hash);
        let installed = make("2.0.0", "1.1.0", "2.0.0", hash);
        let declaration = json!({"dependencies":{"adapter":"^1","host":"1.0.0","seed":"2.0.0"}});
        assert!(upgrade(&base, &installed, Some(declaration)).documents_equal(&installed));
    }
}

#[test]
fn a_shared_parent_restores_its_local_provider_together_with_its_bound_child() {
    let make = |entry: &str, runtime: &str| {
        let mut doc = document("1.0.0", "1.0.0", runtime, false);
        doc["importers"]["."]["dependencies"]["entry"] = json!({"specifier":entry,"version":entry});
        doc["packages"][format!("entry@{entry}")] = json!({"resolution":{"integrity":INTEGRITY}});
        doc["snapshots"][format!("entry@{entry}")] = json!({"dependencies":{"parent":"1.0.0"}});
        parse(doc)
    };
    let baseline = make("1.0.0", "1.0.0");
    let installed = make("2.0.0", "1.1.0");
    let before = json!({"dependencies":{"parent":"1.0.0","entry":"1.0.0"}});
    let after = json!({"dependencies":{"parent":"1.0.0","entry":"2.0.0"}});
    let changes = [change(".", &before, &after)];
    let result = converge(&baseline, &installed, &changes, Default::default()).unwrap();
    assert_eq!(
        result.project().unwrap()["snapshots"]["parent@1.0.0"],
        baseline.project().unwrap()["snapshots"]["parent@1.0.0"]
    );
    assert!(
        converge(&baseline, &result, &changes, Default::default())
            .unwrap()
            .documents_equal(&result)
    );
}

#[test]
fn a_witnessed_parent_can_reuse_a_local_group_within_its_required_node_range() {
    let changes = |entry: &str| json!({"dependencies":{"entry":entry}});
    for (required_node, expected) in [(None, "1.1.0"), (Some(">=20"), "1.0.0")] {
        let make = |entry: &str, runtime: &str| {
            let mut doc = document("1.0.0", "1.0.0", runtime, false);
            doc["importers"]["."]["dependencies"] =
                json!({"entry":{"specifier":entry,"version":entry}});
            doc["packages"][format!("entry@{entry}")] =
                json!({"resolution":{"integrity":INTEGRITY}});
            doc["snapshots"][format!("entry@{entry}")] = json!({"dependencies":{"parent":"1.0.0"}});
            if runtime == "1.0.0" {
                doc["packages"]["host@1.0.0"]["engines"] = json!({"node":">=18"});
            }
            if let Some(range) = required_node {
                doc["packages"]["parent@1.0.0"]["engines"] = json!({"node":range});
            }
            parse(doc)
        };
        let baseline = make("1.0.0", "1.0.0");
        let installed = make("2.0.0", "1.1.0");
        let result = converge(
            &baseline,
            &installed,
            &[change(".", &changes("1.0.0"), &changes("2.0.0"))],
            Default::default(),
        )
        .unwrap();
        assert_eq!(
            result.project().unwrap()["snapshots"]["parent@1.0.0"]["dependencies"]["host"],
            expected
        );
    }
}

#[test]
fn shared_paths_keep_an_installed_child_that_relaxes_the_previous_node_requirement() {
    let make = |entry: &str, leaf: &str, engine: &str| {
        parse(json!({
            "lockfileVersion":"9.0","importers":{".":{"dependencies":{
                "shared":{"specifier":"1.0.0","version":"1.0.0"},
                "entry":{"specifier":entry,"version":entry}}}},
            "packages":{"shared@1.0.0":{"resolution":{"integrity":INTEGRITY}},
                format!("entry@{entry}"):{"resolution":{"integrity":INTEGRITY}},
                format!("leaf@{leaf}"):{"resolution":{"integrity":INTEGRITY},"engines":{"node":engine}}},
            "snapshots":{"shared@1.0.0":{"dependencies":{"leaf":leaf}},
                format!("entry@{entry}"):{"dependencies":{"shared":"1.0.0"}},
                format!("leaf@{leaf}"):{}}
        }))
    };
    let old = make("1.0.0", "1.1.0", ">=20.19.0");
    let new = make("2.0.0", "1.0.0", ">=14");
    let manifest = |entry: &str| json!({"dependencies":{"entry":entry,"shared":"1.0.0"}});
    let before = manifest("1.0.0");
    let after = manifest("2.0.0");
    let changes = [change(".", &before, &after)];
    let result = converge(&old, &new, &changes, Default::default()).unwrap();
    assert!(result.documents_equal(&new));
    assert!(
        converge(&old, &result, &changes, Default::default())
            .unwrap()
            .documents_equal(&result)
    );
}

pub(super) fn shared_suite(tool: &str) -> Value {
    let suite = "1.0.0(browser@1.0.0)";
    let browser = format!("1.0.0(suite@1.0.0)(tool@{tool})");
    let plugin = format!("1.0.0(tool@{tool})");
    let direct = |version: &str| json!({"version":version,"specifier":"1.0.0"});
    json!({"lockfileVersion":"9.0",
        "settings":{"autoInstallPeers":true, "excludeLinksFromLockfile":false},
        "importers":{".":{},"stable":{"dependencies":{"suite":direct(suite)}},
            "app":{"dependencies":{"suite":direct(suite),"browser":direct(&browser),"tool":{"specifier":tool,"version":tool}}}},
        "packages":{
            "suite@1.0.0":{"resolution":{"integrity":INTEGRITY},"peerDependencies":{"browser":"1.0.0"}},
            "browser@1.0.0":{"resolution":{"integrity":INTEGRITY},"peerDependencies":{"suite":"1.0.0"}},
            "plugin@1.0.0":{"resolution":{"integrity":INTEGRITY},"peerDependencies":{"tool":"^1"}},
            format!("tool@{tool}"):{"resolution":{"integrity":INTEGRITY}}},
        "snapshots":{
            format!("suite@{suite}"):{"dependencies":{"browser":browser,"plugin":plugin,"tool":tool}},
            format!("browser@{browser}"):{"dependencies":{"suite":suite},"transitivePeerDependencies":["tool"]},
            format!("plugin@{plugin}"):{"dependencies":{"tool":tool}},
            format!("tool@{tool}"):{}}
    })
}

#[test]
fn an_independently_selected_peer_can_require_the_local_provider_of_a_shared_consumer() {
    let manifest =
        |tool: &str| json!({"dependencies":{"suite":"1.0.0","browser":"1.0.0","tool":tool}});
    let before = manifest("1.0.0");
    let after = manifest("1.1.0");
    let changes = [change("app", &before, &after)];
    let config = locksmith::WorkspaceConfig::default();
    let options = ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };
    for browser_uses_plugin in [false, true] {
        let [base, donor] = ["1.0.0", "1.1.0"].map(|tool| {
            let mut doc = shared_suite(tool);
            if browser_uses_plugin {
                let browser = format!("browser@1.0.0(suite@1.0.0)(tool@{tool})");
                doc["snapshots"][browser]["dependencies"]["plugin"] =
                    format!("1.0.0(tool@{tool})").into();
            }
            parse(doc)
        });
        let result = converge(&base, &donor, &changes, options).unwrap();
        assert!(result.documents_equal(&donor));
        assert!(
            converge(&base, &result, &changes, options)
                .unwrap()
                .documents_equal(&result)
        );
    }
}

#[test]
fn a_shortened_peer_token_cannot_hide_a_second_changed_provider() {
    let installed = |tool: &str, dye: &str| {
        let mut doc = shared_suite(tool);
        let browser = format!("1.0.0(suite@1.0.0)(theme@1.0.0)(tool@{tool})");
        let theme = format!("1.0.0(dye@{dye})");
        let snapshots = doc["snapshots"].as_object_mut().unwrap();
        let old_browser = format!("browser@1.0.0(suite@1.0.0)(tool@{tool})");
        let mut body = snapshots.remove(&old_browser).unwrap();
        body["dependencies"]["theme"] = theme.as_str().into();
        snapshots.insert(format!("browser@{browser}"), body);
        doc["snapshots"]["suite@1.0.0(browser@1.0.0)"]["dependencies"]["browser"] =
            browser.as_str().into();
        doc["packages"]["browser@1.0.0"]["peerDependencies"]["theme"] = "1.0.0".into();
        doc["packages"]["theme@1.0.0"] =
            json!({"resolution":{"integrity":INTEGRITY},"peerDependencies":{"dye":"*"}});
        doc["packages"][format!("dye@{dye}")] = json!({"resolution":{"integrity":INTEGRITY}});
        doc["snapshots"][format!("theme@{theme}")] = json!({"dependencies":{"dye":dye}});
        doc["snapshots"][format!("dye@{dye}")] = json!({});
        let deps = &mut doc["importers"]["app"]["dependencies"];
        deps["browser"]["version"] = browser.into();
        deps["theme"] = json!({"specifier":"1.0.0","version":theme});
        let manifest = json!({"dependencies":{"browser":"1.0.0","suite":"1.0.0",
            "theme":"1.0.0","tool":tool}});
        (parse(doc), manifest)
    };
    let (base, before) = installed("1.0.0", "1.0.0");
    let (candidate, after) = installed("1.1.0", "2.0.0");
    let config = locksmith::WorkspaceConfig::default();
    let options = ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };
    assert!(matches!(
        converge(&base, &candidate, &[change("app", &before, &after)], options),
        Err(locksmith::LockfileError::Conflicts(conflicts)) if conflicts.iter().any(|c|
            c.kind == locksmith::ConflictKind::SharedDependency
                && c.path == ["snapshots", "suite@1.0.0(browser@1.0.0)"])
    ));
}

#[test]
fn an_unmet_installed_peer_does_not_witness_a_different_unsatisfied_target_range() {
    let mut baseline = document("1.0.0", "1.0.0", "1.0.0", false);
    let mut installed = document("2.0.0", "1.1.0", "1.0.0", false);
    baseline["packages"]["adapter@1.0.0"]["peerDependencies"]["host"] = "^1.3.0".into();
    installed["packages"]["adapter@1.1.0"]["peerDependencies"]["host"] = "^1.2.0".into();
    let installed = parse(installed);
    let result = upgrade(
        &parse(baseline),
        &installed,
        Some(json!({"dependencies":{"adapter":"^1","host":"^1"}})),
    );
    assert!(result.documents_equal(&installed));
}

#[test]
fn an_ordinary_edge_can_reuse_a_release_with_a_wider_caret_engine_range() {
    let mut baseline = document("1.0.0", "1.0.0", "1.0.0", false);
    let mut installed = document("2.0.0", "1.1.0", "1.0.0", false);
    baseline["packages"]["adapter@1.0.0"]["engines"] =
        json!({"node":"^18.0.0 || ^20.0.0 || >=22.0.0"});
    installed["packages"]["adapter@1.1.0"]["engines"] = json!({"node":"^20.19.0 || >=22.12.0"});
    let baseline = parse(baseline);
    let result = upgrade(
        &baseline,
        &parse(installed),
        Some(json!({"dependencies":{"adapter":"^1","host":"^1"}})),
    );
    assert_eq!(
        result.project().unwrap()["snapshots"]["parent@2.0.0"]["dependencies"]["adapter"],
        baseline.project().unwrap()["snapshots"]["parent@1.0.0"]["dependencies"]["adapter"]
    );
}

#[test]
fn a_transitive_binding_can_witness_the_only_concrete_instance_of_a_local_provider() {
    let make = |entry: &str, tool: &str| {
        let local = format!("{tool}(seed@1.0.0)");
        let bound = format!("1.0.0(tool@{tool})");
        let published = json!({"resolution":{"integrity":INTEGRITY}});
        parse(
            json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{
                "group":{"specifier":"1.0.0","version":"1.0.0"},"entry":{"specifier":entry,"version":entry}}}},
                "packages":{"group@1.0.0":published,format!("entry@{entry}"):published,"seed@1.0.0":published,
                    format!("tool@{tool}"):{"resolution":{"integrity":INTEGRITY},"peerDependencies":{"seed":"1.0.0"}},
                    "wrapper@1.0.0":published,"middle@1.0.0":published,"consumer@1.0.0":{"resolution":{"integrity":INTEGRITY},"peerDependencies":{"tool":"^1"}}},
                "snapshots":{"group@1.0.0":{"dependencies":{"tool":local,"wrapper":bound,"seed":"1.0.0"}},
                    format!("entry@{entry}"):{"dependencies":{"group":"1.0.0"}},"seed@1.0.0":{},
                    format!("tool@{local}"):{"dependencies":{"seed":"1.0.0"}},
                    format!("wrapper@{bound}"):{"dependencies":{"middle":bound},"transitivePeerDependencies":["tool"]},
                    format!("middle@{bound}"):{"dependencies":{"consumer":bound},"transitivePeerDependencies":["tool"]},
                    format!("consumer@{bound}"):{"dependencies":{"tool":local}}}
            }),
        )
    };
    let old = make("1.0.0", "1.0.0");
    let new = make("2.0.0", "1.1.0");
    let manifest = |entry: &str| json!({"dependencies":{"group":"1.0.0","entry":entry}});
    let before = manifest("1.0.0");
    let after = manifest("2.0.0");
    let changes = [change(".", &before, &after)];
    let result = converge(&old, &new, &changes, Default::default()).unwrap();
    assert_eq!(
        result.project().unwrap()["snapshots"]["group@1.0.0"],
        old.project().unwrap()["snapshots"]["group@1.0.0"]
    );
    assert!(
        converge(&old, &result, &changes, Default::default())
            .unwrap()
            .documents_equal(&result)
    );

    // A different local release cannot stand in for the one named by the wrapper.
    let mut separate = old.project().unwrap().clone();
    let local = "1.2.0(seed@1.0.0)";
    separate["packages"]["tool@1.2.0"] = separate["packages"]["tool@1.0.0"].clone();
    separate["snapshots"][format!("tool@{local}")] =
        separate["snapshots"]["tool@1.0.0(seed@1.0.0)"].clone();
    separate["snapshots"]["group@1.0.0"]["dependencies"]["tool"] = local.into();
    let result = converge(&parse(separate), &new, &changes, Default::default());
    assert!(
        matches!(result, Err(locksmith::LockfileError::Conflicts(rows)) if rows.iter().any(|r| {
            r.kind == locksmith::ConflictKind::SharedDependency && r.path == ["snapshots", "group@1.0.0"]
        }))
    );
}

#[test]
fn a_checked_install_can_supply_an_external_peer_to_a_shared_parent_and_its_ordinary_child() {
    let make = |entry: &str, child: &str, seed: &str| {
        let host = format!("1.0.0(seed@{seed})");
        let group = "1.0.0(host@1.0.0)";
        let adapter = format!("{child}(host@1.0.0)");
        let published = json!({"resolution":{"integrity":INTEGRITY}});
        parse(
            json!({"lockfileVersion":"9.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
                "importers":{".":{"dependencies":{"group":{"specifier":"1.0.0","version":group},"entry":{"specifier":entry,"version":entry}}}},
                "packages":{"group@1.0.0":{"resolution":{"integrity":INTEGRITY},"peerDependencies":{"host":"1.0.0"}},
                    format!("child@{child}"):{"resolution":{"integrity":INTEGRITY},"peerDependencies":{"host":"1.0.0"}},
                    "host@1.0.0":{"resolution":{"integrity":INTEGRITY},"peerDependencies":{"seed":"*"}},
                    format!("seed@{seed}"):published,format!("entry@{entry}"):published,"fixed@1.0.0":published},
                "snapshots":{format!("group@{group}"):{"dependencies":{"host":host,"child":adapter,"fixed":"1.0.0"}},
                    "fixed@1.0.0":{},
                    format!("child@{adapter}"):{"dependencies":{"host":host}},
                    format!("host@{host}"):{"dependencies":{"seed":seed}},format!("seed@{seed}"): {},
                    format!("entry@{entry}"):{"dependencies":{"group":group}}}
            }),
        )
    };
    let old = make("1.0.0", "1.0.0", "1.0.0");
    let new = make("2.0.0", "1.1.0", "2.0.0");
    let manifest = |entry: &str| json!({"dependencies":{"group":"1.0.0","entry":entry}});
    let before = manifest("1.0.0");
    let after = manifest("2.0.0");
    let changes = [change(".", &before, &after)];
    let config = locksmith::WorkspaceConfig::default();
    let options = ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };
    let result = converge(&old, &new, &changes, options).unwrap();
    assert!(result.documents_equal(&new));
    assert!(
        converge(&old, &result, &changes, options)
            .unwrap()
            .documents_equal(&result)
    );

    let mut independent = new.project().unwrap().clone();
    independent["snapshots"]["child@1.1.0(host@1.0.0)"]["dependencies"]["host"] =
        "1.0.0(seed@3.0.0)".into();
    independent["packages"]["seed@3.0.0"] = json!({"resolution":{"integrity":INTEGRITY}});
    independent["snapshots"]["host@1.0.0(seed@3.0.0)"] = json!({"dependencies":{"seed":"3.0.0"}});
    independent["snapshots"]["seed@3.0.0"] = json!({});
    let mut unsatisfied = new.project().unwrap().clone();
    unsatisfied["packages"]["child@1.1.0"]["peerDependencies"]["host"] = "^2".into();
    let mut repacked_provider = new.project().unwrap().clone();
    repacked_provider["packages"]["host@1.0.0"]["resolution"]["integrity"] =
        "sha512-repacked".into();
    let mut repacked_parent = new.project().unwrap().clone();
    repacked_parent["packages"]["group@1.0.0"]["resolution"]["integrity"] =
        "sha512-repacked".into();
    for graph in [independent, unsatisfied, repacked_provider, repacked_parent] {
        assert!(matches!(
            converge(&old, &parse(graph), &changes, options),
            Err(locksmith::LockfileError::Conflicts(conflicts)) if conflicts.iter().any(|c|
                c.kind == locksmith::ConflictKind::SharedDependency
                    && c.path == ["snapshots", "group@1.0.0(host@1.0.0)"])
        ));
    }
}

#[test]
fn two_spellings_of_the_same_linked_peer_can_witness_an_ordinary_child() {
    // pnpm's filename encoder truncates the linked peer token at 100 UTF-16
    // units. Both spellings happen to parse as registry release versions.
    let path = format!("1.0.0-{}", "a".repeat(110));
    let link = format!("link:{path}");
    let make = |parent: &str, adapter: &str, token: &str| {
        let mut doc = document(parent, adapter, "1.0.0", false);
        let old = format!("adapter@{adapter}(host@1.0.0)");
        let reference = format!("{adapter}(host@{token})");
        let mut record = doc["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove(&old)
            .unwrap();
        record["dependencies"]["host"] = link.clone().into();
        doc["snapshots"][format!("adapter@{reference}")] = record;
        doc["snapshots"][format!("parent@{parent}")]["dependencies"] =
            json!({"adapter":reference,"host":link});
        doc["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove("host@1.0.0");
        doc["packages"]
            .as_object_mut()
            .unwrap()
            .remove("host@1.0.0");
        doc["importers"][&path] = json!({});
        parse(doc)
    };
    let baseline = make("1.0.0", "1.0.0", &path[..100]);
    let candidate = make("2.0.0", "1.1.0", &path);
    let result = upgrade(
        &baseline,
        &candidate,
        Some(json!({"dependencies":{"adapter":"^1","host":"^1"}})),
    );
    assert_eq!(
        result.project().unwrap()["snapshots"]["parent@2.0.0"]["dependencies"]["adapter"],
        baseline.project().unwrap()["snapshots"]["parent@1.0.0"]["dependencies"]["adapter"]
    );
}
