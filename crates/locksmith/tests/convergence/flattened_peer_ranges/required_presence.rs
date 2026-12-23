mod exclusive;

use super::{change, parse, workspace};
use locksmith::{
    ConvergeOptions, Lockfile, PeerRules, PeerVersionMatching, WorkspaceConfig, converge,
    inspect_peers,
};
use serde_json::{Value, json};

fn source(upgraded: bool, engine: &str) -> (Lockfile, Value) {
    let (lock, manifest) = workspace(upgraded, engine);
    let mut doc = lock.project().unwrap().clone();
    doc["settings"] =
        json!({"autoInstallPeers":true,"excludeLinksFromLockfile":false,"dedupePeers":true});
    doc["packages"]["widget@1.0.0"]["peerDependencies"]["engine"] = "2.4.8".into();
    if !upgraded {
        // Only the archive used the bare widget. The live entry loaded the
        // instance with engine 2.4.8 through the older bridge release.
        doc["snapshots"]["bridge@1.0.0(tag@1.0.0)(widget@1.0.0)"]["dependencies"]["widget"] =
            "1.0.0".into();
        doc["snapshots"]["widget@1.0.0"] = json!({});
        doc["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove("widget@1.0.0(engine@1.0.0)");
        doc["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove("engine@1.0.0");
        doc["packages"]
            .as_object_mut()
            .unwrap()
            .remove("engine@1.0.0");
    }
    let source = parse(doc);
    source.validate(Default::default()).unwrap();
    (source, manifest)
}

fn live_widget(lock: &Lockfile) -> (String, Option<&str>) {
    let doc = lock.project().unwrap();
    let entry = doc["importers"]["."]["dependencies"]["entry"]["version"]
        .as_str()
        .unwrap();
    let bridge = doc["snapshots"][format!("entry@{entry}")]["dependencies"]["bridge"]
        .as_str()
        .unwrap();
    let pin = doc["snapshots"][format!("bridge@{bridge}")]["dependencies"]["widget"]
        .as_str()
        .unwrap();
    let widget = format!("widget@{pin}");
    let engine = doc["snapshots"][&widget]["dependencies"]["engine"].as_str();
    (widget, engine)
}

fn assert_installed_binding(settings: Value, warns: bool) {
    let (base, before) = source(false, "2.4.8");
    let (installed, after) = source(true, "2.4.14");
    assert_eq!(live_widget(&base).1, Some("2.4.8"));
    assert_eq!(live_widget(&installed).1, Some("2.4.14"));
    let changes = [change(".", &before, &after)];
    let config = WorkspaceConfig::from_pnpm(&settings).unwrap();
    let options = ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };
    let result = converge(&base, &installed, &changes, options).unwrap();
    // The upgraded entry uses bridge 1. Its only complete source with
    // a bound widget is the installation. Bridge 2 had the older engine.
    let (widget, engine) = live_widget(&result);
    assert_eq!(engine, Some("2.4.14"));
    let rules = PeerRules::from_pnpm(&settings, PeerVersionMatching::Pnpm10).unwrap();
    let issues = inspect_peers(&result, &rules, None);
    assert_eq!(
        issues.iter().any(|i| i.snapshot == widget
            && i.peer == "engine"
            && i.resolved.as_deref() == Some("2.4.14")),
        warns
    );
    assert!(
        converge(&base, &result, &changes, options)
            .unwrap()
            .documents_equal(&result)
    );
}

#[test]
fn a_preexisting_range_warning_does_not_remove_a_required_module_from_the_live_path() {
    assert_installed_binding(json!({"dedupePeers":true}), true);
}

#[test]
fn allowing_the_installed_version_still_requires_the_live_engine_to_be_present() {
    assert_installed_binding(
        json!({"dedupePeers":true,"peerDependencyRules":{"allowedVersions":{"widget@1>engine":"2.4.14"}}}),
        false,
    );
}
