use super::{FIRST, Layout, NEXT, READER, config, parse, source_changes::with_marker};
use locksmith::{Lockfile, LockfileError, MergeContext, MergeTarget, merge};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn branch(release: &str, direct_host: bool) -> (Value, BTreeMap<String, Value>) {
    let (lock, mut manifests) = with_marker(release);
    let mut doc = lock.project().unwrap().clone();
    let plugin = format!("{release}(host@1.0.0)(marker@1.0.0)");
    let snapshots = doc["snapshots"].as_object_mut().unwrap();
    let mut record = snapshots.remove(&format!("plugin@{release}")).unwrap();
    record["transitivePeerDependencies"] = json!(["host", "marker"]);
    snapshots.insert(format!("plugin@{plugin}"), record);
    doc["importers"]["apps/build"]["dependencies"]["plugin"]["version"] = plugin.into();
    let marker = format!("1.0.0(tag@{release})");
    let host = format!("1.0.0(seed@{release})");
    if direct_host {
        doc["importers"]["apps/build"]["dependencies"]["host"] =
            json!({"specifier":FIRST,"version":host});
        manifests.get_mut("apps/build").unwrap()["dependencies"]["host"] = FIRST.into();
        doc["packages"]["host@1.0.0"]["peerDependencies"]["seed"] = FIRST.into();
    } else {
        doc["snapshots"][format!("marker@{marker}")]["dependencies"]["host"] = host.into();
        doc["packages"]["marker@1.0.0"]["peerDependencies"]["tag"] = FIRST.into();
    }
    doc["importers"]["apps/other"] = json!({});
    manifests.insert(
        "apps/other".into(),
        json!({"dependencies":{"marker":FIRST}}),
    );
    (doc, manifests)
}

fn merge_with_incumbent(
    base: Value,
    mut incumbent: Value,
    alternative: Value,
    manifests: &BTreeMap<String, Value>,
    check: impl Fn(Result<Lockfile, LockfileError>),
) {
    incumbent["importers"]["apps/other"]["dependencies"]["marker"] =
        incumbent["importers"]["apps/build"]["dependencies"]["marker"].clone();
    let [base, incumbent, alternative] = [base, incumbent, alternative].map(parse);
    let cfg = config(Layout::Shared);
    for (parents, target) in [
        ([&incumbent, &alternative], MergeTarget::Ours),
        ([&alternative, &incumbent], MergeTarget::Theirs),
    ] {
        check(merge(
            &base,
            parents[0],
            parents[1],
            Some(&MergeContext {
                target,
                manifests,
                configuration: &cfg,
                configurations: [&cfg; 3],
                patches: &BTreeMap::new(),
                registry: None,
            }),
        ));
    }
}

#[test]
fn an_unmet_alternative_preserves_the_host_the_importer_and_reader_already_use() {
    let (old, _) = branch(FIRST, true);
    let (new, manifests) = branch(NEXT, true);
    merge_with_incumbent(old.clone(), old, new, &manifests, |result| {
        let result = result.unwrap();
        let doc = result.project().unwrap();
        let host = &doc["importers"]["apps/build"]["dependencies"]["host"]["version"];
        assert_eq!(host, "1.0.0(seed@1.0.0)");
        assert_eq!(
            &doc["snapshots"][format!("reader@{READER}")]["dependencies"]["host"],
            host
        );
    });
}

#[test]
fn an_unmet_alternative_cannot_undo_a_companions_one_sided_provider_fix() {
    let (old, _) = branch(FIRST, false);
    let (new, manifests) = branch(NEXT, false);
    // The importer repaired marker's binding to tag@1. The other parent
    // retained the ancestor's tag@2, which does not satisfy marker's peer.
    let mut base = old.clone();
    for name in [
        "marker@1.0.0(tag@2.0.0)",
        "host@1.0.0(seed@2.0.0)",
        "tag@2.0.0",
        "seed@2.0.0",
    ] {
        base["snapshots"][name] = new["snapshots"][name].clone();
        let package = name.split('(').next().unwrap();
        base["packages"][package] = new["packages"][package].clone();
    }
    base["importers"]["apps/build"]["dependencies"]["marker"] =
        new["importers"]["apps/build"]["dependencies"]["marker"].clone();
    base["snapshots"][format!("reader@{READER}")]["dependencies"]["marker"] =
        new["importers"]["apps/build"]["dependencies"]["marker"]["version"].clone();
    merge_with_incumbent(base, old.clone(), new.clone(), &manifests, |result| {
        let result = result.unwrap();
        let doc = result.project().unwrap();
        let marker = doc["importers"]["apps/build"]["dependencies"]["marker"]["version"]
            .as_str()
            .unwrap();
        assert_eq!(marker, "1.0.0(tag@1.0.0)");
        let reader = &doc["snapshots"][format!("reader@{READER}")]["dependencies"];
        assert_eq!(reader["marker"], marker);
        assert_eq!(
            reader["host"],
            doc["snapshots"][format!("marker@{marker}")]["dependencies"]["host"]
        );
    });
    merge_with_incumbent(old.clone(), old, new, &manifests, |result| {
        assert!(
            matches!(result, Err(LockfileError::ResolutionRequired { path, .. })
            if path == ["importers","apps/build","dependencies","marker"])
        );
    });
}
