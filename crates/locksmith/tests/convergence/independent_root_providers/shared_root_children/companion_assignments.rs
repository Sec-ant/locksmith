use super::{
    FIRST, Layout, NEXT, READER, config, lock, merge_choices::add_other_project,
    merge_choices::merge_branches, parse, source_changes::with_marker,
};
use locksmith::{Lockfile, LockfileError, MergeContext, MergeTarget, WorkspaceConfig, merge};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[test]
fn two_readers_can_use_the_same_marker_from_one_installed_importer() {
    let source = |release| {
        let (lock, manifests) = with_marker(release);
        let mut doc = lock.project().unwrap().clone();
        doc["packages"]["inspector@1.0.0"] = doc["packages"]["reader@1.0.0"].clone();
        doc["snapshots"][format!("inspector@{READER}")] =
            doc["snapshots"][format!("reader@{READER}")].clone();
        let pin = format!("{release}(host@1.0.0)(marker@1.0.0)");
        let mut plugin = doc["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove(&format!("plugin@{release}"))
            .unwrap();
        plugin["dependencies"]["inspector"] = READER.into();
        plugin["transitivePeerDependencies"] = json!(["host", "marker"]);
        doc["snapshots"][format!("plugin@{pin}")] = plugin;
        doc["importers"]["apps/build"]["dependencies"]["plugin"]["version"] = pin.into();
        (parse(doc), manifests)
    };
    let (base, _) = source(FIRST);
    let (upgrade, manifests) = source(NEXT);
    let other = add_other_project(&base, "1.0.0(tag@1.0.0)");
    let result = merge_branches(&base, other, &upgrade, manifests, &config(Layout::Shared));
    let doc = result.project().unwrap();
    let marker = &doc["importers"]["apps/build"]["dependencies"]["marker"]["version"];
    assert_eq!(marker, "1.0.0(tag@2.0.0)");
    for name in ["reader", "inspector"] {
        let deps = &doc["snapshots"][format!("{name}@{READER}")]["dependencies"];
        assert_eq!(deps["marker"], *marker);
        assert_eq!(deps["host"], "1.0.0(seed@2.0.0)");
    }
    assert_eq!(
        doc["importers"]["apps/other"]["dependencies"]["marker"]["version"],
        "1.0.0(tag@1.0.0)"
    );
}

const SHARED_READER: &str = "1.0.0(aux-host@1.0.0)(host@1.0.0)";

fn installation(versions: [&str; 2], projects: [&str; 2]) -> (Lockfile, BTreeMap<String, Value>) {
    let pin = |spec: &str, version: &str| json!({"specifier":spec,"version":version});
    let mut importers = json!({".":{}, "tools":{"dependencies":{"tag":pin(NEXT,NEXT)}}});
    let mut snapshots = json!({"tag@2.0.0":{}});
    let mut reader = json!({});
    let mut peers = BTreeMap::new();
    for ((prefix, version), id) in ["", "aux-"].into_iter().zip(versions).zip(projects) {
        let compiler = format!("{prefix}compiler");
        let host = format!("{prefix}host");
        let marker = format!("{prefix}marker");
        let tag = format!("{prefix}tag");
        let seed = format!("{prefix}seed");
        let host_pin = format!("{FIRST}({marker}@{FIRST})({seed}@{version})");
        let marker_pin = format!("{FIRST}({tag}@{version})");
        // pnpm keeps the compiler's ordinary providers together even when
        // both workspaces share one flattened reader snapshot.
        snapshots[format!("{compiler}@{version}")] = json!({"dependencies":{
            &host:&host_pin, &marker:&marker_pin, &seed:version, &tag:version
        }});
        snapshots[format!("{host}@{host_pin}")] =
            json!({"dependencies":{&marker:&marker_pin, &seed:version}});
        snapshots[format!("{marker}@{marker_pin}")] = json!({"dependencies":{&tag:version}});
        snapshots[format!("{tag}@{version}")] = json!({});
        snapshots[format!("{seed}@{version}")] = json!({});
        peers.insert(format!("{host}@{FIRST}"), json!({&marker:"1", &seed:"*"}));
        peers.insert(format!("{marker}@{FIRST}"), json!({&tag:"*"}));
        reader[&host] = host_pin.into();
        for project in projects {
            let deps = &mut importers[project]["dependencies"];
            deps["reader"] = pin(FIRST, SHARED_READER);
            deps[&compiler] = pin(version, version);
        }
        let deps = &mut importers[id]["dependencies"];
        deps[&marker] = pin(FIRST, &marker_pin);
        deps[&tag] = pin(version, version);
    }
    snapshots[format!("reader@{SHARED_READER}")] = json!({"dependencies":reader});
    peers.insert("reader@1.0.0".into(), json!({"host":"^1","aux-host":"^1"}));
    let manifests = importers
        .as_object()
        .unwrap()
        .iter()
        .map(|(id, importer)| {
            let declarations: BTreeMap<_, _> = importer["dependencies"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(name, entry)| (name, &entry["specifier"]))
                .collect();
            (id.clone(), json!({"dependencies":declarations}))
        })
        .collect();
    let mut doc = lock(importers, snapshots).project().unwrap().clone();
    doc["settings"] =
        json!({"autoInstallPeers":true,"excludeLinksFromLockfile":false,"dedupePeers":true});
    for (key, declarations) in peers {
        doc["packages"][key]["peerDependencies"] = declarations;
    }
    (parse(doc), manifests)
}

fn opposing_provider_upgrades(other_project: &str) -> LockfileError {
    let projects = ["apps/build", other_project];
    let (base, _) = installation([FIRST, FIRST], projects);
    let (ours, _) = installation([FIRST, NEXT], projects);
    let (theirs, _) = installation([NEXT, FIRST], projects);
    let (_, mut manifests) = installation([NEXT, NEXT], projects);
    // Each importer retains its tag while adopting both compiler upgrades.
    // The two compilers need opposite parent records for the shared reader.
    manifests.get_mut("apps/build").unwrap()["dependencies"]["tag"] = FIRST.into();
    manifests.get_mut(other_project).unwrap()["dependencies"]["aux-tag"] = FIRST.into();
    let cfg = WorkspaceConfig::from_pnpm_version(
        &json!({"dedupePeers":true}),
        &"10.33.2".parse().unwrap(),
    )
    .unwrap();
    for input in [&base, &ours, &theirs] {
        input.validate(Default::default()).unwrap();
    }
    let context = MergeContext {
        target: MergeTarget::Ours,
        manifests: &manifests,
        configuration: &cfg,
        configurations: [&cfg; 3],
        patches: &BTreeMap::new(),
        registry: None,
    };
    merge(&base, &ours, &theirs, Some(&context)).unwrap_err()
}

#[test]
fn one_importer_cannot_supply_companions_from_opposite_parent_assignments() {
    let error = opposing_provider_upgrades("apps/build");
    assert!(
        matches!(error, LockfileError::ResolutionRequired { ref path, .. } if path == &["importers","apps/build"]),
        "{error}"
    );
}

#[test]
fn independent_importers_cannot_splice_opposite_records_for_the_same_reader() {
    let error = opposing_provider_upgrades("apps/docs");
    let reader = format!("reader@{SHARED_READER}");
    assert!(
        matches!(error, LockfileError::ResolutionRequired { ref path, .. } if path == &["snapshots",reader.as_str()]),
        "{error}"
    );
}
