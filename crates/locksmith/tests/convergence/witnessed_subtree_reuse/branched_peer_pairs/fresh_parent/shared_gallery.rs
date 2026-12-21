use super::super::super::installed_workspaces;
use super::super::{OUTER, workspace_suites};
use super::{
    ADDED, BASE, GALLERY, child_bindings, feature_suites, gallery, json, pin, relay, renderer,
    suite, workspace,
};
use serde_json::Value;

// The two workspaces have different modes before the SDK update and use the
// same mode afterwards. A catalog retains each old gallery and its suite.
fn two_histories(release: &str, host: &str, style: &str, engine: &str) -> Value {
    let mut doc = workspace(release, host, true);
    let old_gallery = gallery(BASE, BASE);
    let other_gallery = gallery(BASE, OUTER);
    let old_relay = relay(BASE, BASE, true);
    let other_relay = relay(BASE, OUTER, true);
    let other_suite = suite(BASE, style);
    let meter = format!("{BASE}(mode@{OUTER})");
    let paint = format!("{BASE}(style@{style})");
    let theme = renderer(engine);
    for (name, version) in [("mode", OUTER), ("style", style), ("engine", engine)] {
        let key = format!("{name}@{version}");
        if doc["packages"].get(&key).is_none() {
            doc["packages"][&key] = json!({"resolution":{"integrity":format!("sha512-{key}")}});
        }
        doc["snapshots"][key] = json!({});
    }
    let snapshots = &mut doc["snapshots"];
    snapshots[format!("paint@{paint}")] = json!({"dependencies":{"style":style}});
    snapshots[format!("renderer@{theme}")] = json!({"dependencies":{"engine":engine}});
    let mut other = snapshots[format!("suite@{}", suite(BASE, ADDED))].clone();
    other["dependencies"]["paint"] = paint.into();
    other["dependencies"]["renderer"] = theme.clone().into();
    snapshots[format!("suite@{other_suite}")] = other;
    let mut other = snapshots[format!("relay@{old_relay}")].clone();
    other["dependencies"]["gallery"] = other_gallery.clone().into();
    snapshots[format!("relay@{other_relay}")] = other;
    let mut other = snapshots[format!("gallery@{old_gallery}")].clone();
    other["dependencies"]["suite"] = other_suite.clone().into();
    other["dependencies"]["relay"] = other_relay.clone().into();
    other["dependencies"]["meter"] = meter.clone().into();
    snapshots[format!("gallery@{other_gallery}")] = other;
    snapshots[format!("meter@{meter}")] = json!({"dependencies":{"mode":OUTER}});

    let mut catalog = doc["importers"]["catalog"].clone();
    for (name, spec, reference) in [
        ("gallery", BASE, other_gallery.as_str()),
        ("mode", OUTER, OUTER),
        ("renderer", BASE, theme.as_str()),
        ("engine", engine, engine),
        ("suite", BASE, other_suite.as_str()),
        ("style", style, style),
    ] {
        catalog["dependencies"][name] = pin(spec, reference);
    }
    doc["importers"]["mirror-catalog"] = catalog;
    let mut mirror = doc["importers"]["feature"].clone();
    if release == BASE {
        let old_sdk = mirror["dependencies"]["sdk"]["version"].as_str().unwrap();
        let other_sdk = format!("{BASE}(host@{BASE})(mode@{OUTER})(renderer@{BASE})(style@{BASE})");
        let mut sdk = doc["snapshots"][format!("sdk@{old_sdk}")].clone();
        sdk["dependencies"]["relay"] = other_relay.into();
        doc["snapshots"][format!("sdk@{other_sdk}")] = sdk;
        mirror["dependencies"]["mode"] = pin(OUTER, OUTER);
        mirror["dependencies"]["sdk"] = pin(BASE, &other_sdk);
    }
    doc["importers"]["mirror"] = mirror;
    doc
}

fn unify_workspaces(style: &str, engine: &str) -> locksmith::Lockfile {
    let base = two_histories(BASE, BASE, style, engine);
    let incoming = two_histories(ADDED, ADDED, style, engine);
    for (workspace, prior) in [("feature", GALLERY), ("mirror", engine)] {
        let [_, old] = workspace_suites(&base, workspace);
        let [_, installed] = workspace_suites(&incoming, workspace);
        assert_eq!(child_bindings(&base, old).1, prior);
        assert_eq!(child_bindings(&incoming, installed).1, ADDED);
    }
    let out = installed_workspaces(&base, &incoming, &["feature", "mirror"]);
    let doc = out.project().unwrap();
    assert_eq!(
        doc["importers"]["feature"]["dependencies"]["sdk"],
        doc["importers"]["mirror"]["dependencies"]["sdk"]
    );
    out
}

#[test]
fn two_workspaces_reusing_one_gallery_can_recover_a_suite_their_histories_agree_on() {
    let out = unify_workspaces(ADDED, GALLERY);
    let doc = out.project().unwrap();
    let [short, long] = feature_suites(doc);
    assert_eq!(child_bindings(doc, short).1, BASE);
    assert_eq!(child_bindings(doc, long).1, GALLERY);
}

#[test]
fn a_shared_gallery_cannot_adopt_the_engine_only_its_mirrors_old_catalog_supplied() {
    let out = unify_workspaces(OUTER, "5.0.0");
    let doc = out.project().unwrap();
    let [_, long] = feature_suites(doc);
    let engine = child_bindings(doc, long).1;
    // The installed gallery has engine@2. Its final relay supplies the
    // engine@4 suite, which a staged native installation can also select.
    assert!(engine == ADDED || engine == GALLERY);
    let historic = doc["importers"]["mirror-catalog"]["dependencies"]["suite"]["version"]
        .as_str()
        .unwrap();
    assert_eq!(child_bindings(doc, historic).1, "5.0.0");
}
