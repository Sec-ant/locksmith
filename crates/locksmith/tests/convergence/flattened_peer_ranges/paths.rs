use super::{change, converge, json, parse, workspace};

#[test]
fn a_cycle_and_an_independent_workspace_link_preserve_the_live_peer() {
    let add_paths = |old: bool| {
        let (lock, mut manifest) = workspace(!old, "2.0.0");
        let mut doc = lock.project().unwrap().clone();
        let entry = if old { "1.0.0" } else { "2.0.0" };
        doc["snapshots"][format!("entry@{entry}")]["dependencies"]["loop"] = entry.into();
        doc["packages"][format!("loop@{entry}")] =
            json!({"resolution":{"integrity":"sha512-test"}});
        doc["snapshots"][format!("loop@{entry}")] = json!({"dependencies":{"entry":entry}});
        doc["importers"]["local"] = json!({});
        manifest["dependencies"]["local"] = "workspace:*".into();
        doc["importers"]["."]["dependencies"]["local"] =
            json!({"specifier":"workspace:*","version":"link:local"});
        (parse(doc), manifest)
    };
    let (base, before) = add_paths(true);
    let (installed, after) = add_paths(false);
    let local = json!({"name":"local","version":"1.0.0"});
    let out = converge(
        &base,
        &installed,
        &[
            change(".", &before, &after),
            change("local", &local, &local),
        ],
        Default::default(),
    )
    .unwrap();
    let doc = out.project().unwrap();
    let bridge = &doc["snapshots"]["bridge@1.0.0(tag@1.0.0)(widget@1.0.0)"];
    assert_eq!(bridge["dependencies"]["widget"], "1.0.0(engine@2.0.0)");
    assert_eq!(
        doc["snapshots"]["loop@2.0.0"]["dependencies"]["entry"],
        "2.0.0"
    );
}

#[test]
fn an_archived_warning_can_reuse_its_own_optional_and_linked_dependencies() {
    let adapt = |old: bool| {
        let (lock, manifest) = workspace(!old, "1.1.0");
        let mut d = lock.project().unwrap().clone();
        for (engine, local) in [("1.0.0", "a"), ("1.1.0", "b")] {
            d["importers"][local] = json!({});
            if let Some(widget) = d["snapshots"].get_mut(format!("widget@1.0.0(engine@{engine})")) {
                widget["dependencies"]["asset"] = format!("link:{local}").into();
                if engine == "1.1.0" {
                    widget["optionalDependencies"] = json!({"addon":"1.0.0"});
                }
            }
        }
        d["packages"]["addon@1.0.0"] = json!({"resolution":{"integrity":"sha512-test"}});
        d["snapshots"]["addon@1.0.0"] = json!({});
        (parse(d), manifest)
    };
    let (base, before) = adapt(true);
    let (installed, after) = adapt(false);
    let a = json!({"name":"asset-a","version":"1.0.0"});
    let b = json!({"name":"asset-b","version":"1.0.0"});
    let out = converge(
        &base,
        &installed,
        &[
            change(".", &before, &after),
            change("a", &a, &a),
            change("b", &b, &b),
        ],
        Default::default(),
    )
    .unwrap();
    let doc = out.project().unwrap();
    let bridge = &doc["snapshots"]["bridge@1.0.0(tag@1.0.0)(widget@1.0.0)"];
    let widget = bridge["dependencies"]["widget"].as_str().unwrap();
    let body = &doc["snapshots"][format!("widget@{widget}")];
    assert_eq!(body["dependencies"]["engine"], "1.0.0");
    assert_eq!(body["dependencies"]["asset"], "link:a");
    assert!(body["optionalDependencies"].get("addon").is_none());
}

#[test]
fn the_archive_can_drop_an_ordinary_edge_parallel_to_a_forwarded_v13_peer() {
    let (mut old, before) = super::v13_workspace("1.0.0", "1.0.0", true, false, false);
    let (installed, after) = super::v13_workspace("2.0.0", "2.0.0", true, false, false);
    // The archive forwards engine to dependents but has no ordinary engine edge.
    old["packages"]["widget@1.0.0"]["snapshots"][0]
        .as_object_mut()
        .unwrap()
        .remove("dependencies");
    let out = converge(
        &parse(old),
        &parse(installed),
        &[change(".", &before, &after)],
        Default::default(),
    )
    .unwrap();
    let d = out.project().unwrap();
    let bridge = &d["snapshots"]["bridge@1.0.0(tag@1.0.0)(widget@1.0.0)"];
    let chosen = bridge["dependencies"]["widget"].as_str().unwrap();
    let widget = &d["snapshots"][format!("widget@{chosen}")];
    assert!(chosen.contains("(engine@1.0.0)"), "{chosen}");
    assert!(widget["dependencies"].get("engine").is_none());
}

#[test]
fn two_out_of_range_donors_require_reselecting_the_live_entrys_bridge() {
    use super::merge_callbacks::live_engine;
    use locksmith::{MergeContext, MergeTarget, WorkspaceConfig, merge};
    use std::collections::BTreeMap;

    let old = include_str!("../../fixtures/v13-live-engine/archived-providers/base.yaml");
    let base = locksmith::Lockfile::parse(old).unwrap();
    let mut other: serde_json::Value = serde_json::from_str(old).unwrap();
    other["projects"]["apps/other"]["dependencies"] = json!({"tag":"1.0.0"});
    let other = parse(other);
    let upgrade = locksmith::Lockfile::parse(include_str!(
        "../../fixtures/v13-live-engine/archived-providers/upgrade.yaml"
    ))
    .unwrap();
    for lock in [&base, &other, &upgrade] {
        assert_eq!(live_engine(lock), "2.0.0");
    }
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"dependencies":{"entry":"2.0.0","tag":"1.0.0"}}),
        ),
        ("apps/other".into(), json!({"dependencies":{"tag":"1.0.0"}})),
        (
            "apps/keeper".into(),
            json!({"dependencies":{"bridge":"1.0.0"}}),
        ),
    ]);
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"packages":["apps/*"],"lockfile":{"format":"v13"},"dedupePeers":true,"minimumReleaseAge":0}),
        &"12.30.1".parse().unwrap(),
    ).unwrap();
    let out = merge(
        &base,
        &other,
        &upgrade,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configuration: &config,
            configurations: [&config; 3],
            registry: None,
            patches: &BTreeMap::new(),
        }),
    )
    .unwrap();
    assert_eq!(live_engine(&out), "2.0.0");
    let doc = out.project().unwrap();
    let bridge = doc["importers"]["apps/keeper"]["dependencies"]["bridge"]["version"]
        .as_str()
        .unwrap();
    let widget = doc["snapshots"][format!("bridge@{bridge}")]["dependencies"]["widget"]
        .as_str()
        .unwrap();
    assert_eq!(
        doc["snapshots"][format!("widget@{widget}")]["dependencies"]["engine"],
        "1.1.0"
    );
}

#[test]
fn conflicting_live_peer_requirements_identify_the_affected_workspace() {
    use locksmith::{LockfileError, MergeContext, MergeTarget, WorkspaceConfig, merge};
    use std::collections::BTreeMap;

    let manifest = |entry| json!({"dependencies":{"entry":entry,"tag":"1.0.0"}});
    let make = |left: &str, right: &str| {
        let mut importers = json!({".":{}});
        let mut snapshots = json!({"tag@1.0.0":{}});
        for (id, entry, engine, codec) in [
            ("apps/left", left, "2.0.0", "1.0.0"),
            ("apps/right", right, "1.0.0", "2.0.0"),
        ] {
            let bridge = match entry {
                "1.0.0" => "2.0.0",
                "3.0.0" => "3.0.0",
                _ => "1.0.0",
            };
            let pin = format!("{bridge}(tag@1.0.0)(widget@1.0.0)");
            let widget = format!("1.0.0(codec@{codec})(engine@{engine})");
            importers[id] = json!({"dependencies":{
                "entry":{"specifier":entry,"version":entry},
                "tag":{"specifier":"1.0.0","version":"1.0.0"}}});
            snapshots[format!("entry@{entry}")] = json!({"dependencies":{"bridge":pin}});
            snapshots[format!("bridge@{pin}")] =
                json!({"dependencies":{"tag":"1.0.0","widget":widget}});
            snapshots[format!("widget@{widget}")] =
                json!({"dependencies":{"codec":codec,"engine":engine}});
            snapshots[format!("engine@{engine}")] = json!({});
            snapshots[format!("codec@{codec}")] = json!({});
        }
        let mut doc = super::lock(importers, snapshots).project().unwrap().clone();
        for (key, publication) in doc["packages"].as_object_mut().unwrap() {
            if key.starts_with("bridge@") {
                publication["peerDependencies"] = json!({"tag":"1","widget":"1"});
            }
        }
        doc["packages"]["widget@1.0.0"]["peerDependencies"] = json!({"codec":"^2","engine":"^2"});
        parse(doc)
    };
    let base = make("1.0.0", "3.0.0");
    let ours = make("1.0.0", "2.0.0");
    let theirs = make("2.0.0", "3.0.0");
    let manifests = BTreeMap::from([
        (".".into(), json!({})),
        ("apps/left".into(), manifest("2.0.0")),
        ("apps/right".into(), manifest("2.0.0")),
    ]);
    let config = WorkspaceConfig::default();
    let error = merge(
        &base,
        &ours,
        &theirs,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            configuration: &config,
            configurations: [&config; 3],
            manifests: &manifests,
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap_err();
    let LockfileError::ResolutionRequired { message, .. } = error else {
        panic!("{error}")
    };
    assert!(message.contains("widget@1.0.0"), "{message}");
    assert!(
        message.contains("apps/left") && message.contains("engine")
            || message.contains("apps/right") && message.contains("codec"),
        "{message}"
    );
}
