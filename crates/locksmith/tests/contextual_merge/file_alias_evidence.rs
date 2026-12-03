use std::collections::BTreeMap;

use locksmith::{
    Lockfile, LockfileError, MergeContext, MergeTarget, ValidateOptions, Value, merge,
};
use serde_json::json;

use super::cfg;

fn importer_with_registry_peer(directory: &str, host: &str, widget: &str) -> Value {
    let dir = format!("vendor/host-{directory}");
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

fn merge_inputs(
    base: &Value,
    ours: &Value,
    theirs: &Value,
    target: MergeTarget,
) -> Result<Lockfile, LockfileError> {
    let parse = |doc: &Value| {
        let lock = Lockfile::parse(&doc.to_string()).unwrap();
        lock.validate(ValidateOptions {
            no_orphans: true,
            ..Default::default()
        })
        .unwrap();
        lock
    };
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{
            "compat":"file:vendor/host-2.0.0","widget":"1.0.0"
        }}),
    )]);
    let config = cfg(&json!({"autoInstallPeers":false}));
    merge(
        &parse(base),
        &parse(ours),
        &parse(theirs),
        Some(&MergeContext {
            target,
            manifests: &manifests,
            configurations: [&config; 3],
            configuration: &config,
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
}

fn merge_with_retained_widget(base: &Value) -> Result<Lockfile, LockfileError> {
    let theirs = importer_with_registry_peer("1.0.0", "1.0.0", "1.0.0");
    let ours = importer_with_registry_peer("2.0.0", "2.0.0", "2.0.0");
    merge_inputs(base, &ours, &theirs, MergeTarget::Theirs)
}

fn assert_registry_peer(result: Lockfile, host: &str) {
    let doc = result.project().unwrap();
    let reference = format!("1.0.0(host@{host})");
    assert_eq!(
        doc["importers"]["."]["dependencies"]["widget"]["version"],
        reference
    );
    assert_eq!(
        doc["snapshots"][format!("widget@{reference}")]["dependencies"]["host"],
        host
    );
    result
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
}

#[test]
fn importer_peer_evidence_survives_a_registry_deprecation_notice() {
    let mut base = importer_with_registry_peer("2.0.0", "2.0.0", "1.0.0");
    base["packages"]["widget@1.0.0"]["deprecated"] = json!("use widget 2");
    assert_registry_peer(merge_with_retained_widget(&base).unwrap(), "2.0.0");
}

fn add_widget_alias(doc: &mut Value, name: &str, host: &str) {
    let donor = importer_with_registry_peer(host, host, "1.0.0");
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
    let mut base = importer_with_registry_peer("2.0.0", "2.0.0", "2.0.0");
    add_widget_alias(&mut base, "legacy-widget", "2.0.0");
    assert_registry_peer(merge_with_retained_widget(&base).unwrap(), "2.0.0");
}

#[test]
fn competing_aliases_without_a_matching_direct_pin_require_resolution() {
    let mut base = importer_with_registry_peer("2.0.0", "2.0.0", "2.0.0");
    add_widget_alias(&mut base, "legacy-widget", "2.0.0");
    add_widget_alias(&mut base, "second-widget", "1.0.0");
    assert!(matches!(
        merge_with_retained_widget(&base),
        Err(LockfileError::ResolutionRequired { path, .. }) if path == ["importers", ".", "widget"]
    ));
}

#[test]
fn direct_importer_bindings_precede_aliases_from_any_input() {
    let retained = importer_with_registry_peer("1.0.0", "1.0.0", "1.0.0");
    let direct = importer_with_registry_peer("2.0.0", "2.0.0", "1.0.0");
    let mut aliases = importer_with_registry_peer("2.0.0", "2.0.0", "2.0.0");
    // Another alias in the same scope may have a different registry peer.
    add_widget_alias(&mut aliases, "old-widget", "3.0.0");
    for ambiguous in [false, true] {
        if ambiguous {
            add_widget_alias(&mut aliases, "legacy-widget", "4.0.0");
        }
        for (base, ours, theirs) in [
            (&direct, &aliases, &retained),
            (&direct, &retained, &aliases),
            (&aliases, &direct, &retained),
            (&aliases, &retained, &direct),
            (&retained, &direct, &aliases),
            (&retained, &aliases, &direct),
        ] {
            for target in [MergeTarget::Ours, MergeTarget::Theirs] {
                let result = merge_inputs(base, ours, theirs, target).unwrap();
                assert_registry_peer(result, "2.0.0");
            }
        }
    }
}

#[test]
fn two_direct_importer_bindings_keep_the_preferred_input_order() {
    let retained = importer_with_registry_peer("1.0.0", "1.0.0", "1.0.0");
    let base = importer_with_registry_peer("2.0.0", "4.0.0", "1.0.0");
    let branch = importer_with_registry_peer("2.0.0", "2.0.0", "1.0.0");
    for (ours, theirs) in [(&retained, &branch), (&branch, &retained)] {
        for target in [MergeTarget::Ours, MergeTarget::Theirs] {
            assert_registry_peer(merge_inputs(&base, ours, theirs, target).unwrap(), "2.0.0");
        }
    }
}

#[test]
fn conflicting_alias_evidence_in_separate_inputs_requires_resolution() {
    let retained = importer_with_registry_peer("1.0.0", "1.0.0", "1.0.0");
    let mut first = importer_with_registry_peer("2.0.0", "2.0.0", "2.0.0");
    add_widget_alias(&mut first, "old-widget", "3.0.0");
    let mut second = importer_with_registry_peer("2.0.0", "2.0.0", "2.0.0");
    add_widget_alias(&mut second, "legacy-widget", "4.0.0");
    let reference = "widget@1.0.0(host@file:vendor/host-2.0.0)";
    let mut directory = importer_with_registry_peer("2.0.0", "2.0.0", "2.0.0");
    directory["importers"]["."]["devDependencies"]["directory-widget"] =
        json!({"specifier":"npm:widget@1.0.0","version":reference});
    directory["packages"]["widget@1.0.0"] = first["packages"]["widget@1.0.0"].clone();
    directory["snapshots"][reference] = json!({"dependencies":{"host":"file:vendor/host-2.0.0"}});
    for (base, other) in [
        (&first, &second),
        (&second, &first),
        (&first, &directory),
        (&directory, &first),
    ] {
        assert!(matches!(
            merge_inputs(base, other, &retained, MergeTarget::Theirs),
            Err(LockfileError::ResolutionRequired { path, .. }) if path == ["importers", ".", "widget"]
        ));
    }
}
