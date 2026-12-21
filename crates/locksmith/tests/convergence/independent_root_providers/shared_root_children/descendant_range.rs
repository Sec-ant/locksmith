use super::{FIRST, Layout, NEXT, config, input, loaded_hosts, parse};
use locksmith::{MergeContext, MergeTarget, merge};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[test]
fn reselecting_a_shared_host_preserves_the_requirements_of_its_children() {
    for optional in [false, true] {
        let source = |release: &str, marker: bool| {
            let (lock, manifests) = input(release, Layout::Shared);
            let mut doc = lock.project().unwrap().clone();
            let host = format!("host@1.0.0(seed@{release})");
            let child = format!("1.0.0(seed@{release})");
            doc["snapshots"][host]["dependencies"]["adapter"] = child.clone().into();
            doc["packages"]["adapter@1.0.0"] = json!({
                "resolution":{"integrity":"sha512-adapter"},
                "peerDependencies":{"seed":FIRST}
            });
            let group = if optional {
                doc["packages"]["adapter@1.0.0"]["peerDependenciesMeta"] =
                    json!({"seed":{"optional":true}});
                "optionalDependencies"
            } else {
                "dependencies"
            };
            doc["snapshots"][format!("adapter@{child}")] = json!({group:{"seed":release}});
            doc["importers"]["apps/other"] = if marker {
                json!({"dependencies":{"marker":{"specifier":FIRST,"version":FIRST}}})
            } else {
                json!({})
            };
            (parse(doc), manifests)
        };
        let (base, _) = source(FIRST, false);
        let (marker, _) = source(FIRST, true);
        let (upgrade, mut manifests) = source(NEXT, false);
        manifests.insert(
            "apps/other".into(),
            json!({"dependencies":{"marker":FIRST}}),
        );
        let cfg = config(Layout::Shared);
        let patches = BTreeMap::new();
        for (parents, target) in [
            ([&marker, &upgrade], MergeTarget::Ours),
            ([&upgrade, &marker], MergeTarget::Theirs),
        ] {
            let context = MergeContext {
                target,
                manifests: &manifests,
                configuration: &cfg,
                configurations: [&cfg; 3],
                patches: &patches,
                registry: None,
            };
            let result = merge(&base, parents[0], parents[1], Some(&context)).unwrap();
            let [compiler, reader] = loaded_hosts(&result);
            assert_eq!(compiler, "1.0.0(seed@2.0.0)");
            assert_eq!(reader, "1.0.0(seed@1.0.0)");
            let snapshots = &result.project().unwrap()["snapshots"];
            let adapter = snapshots[format!("host@{reader}")]["dependencies"]["adapter"]
                .as_str()
                .unwrap();
            assert_eq!(
                snapshots[format!("adapter@{adapter}")][if optional {
                    "optionalDependencies"
                } else {
                    "dependencies"
                }]["seed"],
                FIRST
            );
        }
    }
}

fn add_codec(doc: &mut Value, parent: &str, parser: &str) {
    doc["snapshots"][parent]["dependencies"]["codec"] = FIRST.into();
    doc["packages"]["codec@1.0.0"] = json!({"resolution":{"integrity":"sha512-codec"}});
    doc["packages"][format!("parser@{parser}")] =
        json!({"resolution":{"integrity":format!("sha512-parser-{parser}")}});
    doc["snapshots"]["codec@1.0.0"] = json!({"dependencies":{"parser":parser}});
    doc["snapshots"][format!("parser@{parser}")] = json!({});
}

#[test]
fn a_shared_source_vote_requires_the_complete_retained_ordinary_child() {
    let source = |release: &str, extra: bool| {
        let (lock, manifests) = input(release, Layout::Shared);
        let mut doc = lock.project().unwrap().clone();
        add_codec(&mut doc, &format!("host@1.0.0(seed@{release})"), release);
        doc["importers"]["apps/other"] = if extra {
            json!({"dependencies":{"marker":{"specifier":FIRST,"version":FIRST}}})
        } else {
            json!({})
        };
        (parse(doc), manifests)
    };
    let (base, _) = source(FIRST, false);
    let (marker, _) = source(FIRST, true);
    let (upgrade, mut manifests) = source(NEXT, false);
    manifests.insert(
        "apps/other".into(),
        json!({"dependencies":{"marker":FIRST}}),
    );
    let cfg = config(Layout::Shared);
    let patches = BTreeMap::new();
    for (parents, target) in [
        ([&marker, &upgrade], MergeTarget::Ours),
        ([&upgrade, &marker], MergeTarget::Theirs),
    ] {
        let context = MergeContext {
            target,
            manifests: &manifests,
            configuration: &cfg,
            configurations: [&cfg; 3],
            patches: &patches,
            registry: None,
        };
        let result = merge(&base, parents[0], parents[1], Some(&context)).unwrap();
        let snapshots = &result.project().unwrap()["snapshots"];
        assert_eq!(snapshots["codec@1.0.0"]["dependencies"]["parser"], FIRST);
        assert_eq!(
            loaded_hosts(&result),
            ["1.0.0(seed@2.0.0)", "1.0.0(seed@1.0.0)"]
        );
    }
}

fn assert_companion_conflict(modify: impl Fn(&mut Value, &str), path: &[&str]) {
    let source = |version: &str, marker: bool| {
        let (lock, manifests) = super::source_changes::with_marker(version);
        let mut doc = lock.project().unwrap().clone();
        modify(&mut doc, version);
        doc["importers"]["apps/other"] = if marker {
            json!({"dependencies":{"marker":{"specifier":FIRST,"version":"1.0.0(tag@1.0.0)"}}})
        } else {
            json!({})
        };
        (parse(doc), manifests)
    };
    let (base, _) = source(FIRST, false);
    let (parent, _) = source(FIRST, true);
    let (upgrade, mut manifests) = source(NEXT, false);
    manifests.insert(
        "apps/other".into(),
        json!({"dependencies":{"marker":FIRST}}),
    );
    let cfg = config(Layout::Shared);
    let patches = BTreeMap::new();
    for (parents, target) in [
        ([&parent, &upgrade], MergeTarget::Ours),
        ([&upgrade, &parent], MergeTarget::Theirs),
    ] {
        let ctx = MergeContext {
            target,
            manifests: &manifests,
            configuration: &cfg,
            configurations: [&cfg; 3],
            patches: &patches,
            registry: None,
        };
        let err = merge(&base, parents[0], parents[1], Some(&ctx)).unwrap_err();
        let locksmith::LockfileError::ResolutionRequired { path: actual, .. } = err else {
            panic!("{err}");
        };
        assert_eq!(actual, path);
    }
}

#[test]
fn a_joint_importer_choice_reports_the_provider_requirement_it_cannot_preserve() {
    assert_companion_conflict(
        |doc, _| {
            doc["packages"]["marker@1.0.0"]["peerDependencies"]["tag"] = FIRST.into();
        },
        &["importers", "apps/build", "dependencies", "marker"],
    );
}

#[test]
fn a_joint_importer_choice_preserves_the_ranges_of_the_readers_other_providers() {
    for optional in [false, true] {
        assert_companion_conflict(
            |doc, release| {
                let host = &mut doc["packages"]["host@1.0.0"];
                host["peerDependencies"]["seed"] = FIRST.into();
                if optional {
                    host["peerDependenciesMeta"] = json!({"seed":{"optional":true}});
                    let host = &mut doc["snapshots"][format!("host@1.0.0(seed@{release})")];
                    let seed = host["dependencies"]
                        .as_object_mut()
                        .unwrap()
                        .remove("seed")
                        .unwrap();
                    host["optionalDependencies"]["seed"] = seed;
                }
            },
            &["snapshots", &format!("reader@{}", super::READER)],
        );
    }
}

#[test]
fn a_joint_importer_choice_cannot_borrow_another_sources_ordinary_children() {
    assert_companion_conflict(
        |doc, release| {
            add_codec(doc, &format!("host@1.0.0(seed@{release})"), release);
        },
        &[
            "snapshots",
            &format!("reader@{}", super::READER),
            "dependencies",
            "host",
        ],
    );
}

#[test]
fn a_companion_cannot_replace_the_body_another_importer_uses_under_the_same_key() {
    assert_companion_conflict(
        |doc, release| {
            add_codec(doc, &format!("marker@1.0.0(tag@{release})"), release);
        },
        &[
            "snapshots",
            &format!("reader@{}", super::READER),
            "dependencies",
            "marker",
        ],
    );
}
