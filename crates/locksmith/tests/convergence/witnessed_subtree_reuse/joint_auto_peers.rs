use super::{ADDED, BASE, installed_graph, json, lock, pin};
use locksmith::Lockfile;
use serde_json::Value;

const CLOCK: &str = "1.5.0";
const SCROLL: &str = "1.1.0";

fn panel(clock: &str, scroll: &str) -> String {
    format!("{BASE}(clock@{clock})(scroll@{scroll})")
}

// The archive retains the only installed panel release with its two peers.
// Other tools also retain clock@1 and scroll@1 as ordinary dependencies.
// Upgrading the SDK from 1 to 2 can introduce drift in both automatic peers.
fn workspace(sdk: &str, clock: &str, scroll: &str, supplies_scroll: bool) -> Value {
    let historical = panel(CLOCK, SCROLL);
    let consumer = panel(clock, scroll);
    let sdk_pin = if supplies_scroll {
        format!("{sdk}(clock@{clock})")
    } else {
        format!("{sdk}(clock@{clock})(scroll@{scroll})")
    };
    let imports = json!({
        ".":{},"archive":{"dependencies":{"clock":pin(CLOCK,CLOCK),"scroll":pin(SCROLL,SCROLL),
            "panel":pin(BASE,&historical)}},
        "tools":{"dependencies":{"compat":pin(BASE,BASE),"spare":pin(BASE,BASE)}},
        "feature":{"dependencies":{"sdk":pin(sdk,&sdk_pin)}}
    });
    let mut sdk_record =
        json!({"dependencies":{"panel":consumer},"transitivePeerDependencies":["clock","scroll"]});
    if supplies_scroll {
        sdk_record["dependencies"]["scroll"] = BASE.into();
        sdk_record["transitivePeerDependencies"] = json!(["clock"]);
    }
    let mut records = json!({
        "clock@1.0.0":{},"clock@1.5.0":{},"scroll@1.0.0":{},"scroll@1.1.0":{},
        "spare@1.0.0":{"dependencies":{"clock":BASE}},"compat@1.0.0":{"dependencies":{"scroll":BASE}},
        format!("panel@{historical}"):{"dependencies":{"clock":CLOCK,"scroll":SCROLL}},
        format!("sdk@{sdk_pin}"):sdk_record
    });
    records[format!("clock@{clock}")] = json!({});
    records[format!("panel@{consumer}")] = json!({"dependencies":{"clock":clock,"scroll":scroll}});
    let mut doc = lock(imports, records).project().unwrap().clone();
    doc["settings"] =
        json!({"autoInstallPeers":true,"dedupePeers":true,"excludeLinksFromLockfile":false});
    doc["packages"]["panel@1.0.0"]["peerDependencies"] = json!({"clock":"*","scroll":"^1"});
    doc
}

fn check_sdk_upgrade(supplies_scroll: bool) {
    let target = workspace(BASE, CLOCK, SCROLL, false);
    let installed = workspace(ADDED, ADDED, BASE, supplies_scroll);
    let result = installed_graph(&target, &installed);
    let doc = result.project().unwrap();
    let sdk = doc["importers"]["feature"]["dependencies"]["sdk"]["version"]
        .as_str()
        .unwrap();
    let sdk_edges = &doc["snapshots"][format!("sdk@{sdk}")]["dependencies"];
    let selected = sdk_edges["panel"].as_str().unwrap();
    let peers = &doc["snapshots"][format!("panel@{selected}")]["dependencies"];
    let archive = &doc["importers"]["archive"]["dependencies"]["panel"]["version"];
    assert_eq!(peers["clock"], CLOCK);
    if supplies_scroll {
        assert_eq!(sdk_edges["scroll"], BASE);
        assert_eq!(peers["scroll"], sdk_edges["scroll"]);
        assert_ne!(archive, selected);
    } else {
        assert_eq!(peers["scroll"], SCROLL);
        assert_eq!(archive, selected);
    }
    assert_eq!(
        doc["snapshots"]["compat@1.0.0"]["dependencies"]["scroll"],
        BASE
    );
    let expected_scroll = if supplies_scroll { BASE } else { SCROLL };
    assert_eq!(
        doc,
        &workspace(ADDED, CLOCK, expected_scroll, supplies_scroll)
    );
}

#[test]
fn two_drifting_auto_peers_can_reuse_the_only_recorded_assignment_of_the_consumer() {
    check_sdk_upgrade(false);
}

#[test]
fn v13_reuses_the_panels_recorded_direct_peers_through_the_sdks_inherited_bindings() {
    let target = Lockfile::parse(include_str!(
        "../../fixtures/joint-auto-peers/v13-base.yaml"
    ))
    .unwrap();
    let input = Lockfile::parse(include_str!(
        "../../fixtures/joint-auto-peers/v13-installed.yaml"
    ))
    .unwrap();
    let output = super::installed_locks(&target, &input, &["apps/feature"]);
    let doc = output.project().unwrap();
    let sdk = doc["importers"]["apps/feature"]["dependencies"]["sdk"]["version"]
        .as_str()
        .unwrap();
    let instance = &doc["snapshots"][format!("sdk@{sdk}")]["dependencies"]["panel"];
    assert_eq!(
        instance,
        &doc["importers"]["apps/archive"]["dependencies"]["panel"]["version"]
    );
    assert_eq!(
        doc["snapshots"][format!("panel@{}", instance.as_str().unwrap())]["dependencies"],
        json!({"clock":CLOCK,"scroll":SCROLL})
    );
    assert_eq!(
        doc["snapshots"]["spare@1.0.0"]["dependencies"]["clock"],
        BASE
    );
    assert_eq!(
        doc["snapshots"]["compat@1.0.0"]["dependencies"]["scroll"],
        BASE
    );
}

#[test]
fn v13_read_package_keeps_the_sdks_installed_peer_assignments() {
    let base = Lockfile::parse(include_str!(
        "../../fixtures/joint-auto-peers/v13-hook-base.yaml"
    ))
    .unwrap();
    let installed = Lockfile::parse(include_str!(
        "../../fixtures/joint-auto-peers/v13-hook-installed.yaml"
    ))
    .unwrap();
    let before = json!({"dependencies":{"sdk":BASE}});
    let after = json!({"dependencies":{"sdk":ADDED}});
    let merged = locksmith::converge_in_with_read_package(
        locksmith::FileRoots {
            lockfile_dir: std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
            home_dir: None,
        },
        &base,
        &installed,
        &[crate::change("apps/feature", &before, &after)],
        Default::default(),
    )
    .unwrap();
    let doc = merged.project().unwrap();
    let sdk = doc["importers"]["apps/feature"]["dependencies"]["sdk"]["version"]
        .as_str()
        .unwrap();
    let children = &doc["snapshots"][format!("sdk@{sdk}")]["dependencies"];
    // readPackage adds spare to each SDK. The archive's panel is also present,
    // but its clock and scroll have no installed SDK under this hook.
    assert_eq!(children["spare"], BASE);
    assert_eq!(children["panel"], panel(ADDED, BASE));
}

#[test]
fn restoring_a_consumers_clock_preserves_scroll_when_its_sdk_supplies_it() {
    check_sdk_upgrade(true);
}

#[test]
fn different_live_clocks_for_the_same_panel_cannot_select_a_new_importers_clock() {
    let mut target = workspace(BASE, CLOCK, SCROLL, false);
    let mut incoming = workspace(ADDED, ADDED, BASE, false);
    let old_sdk = target["importers"]["feature"]["dependencies"]["sdk"]["version"]
        .as_str()
        .unwrap();
    let key = format!("sdk@{old_sdk}");
    target["importers"]["feature"] = json!({});
    target["snapshots"].as_object_mut().unwrap().remove(&key);
    target["packages"]
        .as_object_mut()
        .unwrap()
        .remove("sdk@1.0.0");
    for doc in [&mut target, &mut incoming] {
        let second = panel(BASE, SCROLL);
        doc["importers"]["second"] = json!({"dependencies":{
            "clock":pin(BASE, BASE),"scroll":pin(SCROLL, SCROLL),"panel":pin(BASE, &second)
        }});
        doc["snapshots"][format!("panel@{second}")] =
            json!({"dependencies":{"clock":BASE,"scroll":SCROLL}});
    }
    // The new importer has no earlier SDK edge. Both existing clocks are
    // compatible, and each was actually loaded by the same panel release.
    let result = installed_graph(&target, &incoming);
    let doc = result.project().unwrap();
    let sdk = doc["importers"]["feature"]["dependencies"]["sdk"]["version"]
        .as_str()
        .unwrap();
    let selected = doc["snapshots"][format!("sdk@{sdk}")]["dependencies"]["panel"]
        .as_str()
        .unwrap();
    assert_eq!(
        doc["snapshots"][format!("panel@{selected}")]["dependencies"]["clock"],
        ADDED
    );
}

#[test]
fn an_unreachable_consumer_cannot_share_another_panels_clock_preference() {
    let mut target = workspace(BASE, CLOCK, SCROLL, false);
    let mut input = workspace(ADDED, ADDED, BASE, true);
    // The panel retains its archive instance. Both clocks are installed, but
    // the second consumer of the SDK's automatic clock has only an orphan in
    // the baseline. That consumer has no established preference.
    let prior = panel(CLOCK, SCROLL);
    let selected = panel(ADDED, BASE);
    for (doc, instance) in [(&mut target, &prior), (&mut input, &selected)] {
        doc["packages"]["soft@1.0.0"] = json!({"resolution":{"integrity":"sha512-soft"},"peerDependencies":{"clock":"*","scroll":"^1"}});
        doc["snapshots"][format!("soft@{instance}")] =
            doc["snapshots"][format!("panel@{instance}")].clone();
    }
    let sdk = input["importers"]["feature"]["dependencies"]["sdk"]["version"]
        .as_str()
        .unwrap()
        .to_owned();
    input["snapshots"][format!("sdk@{sdk}")]["dependencies"]["soft"] = selected.into();
    let before = super::manifest(&target, "feature");
    let after = super::manifest(&input, "feature");
    let out = locksmith::converge(
        &super::parse(target),
        &super::parse(input),
        &[crate::change("feature", &before, &after)],
        Default::default(),
    )
    .unwrap();
    let doc = out.project().unwrap();
    let sdk = doc["importers"]["feature"]["dependencies"]["sdk"]["version"]
        .as_str()
        .unwrap();
    for consumer in ["panel", "soft"] {
        let peer = doc["snapshots"][format!("sdk@{sdk}")]["dependencies"][consumer]
            .as_str()
            .unwrap();
        assert_eq!(
            doc["snapshots"][format!("{consumer}@{peer}")]["dependencies"]["clock"],
            ADDED
        );
    }
}

#[test]
fn a_v13_ordinary_fallback_does_not_choose_the_same_packages_new_direct_peer() {
    use locksmith::{MergeContext, MergeTarget, WorkspaceConfig, merge};
    use std::collections::BTreeMap;

    let [ancestor, target, incoming] = [
        include_str!("../../fixtures/joint-auto-peers/v13-fallback-ancestor.yaml"),
        include_str!("../../fixtures/joint-auto-peers/v13-fallback-target.yaml"),
        include_str!("../../fixtures/joint-auto-peers/v13-fallback-incoming.yaml"),
    ]
    .map(|text| Lockfile::parse(text).unwrap());
    let preferred = target.project().unwrap();
    let mut manifests: BTreeMap<_, _> = preferred["importers"]
        .as_object()
        .unwrap()
        .keys()
        .map(|id| (id.clone(), super::manifest(preferred, id)))
        .collect();
    manifests.insert("apps/feature".into(), json!({"dependencies":{"sdk":ADDED}}));
    let config=WorkspaceConfig::from_pnpm_version(&json!({"autoInstallPeers":true,"dedupePeers":true,"dedupePeerDependents":false,"resolvePeersFromWorkspaceRoot":false,"projectScopedOptionalPeers":true,"lockfile":{"format":"v13"}}),&"12.29.0".parse().unwrap()).unwrap();
    let context = MergeContext {
        target: MergeTarget::Ours,
        manifests: &manifests,
        configuration: &config,
        configurations: [&config; 3],
        patches: &BTreeMap::new(),
        registry: None,
    };
    let merged = merge(&ancestor, &target, &incoming, Some(&context)).unwrap();
    let doc = merged.project().unwrap();
    let sdk = doc["importers"]["apps/feature"]["dependencies"]["sdk"]["version"]
        .as_str()
        .unwrap();
    for name in ["panel", "soft"] {
        let consumer = doc["snapshots"][format!("sdk@{sdk}")]["dependencies"][name]
            .as_str()
            .unwrap();
        let record = &doc["snapshots"][format!("{name}@{consumer}")];
        let clock = ["dependencies", "optionalDependencies"]
            .iter()
            .find_map(|&group| record[group]["clock"].as_str());
        assert_eq!(clock, Some(ADDED), "{name}@{consumer}");
    }
    let soft = doc["importers"]["apps/pref"]["dependencies"]["soft"]["version"]
        .as_str()
        .unwrap();
    assert_eq!(
        doc["snapshots"][format!("soft@{soft}")]["dependencies"]["clock"],
        BASE
    );
}
