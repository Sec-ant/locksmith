use super::{LOCK, run};
use locksmith::{Lockfile, LockfileError, RepairContext, Value, WorkspaceConfig, repair};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn repair_keeps_the_pnpm_version_specific_group_of_a_linked_dev_peer() {
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"devDependencies":{"sdk":"^1"},"peerDependencies":{"sdk":"^1"}}),
        ),
        ("sdk".into(), json!({"name":"sdk","version":"1.2.0"})),
    ]);
    let settings = json!({"overrides":{"sdk":"link:sdk"}});
    for (version, group) in [("12.16.1", "dependencies"), ("12.17.0", "devDependencies")] {
        let config =
            WorkspaceConfig::from_pnpm_version(&settings, &version.parse().unwrap()).unwrap();
        let mut doc = json!({"lockfileVersion":"9.0","overrides":{"sdk":"link:sdk"},
            "importers":{".":{},"sdk":{}}});
        doc["importers"]["."][group]["sdk"] = json!({"specifier":"link:sdk","version":"link:sdk"});
        let repaired = repair(
            &doc.to_string(),
            &RepairContext {
                manifests: &manifests,
                configuration: &config,
                patches: &BTreeMap::new(),
                parents: &[],
                registry: None,
                no_orphans: false,
            },
        )
        .unwrap();
        assert_eq!(repaired.project().unwrap(), &doc);
    }
}

#[test]
fn recovers_the_exact_missing_peer_snapshot_and_its_transitive_closure() {
    let before = LOCK.replace(
        "  chosen@1.0.1: {}",
        "  chosen@1.0.1:\n    dependencies:\n      child: 3.0.0(peer@1.0.0)",
    );
    let mut donor = Lockfile::parse(&before).unwrap().project().unwrap().clone();
    donor["snapshots"]["child@3.0.0(peer@1.0.0)"] = json!({"dependencies":{"peer":"1.0.0"}});
    donor["snapshots"]["peer@1.0.0"] = json!({});
    donor["packages"]["child@3.0.0"] =
        json!({"resolution": {"integrity":"sha512-child"},"peerDependencies":{"peer":"^1"}});
    donor["packages"]["peer@1.0.0"] = json!({"resolution": {"integrity":"sha512-peer"}});
    donor["importers"]["."]["dependencies"]["stable"]["version"] = json!("2.0.1");
    let parent = Lockfile::parse(&donor.to_string()).unwrap();
    let repaired = run(&before, "^1.0.0", Some(&parent)).unwrap();
    let graph: Value = Lockfile::parse(&repaired)
        .unwrap()
        .project()
        .unwrap()
        .clone();
    assert_eq!(graph["snapshots"], donor["snapshots"]);
    assert_eq!(graph["packages"], donor["packages"]);
    assert_eq!(
        graph["importers"],
        Lockfile::parse(&before).unwrap().project().unwrap()["importers"]
    );
    assert_eq!(run(&repaired, "^1.0.0", None).unwrap(), repaired);
}

#[test]
fn changing_a_direct_provider_repairs_only_its_consumers_peer_identity() {
    let current = json!({
        "lockfileVersion":"9.0",
        "importers":{".":{"dependencies":{"engine":{"specifier":"1.0.0","version":"1.0.0"},"plugin":{"specifier":"1.0.0","version":"1.0.0(engine@1.0.0)"}}}},
        "packages":{"engine@1.0.0":{"resolution":{}},"engine@2.0.0":{"resolution":{}},"plugin@1.0.0":{"resolution":{},"peerDependencies":{"engine":"*"}}},
        "snapshots":{"engine@1.0.0":{},"engine@2.0.0":{},"plugin@1.0.0(engine@1.0.0)":{"dependencies":{"engine":"1.0.0"}},"plugin@1.0.0(engine@2.0.0)":{"dependencies":{"engine":"2.0.0"}}}
    });
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"engine":"2.0.0","plugin":"1.0.0"}}),
    )]);
    let ctx = RepairContext {
        manifests: &manifests,
        configuration: &WorkspaceConfig::default(),
        patches: &BTreeMap::new(),
        parents: &[],
        registry: None,
        no_orphans: false,
    };
    let mut missing = current.clone();
    missing["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("plugin@1.0.0(engine@2.0.0)");
    for input in [&current, &missing] {
        let repaired = repair(&input.to_string(), &ctx).unwrap();
        let doc = repaired.project().unwrap();
        assert_eq!(
            doc["importers"]["."]["dependencies"]["plugin"]["version"],
            "1.0.0(engine@2.0.0)"
        );
        assert_eq!(doc["packages"], current["packages"]);
        assert_eq!(doc["snapshots"], current["snapshots"]);
    }
}

#[test]
fn repairs_a_required_extension_in_each_consumers_peer_scope() {
    use md5::{Digest, Md5};

    let extension = json!({"host@1.0.0":{"dependencies":{"addon":"1.0.0"}}});
    let overrides = json!({"host@1>addon":"2.0.0"});
    let cfg =
        WorkspaceConfig::from_pnpm(&json!({"overrides":overrides,"packageExtensions":extension}))
            .unwrap();
    let manifests = BTreeMap::from([
        (".".into(), json!({})),
        ("a".into(), json!({"dependencies":{"host":"1.0.0"}})),
        ("b".into(), json!({"dependencies":{"host":"1.0.0"}})),
    ]);
    let ctx = RepairContext {
        manifests: &manifests,
        configuration: &cfg,
        patches: &BTreeMap::new(),
        parents: &[],
        registry: None,
        no_orphans: false,
    };
    let mut doc = json!({
        "lockfileVersion":"9.0", "overrides":overrides,
        "packageExtensionsChecksum":format!("{:x}",Md5::digest(extension.to_string())),
        "importers":{".":{}}, "packages":{}, "snapshots":{}
    });
    for name in [
        "addon@1.0.0",
        "addon@2.0.0",
        "host@1.0.0",
        "ui@1.0.0",
        "ui@2.0.0",
    ] {
        doc["packages"][name] = json!({"resolution":{"integrity":"sha512-example"}});
    }
    for name in ["addon@2.0.0", "host@1.0.0"] {
        doc["packages"][name]["peerDependencies"] = json!({"ui":"*"});
    }
    for (app, ui) in [("a", "1.0.0"), ("b", "2.0.0")] {
        let host = format!("1.0.0(ui@{ui})");
        doc["importers"][app] =
            json!({"dependencies":{"host":{"specifier":"1.0.0","version":host}}});
        doc["snapshots"][format!("host@{host}")] = json!({"dependencies":{"ui":ui}});
        doc["snapshots"][format!("addon@2.0.0(ui@{ui})")] = json!({"dependencies":{"ui":ui}});
        doc["snapshots"][format!("ui@{ui}")] = json!({});
    }
    doc["snapshots"]["addon@1.0.0"] = json!({});
    doc["snapshots"]["host@1.0.0(ui@1.0.0)"]["dependencies"]["addon"] = "1.0.0".into();
    let run = |d: &Value| repair(&serde_saphyr::to_string(d).unwrap(), &ctx);
    let result = run(&doc).unwrap();
    let mut expected = doc.clone();
    for ui in ["1.0.0", "2.0.0"] {
        expected["snapshots"][format!("host@1.0.0(ui@{ui})")]["dependencies"]["addon"] =
            format!("2.0.0(ui@{ui})").into();
    }
    assert_eq!(result.project(), Some(&expected));
    let output = result.to_yaml(locksmith::FormatOptions::default()).unwrap();
    assert_eq!(
        repair(&output, &ctx)
            .unwrap()
            .to_yaml(locksmith::FormatOptions::default())
            .unwrap(),
        output
    );

    let mut missing = doc.clone();
    missing["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("addon@2.0.0(ui@2.0.0)");
    assert!(
        matches!(run(&missing),Err(LockfileError::ResolutionRequired { path, .. }) if path==["snapshots","host@1.0.0(ui@2.0.0)","addon"])
    );

    doc["packages"]["plugin@1.0.0"] = json!({"resolution":{},"peerDependencies":{"addon":"*"}});
    doc["snapshots"]["plugin@1.0.0(addon@1.0.0)"] = json!({"dependencies":{"addon":"1.0.0"}});
    doc["snapshots"]["host@1.0.0(ui@1.0.0)"]["dependencies"]["plugin"] =
        "1.0.0(addon@1.0.0)".into();
    assert!(
        matches!(run(&doc),Err(LockfileError::ResolutionRequired { path, .. }) if path==["snapshots","host@1.0.0(ui@1.0.0)","plugin"])
    );
}

#[test]
fn unreachable_extension_dependencies_are_preserved_with_or_without_a_donor() {
    use md5::{Digest, Md5};
    let extensions = json!({"host@1.0.0":{"dependencies":{"addon":"1.0.0"}}});
    let overrides = json!({"host@1>addon":"2.0.0"});
    let config =
        WorkspaceConfig::from_pnpm(&json!({"overrides":overrides,"packageExtensions":extensions}))
            .unwrap();
    let manifests = BTreeMap::from([(".".into(), json!({}))]);
    let mut doc = json!({"lockfileVersion":"9.0","overrides":overrides,"packageExtensionsChecksum":format!("{:x}",Md5::digest(extensions.to_string())),
        "importers":{".":{}},"packages":{"host@1.0.0":{"resolution":{}},"addon@1.0.0":{"resolution":{}}},
        "snapshots":{"host@1.0.0":{"dependencies":{"addon":"1.0.0"}},"addon@1.0.0":{}}});
    for donor in [false, true] {
        if donor {
            doc["packages"]["addon@2.0.0"] = json!({"resolution":{}});
            doc["snapshots"]["addon@2.0.0"] = json!({});
        }
        let source = doc.to_string();
        let result = repair(
            &source,
            &RepairContext {
                manifests: &manifests,
                configuration: &config,
                patches: &BTreeMap::new(),
                parents: &[],
                registry: None,
                no_orphans: false,
            },
        )
        .unwrap();
        assert_eq!(
            result.to_yaml(locksmith::FormatOptions::default()).unwrap(),
            source
        );
    }
}

#[test]
fn repair_recovers_patched_snapshot_with_normalized_patch_path() {
    use sha2::{Digest, Sha256};

    let patch_body = "diff --git a/index.js b/index.js\n";
    let hash = format!("{:x}", Sha256::digest(patch_body.as_bytes()));
    let patch_cfg =
        WorkspaceConfig::from_pnpm(&json!({"patchedDependencies": {"pkg": "./patches/a.patch"}}))
            .unwrap();
    let patches = BTreeMap::from([("./patches/a.patch".into(), patch_body.to_owned())]);
    let current = json!({
        "lockfileVersion": "9.0",
        "patchedDependencies": {"pkg": {"hash": hash, "path": "./patches/a.patch"}},
        "importers": {".": {"dependencies": {"pkg": {"specifier": "1.0.0", "version": format!("1.0.0(patch_hash={hash})")}}}},
        "packages": {"pkg@1.0.0": {"resolution": {"integrity": "sha512-pkg"}}},
        "snapshots": {}
    });
    let parent_doc = json!({
        "lockfileVersion": "9.0",
        "patchedDependencies": {"pkg": {"hash": hash, "path": "patches/a.patch"}},
        "importers": {".": {"dependencies": {"pkg": {"specifier": "1.0.0", "version": format!("1.0.0(patch_hash={hash})")}}}},
        "packages": {"pkg@1.0.0": {"resolution": {"integrity": "sha512-pkg"}}},
        "snapshots": {format!("pkg@1.0.0(patch_hash={hash})"): {"dependencies": {"leaf": "1.0.0"}}}
    });
    let leaf_manifests = BTreeMap::from([(".".into(), json!({"dependencies": {"pkg": "1.0.0"}}))]);
    let mut parent_full = parent_doc;
    parent_full["packages"]["leaf@1.0.0"] = json!({"resolution": {"integrity": "sha512-leaf"}});
    parent_full["snapshots"]["leaf@1.0.0"] = json!({});
    let parent = Lockfile::parse(&parent_full.to_string()).unwrap();
    let repaired = repair(
        &current.to_string(),
        &RepairContext {
            manifests: &leaf_manifests,
            configuration: &patch_cfg,
            patches: &patches,
            parents: &[(&parent, &patch_cfg)],
            registry: None,
            no_orphans: false,
        },
    )
    .unwrap();
    assert!(
        repaired.project().unwrap()["snapshots"]
            .get(format!("pkg@1.0.0(patch_hash={hash})"))
            .is_some()
    );
}
