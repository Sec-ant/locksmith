use std::collections::BTreeMap;

use locksmith::{Lockfile, LockfileError, MergeContext, MergeTarget, Value, merge};
use serde_json::json;

use super::cfg;

fn importer_with_independent_registry_peer(host: &str, widget: &str) -> Value {
    let dir = format!("vendor/host-{host}");
    let file = format!("file:{dir}");
    let provider = format!("host@{file}");
    let reference = format!("{widget}(host@{host})");
    json!({
        "lockfileVersion":"9.0", "settings":{"autoInstallPeers":false,"excludeLinksFromLockfile":false},
        "importers":{".":{"dependencies":{
            "compat":{"specifier":file,"version":provider},
            "widget":{"specifier":"*","version":reference}
        }}},
        "packages":{
            &provider:{"resolution":{"directory":dir,"type":"directory"}},
            format!("host@{host}"):{"resolution":{"integrity":format!("sha512-host-{host}")}},
            format!("widget@{widget}"):{"resolution":{"integrity":format!("sha512-widget-{widget}")},"peerDependencies":{"host":"*"}}
        },
        "snapshots":{
            &provider:{},format!("host@{host}"): {},
            format!("widget@{reference}"):{"dependencies":{"host":host}}
        }
    })
}

fn merge_with_retained_widget(base: &Value) -> Result<Lockfile, LockfileError> {
    let parse = |doc: &Value| {
        let lock = Lockfile::parse(&doc.to_string()).unwrap();
        lock.validate(locksmith::ValidateOptions::default())
            .unwrap();
        lock
    };
    let theirs = importer_with_independent_registry_peer("1.0.0", "1.0.0");
    let ours = importer_with_independent_registry_peer("2.0.0", "2.0.0");
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{
            "compat":"file:vendor/host-2.0.0","widget":"1.0.0"
        }}),
    )]);
    let config = cfg(&json!({"autoInstallPeers":false}));
    merge(
        &parse(base),
        &parse(&ours),
        &parse(&theirs),
        Some(&MergeContext {
            target: MergeTarget::Theirs,
            manifests: &manifests,
            configurations: [&config; 3],
            configuration: &config,
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
}

fn assert_registry_peer_witness(base: &Value) {
    let result = merge_with_retained_widget(base).unwrap();
    let doc = result.project().unwrap();
    assert_eq!(
        doc["importers"]["."]["dependencies"]["widget"]["version"],
        "1.0.0(host@2.0.0)"
    );
    assert_eq!(
        doc["snapshots"]["widget@1.0.0(host@2.0.0)"]["dependencies"]["host"],
        "2.0.0"
    );
    result
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
}

#[test]
fn importer_peer_evidence_survives_a_registry_deprecation_notice() {
    let mut base = importer_with_independent_registry_peer("2.0.0", "1.0.0");
    base["packages"]["widget@1.0.0"]["deprecated"] = json!("use widget 2");
    assert_registry_peer_witness(&base);
}

fn add_widget_alias(doc: &mut Value, name: &str, host: &str) {
    let donor = importer_with_independent_registry_peer(host, "1.0.0");
    let widget = format!("widget@1.0.0(host@{host})");
    doc["importers"]["."]["devDependencies"][name] =
        json!({"specifier":"npm:widget@1.0.0","version":widget});
    let registry_host = format!("host@{host}");
    for (group, key) in [
        ("packages", "widget@1.0.0"),
        ("snapshots", &widget),
        ("packages", &registry_host),
        ("snapshots", &registry_host),
    ] {
        doc[group][key] = donor[group][key].clone();
    }
}

#[test]
fn importer_peer_evidence_can_come_from_another_name_for_the_same_release() {
    let mut base = importer_with_independent_registry_peer("2.0.0", "2.0.0");
    add_widget_alias(&mut base, "legacy-widget", "2.0.0");
    assert_registry_peer_witness(&base);
}

#[test]
fn competing_aliases_without_a_matching_direct_pin_require_resolution() {
    let mut base = importer_with_independent_registry_peer("2.0.0", "2.0.0");
    add_widget_alias(&mut base, "legacy-widget", "2.0.0");
    add_widget_alias(&mut base, "second-widget", "1.0.0");
    assert!(matches!(
        merge_with_retained_widget(&base),
        Err(LockfileError::ResolutionRequired { path, .. }) if path == ["importers", ".", "widget"]
    ));
}
