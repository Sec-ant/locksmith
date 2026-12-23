use super::{FIRST, Layout, NEXT, READER, config, parse, source_changes::with_marker};
use locksmith::{Lockfile, LockfileError, MergeContext, MergeTarget, merge};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn project(
    release: &str,
    supplies_host: bool,
    edit_other: bool,
) -> (Lockfile, BTreeMap<String, Value>) {
    let (lock, mut manifests) = with_marker(release);
    let mut doc = lock.project().unwrap().clone();
    let plugin = format!("{release}(host@1.0.0)(marker@1.0.0)");
    let snapshots = doc["snapshots"].as_object_mut().unwrap();
    snapshots.remove(&format!("plugin@{release}")).unwrap();
    snapshots.insert(
        format!("plugin@{plugin}"),
        json!({
            "dependencies":{"bridge":FIRST},"transitivePeerDependencies":["host","marker"]
        }),
    );
    doc["importers"]["apps/build"]["dependencies"]["plugin"]["version"] = plugin.into();
    doc["importers"]["apps/build"]["dependencies"]["host"] =
        json!({"specifier":FIRST,"version":format!("1.0.0(seed@{release})")});
    manifests.get_mut("apps/build").unwrap()["dependencies"]["host"] = FIRST.into();
    doc["packages"]["bridge@1.0.0"] = json!({"resolution":{"integrity":"sha512-bridge"}});
    doc["snapshots"]["bridge@1.0.0"] = json!({"dependencies":{"reader":READER}});
    if supplies_host {
        doc["snapshots"]["bridge@1.0.0"]["dependencies"]["host"] = "1.0.0(seed@1.0.0)".into();
        if release == NEXT {
            let (old, _) = with_marker(FIRST);
            let old = old.project().unwrap();
            for key in ["host@1.0.0(seed@1.0.0)", "seed@1.0.0"] {
                doc["snapshots"][key] = old["snapshots"][key].clone();
            }
            doc["packages"]["seed@1.0.0"] = old["packages"]["seed@1.0.0"].clone();
        }
    }
    doc["packages"][format!("observer@{release}")] =
        json!({"resolution":{"integrity":format!("sha512-observer-{release}")}});
    doc["snapshots"][format!("observer@{release}")] = json!({"dependencies":{"bridge":FIRST}});
    doc["importers"]["apps/other"] =
        json!({"dependencies":{"observer":{"specifier":release,"version":release}}});
    if edit_other {
        doc["packages"]["flag@1.0.0"] = json!({"resolution":{"integrity":"sha512-flag"}});
        doc["snapshots"]["flag@1.0.0"] = json!({});
        doc["importers"]["apps/other"]["dependencies"]["flag"] =
            json!({"specifier":FIRST,"version":FIRST});
    }
    manifests.insert(
        "apps/other".into(),
        json!({"dependencies":{"observer":release,"flag":FIRST}}),
    );
    (parse(doc), manifests)
}

#[test]
fn only_an_already_supplied_reader_can_keep_its_shared_external_workspace_binding() {
    for supplies_host in [true, false] {
        let (base, _) = project(FIRST, supplies_host, false);
        let (other, _) = project(FIRST, supplies_host, true);
        let (upgrade, manifests) = project(NEXT, supplies_host, false);
        let cfg = config(Layout::Shared);
        for (parents, target) in [
            ([&other, &upgrade], MergeTarget::Ours),
            ([&upgrade, &other], MergeTarget::Theirs),
        ] {
            let result = merge(
                &base,
                parents[0],
                parents[1],
                Some(&MergeContext {
                    target,
                    manifests: &manifests,
                    configuration: &cfg,
                    configurations: [&cfg; 3],
                    patches: &BTreeMap::new(),
                    registry: None,
                }),
            );
            if supplies_host {
                let result = result.unwrap();
                let doc = result.project().unwrap();
                let host = &doc["snapshots"]["bridge@1.0.0"]["dependencies"]["host"];
                assert_eq!(host, "1.0.0(seed@1.0.0)");
                assert_eq!(
                    host,
                    &doc["importers"]["apps/build"]["dependencies"]["host"]["version"]
                );
                assert_eq!(
                    host,
                    &doc["snapshots"][format!("reader@{READER}")]["dependencies"]["host"]
                );
                assert_eq!(
                    doc["snapshots"]["observer@2.0.0"]["dependencies"]["bridge"],
                    FIRST
                );
                result.validate(Default::default()).unwrap();
            } else {
                assert!(
                    matches!(result,Err(LockfileError::ResolutionRequired{path,..}) if path == ["importers","apps/other","dependencies","observer"])
                );
            }
        }
    }
}

fn forward_source(release: &str, edit_other: bool) -> (Lockfile, BTreeMap<String, Value>) {
    let (lock, manifests) = project(release, false, edit_other);
    let mut doc = lock.project().unwrap().clone();
    let (new, _) = with_marker(NEXT);
    let new = new.project().unwrap();
    let bridge = &mut doc["snapshots"]["bridge@1.0.0"]["dependencies"];
    bridge["host"] = "1.0.0(seed@2.0.0)".into();
    bridge["marker"] = "1.0.0(tag@2.0.0)".into();
    for key in [
        "host@1.0.0(seed@2.0.0)",
        "marker@1.0.0(tag@2.0.0)",
        "seed@2.0.0",
        "tag@2.0.0",
    ] {
        doc["snapshots"][key] = new["snapshots"][key].clone();
        let release = key.split('(').next().unwrap();
        doc["packages"][release] = new["packages"][release].clone();
    }
    (parse(doc), manifests)
}

#[test]
fn a_one_sided_peer_update_can_reach_an_external_importer_through_its_unchanged_root() {
    let (other, _) = forward_source(FIRST, true);
    let (upgrade, manifests) = forward_source(NEXT, false);
    let cfg = config(Layout::Shared);
    for original in [FIRST, NEXT] {
        let (base, _) = forward_source(original, false);
        for (parents, target) in [
            ([&other, &upgrade], MergeTarget::Ours),
            ([&upgrade, &other], MergeTarget::Theirs),
        ] {
            let result = merge(
                &base,
                parents[0],
                parents[1],
                Some(&MergeContext {
                    target,
                    manifests: &manifests,
                    configuration: &cfg,
                    configurations: [&cfg; 3],
                    patches: &BTreeMap::new(),
                    registry: None,
                }),
            );
            if original == FIRST {
                let result = result.unwrap();
                let doc = result.project().unwrap();
                let build = &doc["importers"]["apps/build"]["dependencies"];
                let observer =
                    &doc["importers"]["apps/other"]["dependencies"]["observer"]["version"];
                assert_eq!(observer, NEXT);
                assert_eq!(
                    doc["snapshots"]["observer@2.0.0"]["dependencies"]["bridge"],
                    FIRST
                );
                let bridge = &doc["snapshots"]["bridge@1.0.0"]["dependencies"];
                let reader = &doc["snapshots"][format!("reader@{READER}")]["dependencies"];
                for (peer, pin) in [
                    ("host", "1.0.0(seed@2.0.0)"),
                    ("marker", "1.0.0(tag@2.0.0)"),
                ] {
                    assert_eq!(build[peer]["version"], pin);
                    assert_eq!(bridge[peer], pin);
                    assert_eq!(reader[peer], pin);
                }
                result.validate(Default::default()).unwrap();
            } else {
                // Here the proposed pins would undo the other parent's own edit.
                assert!(
                    matches!(result, Err(LockfileError::ResolutionRequired { path, .. })
                    if path == ["importers", "apps/other", "dependencies", "observer"])
                );
            }
        }
    }
}

#[test]
fn an_external_importers_independent_dependency_update_requires_its_own_source() {
    let branch = |release, edit_other, decoder| {
        let (lock, manifests) = forward_source(release, edit_other);
        let mut doc = lock.project().unwrap().clone();
        let key = format!("decoder@{decoder}");
        doc["packages"][&key] = json!({"resolution":{"integrity":format!("sha512-{key}")}});
        doc["snapshots"][&key] = json!({});
        doc["snapshots"]["bridge@1.0.0"]["dependencies"]["decoder"] = json!(decoder);
        (parse(doc), manifests)
    };
    let (base, _) = branch(FIRST, false, FIRST);
    let (other, _) = branch(FIRST, true, "1.0.1");
    let (upgrade, manifests) = branch(NEXT, false, FIRST);
    let cfg = config(Layout::Shared);
    let result = merge(
        &base,
        &other,
        &upgrade,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configuration: &cfg,
            configurations: [&cfg; 3],
            patches: &BTreeMap::new(),
            registry: None,
        }),
    );
    assert!(
        matches!(result, Err(LockfileError::ResolutionRequired { path, .. })
            if path == ["importers", "apps/other", "dependencies", "observer"])
    );
}
