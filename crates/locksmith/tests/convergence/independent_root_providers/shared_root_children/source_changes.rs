use super::{FIRST, Layout, NEXT, READER, change, config, input, loaded_hosts, parse};
use locksmith::{ConvergeOptions, Lockfile, converge};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn check_reader(base: Lockfile, before: &BTreeMap<String, Value>) {
    let (installed, after) = input(NEXT, Layout::Shared);
    let changes: Vec<_> = after
        .iter()
        .map(|(id, manifest)| change(id, &before[id], manifest))
        .collect();
    let config = config(Layout::Shared);
    let options = ConvergeOptions {
        configuration: Some(&config),
        no_orphans: true,
        ..Default::default()
    };
    base.validate(Default::default()).unwrap();
    let result = converge(&base, &installed, &changes, options).unwrap();
    // The compiler's override needs the new seed. The reader had no shared
    // host with this compiler in the baseline and can keep its own old seed.
    assert_eq!(
        loaded_hosts(&result),
        ["1.0.0(seed@2.0.0)", "1.0.0(seed@1.0.0)"]
    );
    assert!(
        converge(&base, &result, &changes, options)
            .unwrap()
            .documents_equal(&result)
    );
}

#[test]
fn a_compiler_that_newly_depends_on_the_host_keeps_the_readers_independent_binding() {
    let (base, before) = input(FIRST, Layout::Shared);
    let mut doc = base.project().unwrap().clone();
    doc["snapshots"]["compiler@1.0.0(activation@1.0.0)"]["dependencies"]
        .as_object_mut()
        .unwrap()
        .remove("host");
    check_reader(parse(doc), &before);
}

#[test]
fn adding_a_compiler_to_the_importer_preserves_the_existing_readers_host() {
    let (base, mut before) = input(FIRST, Layout::Shared);
    let mut doc = base.project().unwrap().clone();
    doc["importers"]["apps/build"]["dependencies"]
        .as_object_mut()
        .unwrap()
        .remove("compiler");
    before.get_mut("apps/build").unwrap()["dependencies"]
        .as_object_mut()
        .unwrap()
        .remove("compiler");
    doc["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("compiler@1.0.0(activation@1.0.0)");
    doc["packages"]
        .as_object_mut()
        .unwrap()
        .remove("compiler@1.0.0");
    check_reader(parse(doc), &before);
}

#[test]
fn replacing_an_aliased_compiler_does_not_tie_the_reader_to_the_replacement() {
    let (base, mut before) = input(FIRST, Layout::Shared);
    let mut doc = base.project().unwrap().clone();
    let specifier = "npm:legacy-compiler@1.0.0";
    let reference = "legacy-compiler@1.0.0(activation@1.0.0)";
    doc["importers"]["apps/build"]["dependencies"]["compiler"] =
        json!({"specifier":specifier,"version":reference});
    before.get_mut("apps/build").unwrap()["dependencies"]["compiler"] = specifier.into();
    let packages = doc["packages"].as_object_mut().unwrap();
    let package = packages.remove("compiler@1.0.0").unwrap();
    packages.insert("legacy-compiler@1.0.0".into(), package);
    let snapshots = doc["snapshots"].as_object_mut().unwrap();
    let record = snapshots
        .remove("compiler@1.0.0(activation@1.0.0)")
        .unwrap();
    snapshots.insert(reference.into(), record);
    check_reader(parse(doc), &before);
}

pub(super) fn with_marker(release: &str) -> (Lockfile, BTreeMap<String, Value>) {
    let (lock, manifests) = input(release, Layout::Shared);
    let mut doc = lock.project().unwrap().clone();
    let marker = format!("1.0.0(tag@{release})");
    doc["packages"]["marker@1.0.0"]["peerDependencies"] = json!({"tag":"*"});
    doc["packages"][format!("tag@{release}")] =
        json!({"resolution":{"integrity":format!("sha512-tag-{release}")}});
    doc["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("marker@1.0.0");
    doc["snapshots"][format!("marker@{marker}")] = json!({"dependencies":{"tag":release}});
    doc["snapshots"][format!("tag@{release}")] = json!({});
    doc["snapshots"][format!("reader@{READER}")]["dependencies"]["marker"] = marker.as_str().into();
    doc["importers"]["apps/build"]["dependencies"]["marker"]["version"] = marker.into();
    (parse(doc), manifests)
}

#[test]
fn the_reader_keeps_its_installed_peer_pair_when_its_marker_also_changes_context() {
    let (base, before) = with_marker(FIRST);
    let (installed, after) = with_marker(NEXT);
    let changes: Vec<_> = after
        .iter()
        .map(|(id, m)| change(id, &before[id], m))
        .collect();
    let config = config(Layout::Shared);
    let options = ConvergeOptions {
        configuration: Some(&config),
        no_orphans: true,
        ..Default::default()
    };
    let result = converge(&base, &installed, &changes, options).unwrap();
    assert_eq!(loaded_hosts(&result), ["1.0.0(seed@2.0.0)"; 2]);
    let doc = result.project().unwrap();
    let marker = &doc["importers"]["apps/build"]["dependencies"]["marker"]["version"];
    assert_eq!(marker, "1.0.0(tag@2.0.0)");
    assert_eq!(
        &doc["snapshots"][format!("reader@{READER}")]["dependencies"]["marker"],
        marker
    );
    assert!(
        converge(&base, &result, &changes, options)
            .unwrap()
            .documents_equal(&result)
    );
}

#[test]
fn a_second_path_to_the_compiler_preserves_a_provider_split_already_present_in_the_baseline() {
    let with_plugin = |release: &str| {
        let (lock, mut manifests) = input(release, Layout::PreviouslySplit);
        let mut doc = lock.project().unwrap().clone();
        let root = doc["importers"]["apps/build"]["dependencies"]
            .as_object_mut()
            .unwrap();
        let compiler = root.remove("compiler").unwrap()["version"].clone();
        manifests.get_mut("apps/build").unwrap()["dependencies"]
            .as_object_mut()
            .unwrap()
            .remove("compiler");
        // The plugin reaches the compiler directly and via a tooling wrapper.
        let plugin = &mut doc["snapshots"][format!("plugin@{release}")]["dependencies"];
        plugin["compiler"] = compiler.clone();
        plugin["tooling"] = release.into();
        doc["packages"][format!("tooling@{release}")] =
            json!({"resolution":{"integrity":format!("sha512-tooling-{release}")}});
        doc["snapshots"][format!("tooling@{release}")] =
            json!({"dependencies":{"compiler":compiler}});
        (parse(doc), manifests)
    };
    let (base, before) = with_plugin(FIRST);
    let (installed, after) = with_plugin(NEXT);
    let baseline = base.project().unwrap();
    let old_compiler = &baseline["snapshots"]["compiler@1.0.0(activation@1.0.0)"]["dependencies"];
    let old_reader = &baseline["snapshots"][format!("reader@{READER}")]["dependencies"];
    assert_eq!(old_compiler["host"], "1.0.0(seed@2.0.0)");
    assert_eq!(old_reader["host"], "1.0.0(seed@1.0.0)");
    let changes: Vec<_> = after
        .iter()
        .map(|(id, m)| change(id, &before[id], m))
        .collect();
    let config = config(Layout::Shared);
    let options = ConvergeOptions {
        configuration: Some(&config),
        no_orphans: true,
        ..Default::default()
    };
    let result = converge(&base, &installed, &changes, options).unwrap();
    let doc = result.project().unwrap();
    let plugin = &doc["snapshots"]["plugin@2.0.0"]["dependencies"];
    let tooling = &doc["snapshots"]["tooling@2.0.0"]["dependencies"];
    assert_eq!(plugin["compiler"], tooling["compiler"]);
    let compiler = format!("compiler@{}", plugin["compiler"].as_str().unwrap());
    let reader = format!("reader@{}", plugin["reader"].as_str().unwrap());
    assert_eq!(
        doc["snapshots"][compiler]["dependencies"]["host"],
        "1.0.0(seed@2.0.0)"
    );
    assert_eq!(
        doc["snapshots"][reader]["dependencies"]["host"],
        "1.0.0(seed@1.0.0)"
    );
    assert!(
        converge(&base, &result, &changes, options)
            .unwrap()
            .documents_equal(&result)
    );
}
