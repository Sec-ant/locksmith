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

#[test]
fn an_optional_override_cannot_authorize_a_production_extension_pin() {
    let extensions = json!({"host":{"dependencies":{"leaf":"^1"}}});
    for rule in ["host>leaf:optional", "host>leaf@^1:optional"] {
        let overrides = json!({rule:"2.0.0"});
        let cfg = WorkspaceConfig::from_pnpm_version(
            &json!({"overrides":overrides,"packageExtensions":extensions}),
            &"12.29.0".parse().unwrap(),
        )
        .unwrap();
        let context = RepairContext {
            manifests: &BTreeMap::from([(".".into(), json!({"dependencies":{"host":"1.0.0"}}))]),
            configuration: &cfg,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: false,
        };
        // pnpm 12's checksum for the production extension above.
        let mut doc = json!({
            "lockfileVersion":"9.0","overrides":overrides,
            "packageExtensionsChecksum":"sha256-7h3c0FNBcVHnmglI5rGAy7PIOvJQqh6Zn0p0D/V1ynw=",
            "importers":{".":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"}}}},
            "packages":{"host@1.0.0":{"resolution":{}},"leaf@1.0.0":{"resolution":{}},"leaf@2.0.0":{"resolution":{}}},
            "snapshots":{"host@1.0.0":{"dependencies":{"leaf":"1.0.0"}},"leaf@1.0.0":{},"leaf@2.0.0":{}}
        });
        assert_eq!(
            repair(&doc.to_string(), &context).unwrap().project(),
            Some(&doc)
        );
        doc["snapshots"]["host@1.0.0"]["dependencies"]["leaf"] = "2.0.0".into();
        assert!(matches!(
            repair(&doc.to_string(), &context),
            Err(LockfileError::ResolutionRequired {
                request: Some(_),
                ..
            })
        ));
    }
}

#[test]
fn repair_checks_snapshot_groups_and_peer_evidence_before_rewriting_extensions() {
    use locksmith::{RegistryMetadata, RegistryRequest};
    use sha2::{Digest, Sha256};
    let extensions = json!({"host":{"dependencies":{"leaf":"^1"}}});
    let overrides = json!({"host>leaf:prod":"2.0.0"});
    let cfg = WorkspaceConfig::from_pnpm_version(
        &json!({"overrides":overrides,"packageExtensions":extensions}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let mut registry = RegistryMetadata::default();
    registry.insert(
        &RegistryRequest::Manifest { name:"host".into(), version:"1.0.0".into() },
        json!({"name":"host","version":"1.0.0","dist":{"integrity":integrity,"tarball":"https://example.org/host.tgz"}}),
        "https://example.org/", false,
    ).unwrap();
    let context = RepairContext {
        manifests: &BTreeMap::from([(".".into(), json!({"dependencies":{"host":"1.0.0"}}))]),
        configuration: &cfg,
        patches: &BTreeMap::new(),
        parents: &[],
        registry: Some(&registry),
        no_orphans: false,
    };
    let mut doc = json!({
        "lockfileVersion":"9.0","overrides":overrides,
        "packageExtensionsChecksum":"sha256-7h3c0FNBcVHnmglI5rGAy7PIOvJQqh6Zn0p0D/V1ynw=",
        "importers":{".":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "packages":{"host@1.0.0":{"resolution":{"integrity":integrity}},"leaf@1.0.0":{"resolution":{}},"leaf@2.0.0":{"resolution":{}}},
        "snapshots":{"host@1.0.0":{"dependencies":{"leaf":"2.0.0"}},"leaf@1.0.0":{},"leaf@2.0.0":{}}
    });
    assert_eq!(
        repair(&doc.to_string(), &context).unwrap().project(),
        Some(&doc)
    );
    let mut duplicate = doc.clone();
    duplicate["snapshots"]["host@1.0.0"]["optionalDependencies"] = json!({"leaf":"1.0.0"});
    assert!(matches!(
        repair(&duplicate.to_string(), &context),
        Err(LockfileError::ResolutionRequired { request: None, path, .. })
            if path == ["snapshots", "host@1.0.0", "leaf"]
    ));
    doc["packages"]["leaf@2.0.0"]["resolution"]["integrity"] = integrity.into();
    doc["snapshots"]["host@1.0.0"]["dependencies"]["leaf"] = "1.0.0".into();
    let repaired = repair(&doc.to_string(), &context).unwrap();
    assert_eq!(
        repaired.project().unwrap()["snapshots"]["host@1.0.0"]["dependencies"]["leaf"],
        "2.0.0"
    );
    let hash = format!("{:x}", Sha256::digest("leaf@1.0.0"));
    let version = format!("1.0.0({})", &hash[..32]);
    let instance = format!("host@{version}");
    doc["importers"]["."]["dependencies"]["host"]["version"] = version.into();
    doc["packages"]["host@1.0.0"]["peerDependencies"] = json!({"leaf":"*"});
    doc["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("host@1.0.0");
    doc["snapshots"][&instance] = json!({"dependencies":{"leaf":"1.0.0"}});
    let result = repair(&doc.to_string(), &context);
    assert!(
        matches!(&result, Err(LockfileError::ResolutionRequired { request: None, path, .. })
            if path == &["snapshots", "host@1.0.0", "leaf"]),
        "the lock has peer metadata missing from the publication: {result:?}"
    );

    // With matching metadata the digest binds leaf@1, even though the
    // ordinary override would otherwise select leaf@2.
    let mut peer_registry = RegistryMetadata::default();
    peer_registry
        .insert(
            &RegistryRequest::Manifest {
                name: "host".into(),
                version: "1.0.0".into(),
            },
            json!({"name":"host","version":"1.0.0","peerDependencies":{"leaf":"*"},
            "dist":{"integrity":integrity,"tarball":"https://example.org/host.tgz"}}),
            "https://example.org/",
            false,
        )
        .unwrap();
    let context = RepairContext {
        registry: Some(&peer_registry),
        ..context
    };
    assert_eq!(
        repair(&doc.to_string(), &context).unwrap().project(),
        Some(&doc)
    );

    // A digest for a different provider cannot authorize rewriting this edge.
    let mismatched = format!("{:x}", Sha256::digest("leaf@2.0.0"));
    let version = format!("1.0.0({})", &mismatched[..32]);
    let other = format!("host@{version}");
    doc["importers"]["."]["dependencies"]["host"]["version"] = version.into();
    doc["snapshots"][&other] = doc["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove(&instance)
        .unwrap();
    let result = repair(&doc.to_string(), &context);
    assert!(
        matches!(&result, Err(LockfileError::ResolutionRequired { request: None, path, .. })
            if path == &["snapshots", other.as_str(), "leaf"]),
        "a published ordinary edge cannot change under an unverified peer hash: {result:?}"
    );
}

#[test]
fn repair_retains_a_fixed_ordinary_tag_only_with_its_recorded_peer_binding() {
    let extensions = json!({"host":{"dependencies":{"leaf":"^1"}}});
    let overrides = json!({"host>leaf:prod":"latest"});
    let cfg = WorkspaceConfig::from_pnpm_version(
        &json!({"overrides":overrides,"packageExtensions":extensions,"autoInstallPeers":false}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    for (host, external) in [
        ("host@1.0.0(a@1.0.0)", false),
        ("host@1.0.0(a@1.0.0)(leaf@1.0.0)", true),
        // pnpm 12.29 encodes the same two provider sets at peersSuffixMaxLength: 4.
        ("host@1.0.0(d0d44043b0c3a8f48821779854a87e23)", false),
        ("host@1.0.0(4e45d1a11ef755262dc62c70e6286b4c)", true),
    ] {
        let mut dependencies = json!({"a":{"specifier":"1.0.0","version":"1.0.0"},"host":{"specifier":"1.0.0","version":host.strip_prefix("host@").unwrap()}});
        let mut declared = json!({"host":"1.0.0","a":"1.0.0"});
        if external {
            dependencies["leaf"] = json!({"specifier":"1.0.0","version":"1.0.0"});
            declared["leaf"] = json!("1.0.0");
        }
        let context = RepairContext {
            manifests: &BTreeMap::from([(".".into(), json!({"dependencies":declared}))]),
            configuration: &cfg,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: false,
        };
        let mut doc = json!({"lockfileVersion":"9.0","settings":{"autoInstallPeers":false,"excludeLinksFromLockfile":false},
            "overrides":overrides,"packageExtensionsChecksum":"sha256-7h3c0FNBcVHnmglI5rGAy7PIOvJQqh6Zn0p0D/V1ynw=",
            "importers":{".":{"dependencies":dependencies}},
            "packages":{"host@1.0.0":{"resolution":{},"peerDependencies":{"a":"*","leaf":"*"}},"a@1.0.0":{"resolution":{}},"leaf@1.0.0":{"resolution":{}},"leaf@2.0.0":{"resolution":{}}},
            "snapshots":{host:{"dependencies":{"a":"1.0.0","leaf":"1.0.0"}},"a@1.0.0":{},"leaf@1.0.0":{},"leaf@2.0.0":{}}});
        let source = doc.to_string();
        assert_eq!(
            repair(&source, &context)
                .unwrap()
                .to_yaml(Default::default())
                .unwrap(),
            source
        );
        if external {
            doc["snapshots"][host]["dependencies"]["leaf"] = "2.0.0".into();
            assert!(matches!(
                repair(&doc.to_string(), &context),
                Err(LockfileError::ResolutionRequired { .. })
            ));
        }
        doc["snapshots"][host]["dependencies"]
            .as_object_mut()
            .unwrap()
            .remove("leaf");
        assert!(matches!(
            repair(&doc.to_string(), &context),
            Err(LockfileError::ResolutionRequired { .. })
        ));
    }
}
