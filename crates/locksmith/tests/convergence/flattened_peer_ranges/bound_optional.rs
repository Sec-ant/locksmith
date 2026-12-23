use super::{change, converge, parse, workspace};
use locksmith::Lockfile;
use serde_json::{Value, json};

// The retired archive used a widget without the optional engine. The live
// entry can have a bound engine, an unbound one, or a different source pin.
fn optional_workspace(upgraded: bool, engine: Option<&str>) -> (Lockfile, Value) {
    let (lock, manifest) = workspace(upgraded, engine.unwrap_or("2.0.0"));
    let mut doc = lock.project().unwrap().clone();
    doc["packages"]["widget@1.0.0"]["peerDependenciesMeta"] = json!({"engine":{"optional":true}});
    let snapshots = doc["snapshots"].as_object_mut().unwrap();
    let mut unbind = |version: &str| {
        let pin = format!("1.0.0(engine@{version})");
        snapshots.remove(&format!("widget@{pin}")).unwrap();
        for record in snapshots.values_mut() {
            if record["dependencies"]["widget"] == pin {
                record["dependencies"]["widget"] = "1.0.0".into();
            }
        }
        snapshots.insert("widget@1.0.0".into(), json!({}));
    };
    if !upgraded {
        unbind("1.0.0");
    }
    if let Some(version) = engine {
        let key = format!("widget@1.0.0(engine@{version})");
        snapshots.insert(key, json!({"optionalDependencies":{"engine":version}}));
    } else {
        unbind("2.0.0");
    }
    (parse(doc), manifest)
}

fn loaded_engine(lock: &Lockfile) -> Option<&str> {
    let doc = lock.project().unwrap();
    let entry = doc["importers"]["."]["dependencies"]["entry"]["version"]
        .as_str()
        .unwrap();
    let bridge = doc["snapshots"][format!("entry@{entry}")]["dependencies"]["bridge"]
        .as_str()
        .unwrap();
    let widget = doc["snapshots"][format!("bridge@{bridge}")]["dependencies"]["widget"]
        .as_str()
        .unwrap();
    doc["snapshots"][format!("widget@{widget}")]["optionalDependencies"]["engine"].as_str()
}

#[test]
fn removing_an_archive_preserves_an_optional_peer_bound_on_both_live_paths() {
    let (base, before) = optional_workspace(false, Some("2.0.0"));
    let (native, after) = optional_workspace(true, Some("2.0.0"));
    assert_eq!(loaded_engine(&base), Some("2.0.0"));
    assert_eq!(loaded_engine(&native), Some("2.0.0"));
    let output = converge(
        &base,
        &native,
        &[change(".", &before, &after)],
        Default::default(),
    )
    .unwrap();
    assert_eq!(loaded_engine(&output), Some("2.0.0"));
}

#[test]
fn the_unbound_widget_remains_eligible_without_a_shared_satisfied_optional_peer() {
    for (old, installed) in [
        (Some("2.0.0"), None),
        (None, None),
        (Some("2.0.0"), Some("2.1.0")),
        (Some("1.1.0"), Some("1.1.0")),
    ] {
        let (base, before) = optional_workspace(false, old);
        let (native, after) = optional_workspace(true, installed);
        assert_eq!(loaded_engine(&base), old);
        assert_eq!(loaded_engine(&native), installed);
        let output = converge(
            &base,
            &native,
            &[change(".", &before, &after)],
            Default::default(),
        )
        .unwrap();
        assert_eq!(loaded_engine(&output), None);
    }
}
