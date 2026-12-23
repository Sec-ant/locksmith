use super::{FIRST, Layout, NEXT, config, input, loaded_hosts, parse};
use locksmith::{
    Lockfile, MergeContext, MergeTarget, RegistryMetadata, RegistryRequest, WorkspaceConfig, merge,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(super) fn add_other_project(base: &Lockfile, marker_pin: &str) -> Value {
    let mut other = base.project().unwrap().clone();
    other["importers"]["apps/other"] =
        json!({"dependencies":{"marker":{"specifier":FIRST,"version":marker_pin}}});
    other
}

pub(super) fn merge_branches(
    base: &Lockfile,
    other: Value,
    upgrade: &Lockfile,
    mut manifests: BTreeMap<String, Value>,
    cfg: &WorkspaceConfig,
) -> Lockfile {
    manifests.insert(
        "apps/other".into(),
        json!({"dependencies":{"marker":FIRST}}),
    );
    let merged = merge(
        base,
        &parse(other),
        upgrade,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configuration: cfg,
            configurations: [cfg; 3],
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap();
    merged.validate(Default::default()).unwrap();
    merged
}

#[test]
fn an_unchanged_plugin_keeps_the_host_it_shares_with_an_upgraded_compiler() {
    let (base, _) = input(FIRST, Layout::Shared);
    let (upgrade, mut manifests) = input(NEXT, Layout::Shared);
    let mut doc = upgrade.project().unwrap().clone();
    let previous = base.project().unwrap();
    for section in ["packages", "snapshots"] {
        doc[section].as_object_mut().unwrap().remove("plugin@2.0.0");
        doc[section]["plugin@1.0.0"] = previous[section]["plugin@1.0.0"].clone();
    }
    doc["importers"]["apps/build"]["dependencies"]["plugin"] =
        previous["importers"]["apps/build"]["dependencies"]["plugin"].clone();
    manifests.get_mut("apps/build").unwrap()["dependencies"]["plugin"] = FIRST.into();
    let upgrade = parse(doc);
    assert_eq!(loaded_hosts(&base), ["1.0.0(seed@1.0.0)"; 2]);
    assert_eq!(loaded_hosts(&upgrade), ["1.0.0(seed@2.0.0)"; 2]);
    let merged = merge_branches(
        &base,
        add_other_project(&base, FIRST),
        &upgrade,
        manifests,
        &config(Layout::Shared),
    );
    assert_eq!(loaded_hosts(&merged), loaded_hosts(&upgrade));
}

#[test]
fn a_peer_alias_that_used_to_point_to_the_reader_follows_its_new_workspace_instance() {
    let base =
        Lockfile::parse(include_str!("../../../fixtures/self-peer-alias/base.yaml")).unwrap();
    let upgrade = Lockfile::parse(include_str!(
        "../../../fixtures/self-peer-alias/upgrade.yaml"
    ))
    .unwrap();
    let cfg = WorkspaceConfig::from_pnpm_version(
        &json!({"dedupePeers":true}),
        &"10.33.2".parse().unwrap(),
    )
    .unwrap();
    let manifests = BTreeMap::from([
        (".".into(), json!({})),
        (
            "apps/ui".into(),
            json!({"dependencies":{"loader":NEXT,"marker":NEXT,"related":"npm:reader@1.0.0"}}),
        ),
    ]);
    let merged = merge_branches(
        &base,
        add_other_project(&base, FIRST),
        &upgrade,
        manifests,
        &cfg,
    );
    for (lock, alias_marker) in [(&base, FIRST), (&merged, NEXT)] {
        let doc = lock.project().unwrap();
        let deps = &doc["importers"]["apps/ui"]["dependencies"];
        let load = format!("loader@{}", deps["loader"]["version"].as_str().unwrap());
        let reader_pin = doc["snapshots"][load]["dependencies"]["reader"]
            .as_str()
            .unwrap();
        let reader = format!("reader@{reader_pin}");
        let related = deps["related"]["version"].as_str().unwrap();
        assert_eq!(
            doc["snapshots"][&reader]["dependencies"]["related"],
            related
        );
        assert_eq!(doc["snapshots"][&reader]["dependencies"]["marker"], FIRST);
        assert_eq!(
            doc["snapshots"][related]["dependencies"]["marker"],
            alias_marker
        );
        assert_eq!(reader == related, alias_marker == FIRST);
    }
}

#[test]
fn upgrading_the_compiler_keeps_both_peer_instances_of_its_reader_coherent() {
    let (base, _) = super::source_changes::with_marker(FIRST);
    let (upgrade, manifests) = super::source_changes::with_marker(NEXT);
    let src = base.project().unwrap();
    let previous_marker = src["importers"]["apps/build"]["dependencies"]["marker"]["version"]
        .as_str()
        .unwrap();
    let merged = merge_branches(
        &base,
        add_other_project(&base, previous_marker),
        &upgrade,
        manifests,
        &config(Layout::Shared),
    );
    assert_eq!(loaded_hosts(&merged), loaded_hosts(&upgrade));
    let doc = merged.project().unwrap();
    let selected_marker = &doc["importers"]["apps/build"]["dependencies"]["marker"]["version"];
    assert_eq!(
        &doc["snapshots"][format!("reader@{}", super::READER)]["dependencies"]["marker"],
        selected_marker
    );
}

#[test]
fn an_incomplete_parent_does_not_supply_a_shared_host_missing_from_its_snapshots() {
    let (base, _) = input(FIRST, Layout::Shared);
    let (upgrade, manifests) = input(NEXT, Layout::Shared);
    let mut other = add_other_project(&base, FIRST);
    other["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("host@1.0.0(seed@1.0.0)");
    let merged = merge_branches(&base, other, &upgrade, manifests, &config(Layout::Shared));
    assert_eq!(loaded_hosts(&merged), loaded_hosts(&upgrade));
    assert_eq!(
        merged.project().unwrap()["importers"]["apps/other"]["dependencies"]["marker"]["version"],
        FIRST
    );
}

#[test]
fn a_file_reference_resolved_in_the_matching_ancestor_keeps_its_own_snapshot() {
    const FILE: &str = "actual@file:vendor/actual";
    const READER: &str = "reader@1.0.0(host@1.0.0)";
    // The public parser accepts both the dependency name prepended to a file
    // reference and the full reference as a key. Each lock resolves its own
    // spelling before it can witness a concrete provider from another lock.
    let graph = |seed: &str, named: bool| {
        let package = if named {
            format!("host@{FILE}")
        } else {
            FILE.into()
        };
        let raw = format!("{FILE}(seed@{seed})");
        let physical = format!("{package}(seed@{seed})");
        parse(json!({
            "lockfileVersion":"9.0",
            "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false,"dedupePeers":true},
            "importers":{".":{}, "other":{}, "app":{"dependencies":{
                "reader":{"specifier":FIRST,"version":"1.0.0(host@1.0.0)"},
                "anchor":{"specifier":seed,"version":seed}
            }}},
            "packages":{
                "reader@1.0.0":{"resolution":{"integrity":"sha512-reader"},"peerDependencies":{"host":"npm:actual@^1"}},
                package:{"name":"actual","version":FIRST,"resolution":{"directory":"vendor/actual","type":"directory"},"peerDependencies":{"seed":"*"}},
                (format!("anchor@{seed}")):{"resolution":{"integrity":format!("sha512-anchor-{seed}")}},
                (format!("seed@{seed}")):{"resolution":{"integrity":format!("sha512-seed-{seed}")}}
            },
            "snapshots":{
                READER:{"dependencies":{"host":raw}}, physical:{"dependencies":{"seed":seed}},
                (format!("anchor@{seed}")):{},(format!("seed@{seed}")):{}
            }
        }))
    };
    let base = graph(FIRST, true);
    let other = graph(FIRST, false);
    let mut doc = other.project().unwrap().clone();
    doc["importers"]["other"] =
        json!({"dependencies":{"seed":{"specifier":FIRST,"version":FIRST}}});
    let other = parse(doc);
    let upgrade = graph(NEXT, false);
    for lock in [&base, &other, &upgrade] {
        lock.validate(Default::default()).unwrap();
    }
    let config = |version: &str| {
        WorkspaceConfig::from_pnpm_version(&json!({"dedupePeers":true}), &version.parse().unwrap())
            .unwrap()
    };
    let final_config = config("10.33.2");
    let parent_config = config("10.33.1");
    let manifests = BTreeMap::from([
        (".".into(), json!({})),
        (
            "app".into(),
            json!({"dependencies":{"reader":FIRST,"anchor":NEXT}}),
        ),
        ("other".into(), json!({"dependencies":{"seed":FIRST}})),
    ]);
    let result = merge(
        &base,
        &other,
        &upgrade,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configuration: &final_config,
            configurations: [&final_config, &parent_config, &parent_config],
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap();
    result.validate(Default::default()).unwrap();
    let doc = result.project().unwrap();
    let selected = doc["snapshots"][READER]["dependencies"]["host"]
        .as_str()
        .unwrap();
    assert_eq!(selected, format!("{FILE}(seed@{FIRST})"));
    assert_eq!(
        doc["snapshots"][format!("host@{selected}")]["dependencies"]["seed"],
        FIRST
    );
    assert!(doc["snapshots"].get(selected).is_none());
    assert_eq!(
        doc["importers"]["app"]["dependencies"]["anchor"]["version"],
        NEXT
    );
}

#[test]
fn a_consumer_rebuilt_from_its_publication_keeps_the_final_aliased_provider() {
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let rules = json!({"consumer>leaf@^0.5":"npm:replacement@0.5.0"});
    let parent = |provider: &str| {
        parse(json!({
            "lockfileVersion":"9.0","settings":{"autoInstallPeers":false,"excludeLinksFromLockfile":false},
            "overrides":rules,
            "importers":{".":{"dependencies":{
                "consumer":{"specifier":FIRST,"version":FIRST},
                "replacement":{"specifier":"0.5.0","version":"0.5.0"}
            }}},
            "packages":{
                "consumer@1.0.0":{"resolution":{"integrity":integrity},"peerDependencies":{"leaf":"^0.5"}},
                "replacement@0.5.0":{"resolution":{"integrity":integrity},"peerDependencies":{"token":"*"},"peerDependenciesMeta":{"token":{"optional":true}}},
                "token@1.0.0":{"resolution":{"integrity":integrity}}
            },
            "snapshots":{
                "consumer@1.0.0":{"dependencies":{"leaf":provider}},
                "replacement@0.5.0":{},
                "replacement@0.5.0(token@1.0.0)":{"optionalDependencies":{"token":FIRST}},
                "token@1.0.0":{}
            }
        }))
    };
    let left = parent("replacement@0.5.0");
    let right = parent("replacement@0.5.0(token@1.0.0)");
    let publication = json!({"name":"consumer","version":FIRST,"peerDependencies":{"leaf":"^0.5"},
        "dist":{"integrity":integrity,"tarball":"https://example.org/consumer/-/consumer-1.0.0.tgz"}});
    let mut registry = RegistryMetadata::default();
    for request in [
        RegistryRequest::Manifest {
            name: "consumer".into(),
            version: FIRST.into(),
        },
        RegistryRequest::Version {
            name: "consumer".into(),
            selector: FIRST.into(),
        },
    ] {
        registry
            .insert(&request, publication.clone(), "https://example.org/", false)
            .unwrap();
    }
    let config = |version: &str| {
        WorkspaceConfig::from_pnpm_version(
            &json!({"overrides":rules,"autoInstallPeers":false}),
            &version.parse().unwrap(),
        )
        .unwrap()
    };
    let before = config("11.28.12");
    let after = config("12.15.0");
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"consumer":FIRST,"replacement":"0.5.0"}}),
    )]);
    let result = merge(
        &left,
        &left,
        &right,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&before; 3],
            configuration: &after,
            registry: Some(&registry),
            patches: &BTreeMap::new(),
        }),
    )
    .unwrap();
    result.validate(Default::default()).unwrap();
    let doc = result.project().unwrap();
    assert_eq!(
        doc["packages"]["consumer@1.0.0"]["peerDependencies"]["leaf"],
        "^0.5"
    );
    assert_eq!(
        doc["snapshots"]["consumer@1.0.0"]["dependencies"]["leaf"],
        "replacement@0.5.0"
    );
    assert_eq!(
        doc["importers"]["."]["dependencies"]["replacement"]["version"],
        "0.5.0"
    );
}
