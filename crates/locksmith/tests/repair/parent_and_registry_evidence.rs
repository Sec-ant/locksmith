use super::{INTEGRITY, LOCK, publication};
use locksmith::{Lockfile, LockfileError, RepairContext, Value, WorkspaceConfig, repair};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn parent_projects_can_restore_a_pin_without_selecting_a_bootstrap_from_them() {
    let environment = json!({"lockfileVersion":"9.0",
        "importers":{".":{"packageManagerDependencies":{"pnpm":{"specifier":"12.20.0","version":"12.20.0"}}}},
        "packages":{"pnpm@12.20.0":{"resolution":{}}},"snapshots":{"pnpm@12.20.0":{}}});
    let input =
        format!("---\n{environment}\n---\nlockfileVersion: '9.0'\nimporters: {{.: {{}}}}\n");
    let parent = json!({"lockfileVersion":"9.0",
        "importers":{".":{"dependencies":{"tool":{"specifier":"^1","version":"1.2.0"}}}},
        "packages":{"tool@1.2.0":{"resolution":{"integrity":"sha512-tool"}}},"snapshots":{"tool@1.2.0":{}}});
    let mut parent_environment = environment.clone();
    parent_environment["packages"]["pnpm@12.20.0"]["resolution"]["integrity"] =
        json!("sha512-parent-bootstrap");
    let parent = Lockfile::parse(&format!("---\n{parent_environment}\n---\n{parent}\n")).unwrap();
    let configuration =
        WorkspaceConfig::from_pnpm_version(&json!({}), &"12.21.0".parse().unwrap()).unwrap();
    let previous =
        WorkspaceConfig::from_pnpm_version(&json!({}), &"12.20.0".parse().unwrap()).unwrap();
    let restored = repair(
        &input,
        &RepairContext {
            manifests: &BTreeMap::from([(".".into(), json!({"dependencies":{"tool":"^1"}}))]),
            configuration: &configuration,
            parents: &[(&parent, &previous)],
            patches: &BTreeMap::new(),
            registry: None,
            no_orphans: false,
        },
    )
    .unwrap();
    assert_eq!(restored.environment(), Some(&environment));
    assert_eq!(
        restored.project().unwrap()["importers"]["."]["dependencies"]["tool"]["version"],
        "1.2.0"
    );
}

#[test]
fn registry_evidence_restores_the_named_release_and_its_exact_optional_peer() {
    use locksmith::{RegistryMetadata, RegistryRequest, RepairInput};
    let input = LOCK.replace(
        "  chosen@1.0.1: {}",
        "  chosen@1.0.1:\n    dependencies:\n      transport: 3.0.0(stable@2.0.2)",
    );
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"chosen":"catalog:","stable":"^2.0.0"}}),
    )]);
    let cfg = WorkspaceConfig::from_pnpm(&json!({"catalog":{"chosen":"^1.0.0"}})).unwrap();
    let ctx = RepairContext {
        manifests: &manifests,
        configuration: &cfg,
        patches: &BTreeMap::new(),
        parents: &[],
        registry: None,
        no_orphans: false,
    };
    let source = RepairInput::parse(&input).unwrap();
    let LockfileError::ResolutionRequired {
        request: Some(request),
        ..
    } = source.apply(&ctx).unwrap_err()
    else {
        panic!("expected an exact registry request")
    };
    assert_eq!(
        *request,
        RegistryRequest::Manifest {
            name: "transport".into(),
            version: "3.0.0".into()
        }
    );
    let mut registry = RegistryMetadata::default();
    registry.insert(&request,json!({"name":"transport","version":"3.0.0","peerDependencies":{"stable":"^2"},"peerDependenciesMeta":{"stable":{"optional":true}},"dist":{"integrity":"sha512-T06YHNwS+4WJyrYrEWmZa+Iy87bJlWYDYrMBD48tiSqTPPrkMmfPy9zmtJ8bPYCpkFWc4CiQXk79Aml3c+rwvA==","tarball":"https://registry.example/transport/-/transport-3.0.0.tgz"}}),"https://registry.example/",false).unwrap();
    let output = source
        .apply(&RepairContext {
            registry: Some(&registry),
            ..ctx
        })
        .unwrap();
    let doc = output.project().unwrap();
    assert_eq!(
        doc["importers"],
        Lockfile::parse(&input).unwrap().project().unwrap()["importers"]
    );
    assert_eq!(
        doc["snapshots"]["transport@3.0.0(stable@2.0.2)"],
        json!({"optionalDependencies":{"stable":"2.0.2"}})
    );
}

#[test]
fn exact_manifest_repair_only_resolves_reachable_records() {
    use locksmith::{RegistryMetadata, RegistryRequest};
    let mut manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"a":"^1"}}))]);
    let mut input = json!({"lockfileVersion":"9.0",
        "importers":{".":{"dependencies":{"a":{"specifier":"^1","version":"1.0.0"}}}},
        "snapshots":{"a@1.0.0":{},"orphan@1.0.0":{"dependencies":{"b":"1.0.0"}}}});
    let mut registry = RegistryMetadata::default();
    for (name, deps) in [("a", json!({})), ("b", json!({"c":"^1"}))] {
        registry
            .insert(
                &RegistryRequest::Manifest {
                    name: name.into(),
                    version: "1.0.0".into(),
                },
                json!({"name":name,"version":"1.0.0","dependencies":deps,
                "dist":{"integrity":"sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=",
                "tarball":format!("https://registry.example/{name}/-/{name}-1.0.0.tgz")}}),
                "https://registry.example/",
                false,
            )
            .unwrap();
    }
    let run = |doc: &Value, manifests: &BTreeMap<String, Value>, no_orphans| {
        repair(
            &doc.to_string(),
            &RepairContext {
                manifests,
                configuration: &WorkspaceConfig::default(),
                patches: &BTreeMap::new(),
                parents: &[],
                registry: Some(&registry),
                no_orphans,
            },
        )
    };
    for prune in [false, true] {
        let lock = run(&input, &manifests, prune).unwrap();
        let doc = lock.project().unwrap();
        assert!(doc["packages"]["a@1.0.0"]["resolution"]["integrity"].is_string());
        assert_eq!(doc["snapshots"].get("orphan@1.0.0").is_some(), !prune);
        assert!(doc["packages"].get("b@1.0.0").is_none());
    }
    input["importers"]["."]["dependencies"]["b"] = json!({"specifier":"^1","version":"1.0.0"});
    manifests.get_mut(".").unwrap()["dependencies"]["b"] = json!("^1");
    assert!(
        matches!(run(&input, &manifests, true), Err(LockfileError::ResolutionRequired { request:Some(r),.. })
        if *r == (RegistryRequest::Version{name:"c".into(),selector:"^1".into()}))
    );
    input["packages"]["c@1.0.0"] = json!({"resolution":{}});
    input["snapshots"]["c@1.0.0"] = json!({});
    let lock = run(&input, &manifests, true).unwrap();
    let doc = lock.project().unwrap();
    assert_eq!(doc["snapshots"]["b@1.0.0"]["dependencies"]["c"], "1.0.0");
    assert!(doc["snapshots"].get("orphan@1.0.0").is_none());
}

#[test]
fn repair_composes_parent_snapshots_with_exact_publications() {
    use locksmith::{RegistryMetadata, RegistryRequest};
    const DIGEST: &str = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let package = json!({"resolution":{"integrity":DIGEST}});
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"a":"^1"}}))]);
    let config = WorkspaceConfig::default();
    let full = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"a":{"specifier":"^1","version":"1.0.0"}}}},
        "packages":{"a@1.0.0":package,"b@1.0.0":package,"c@1.0.0":package},
        "snapshots":{"a@1.0.0":{"dependencies":{"b":"1.0.0"}},"b@1.0.0":{"dependencies":{"c":"1.0.0"}},"c@1.0.0":{}}});
    let mut parent = full.clone();
    parent["packages"]["b@1.0.0"]["resolution"]["integrity"] =
        json!("sha256-ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=");
    parent["snapshots"]["b@1.0.0"] = json!({});
    let parent = Lockfile::parse(&parent.to_string()).unwrap();
    let mut registry = RegistryMetadata::default();
    registry
        .insert(
            &RegistryRequest::Manifest {
                name: "b".into(),
                version: "1.0.0".into(),
            },
            json!({"name":"b","version":"1.0.0","dependencies":{"c":"^1"},
            "dist":{"integrity":DIGEST,"tarball":"https://registry.example/b/-/b-1.0.0.tgz"}}),
            "https://registry.example/",
            false,
        )
        .unwrap();
    let ctx = RepairContext {
        manifests: &manifests,
        configuration: &config,
        patches: &BTreeMap::new(),
        parents: &[(&parent, &config)],
        registry: Some(&registry),
        no_orphans: false,
    };
    for lost in [&["a@1.0.0"][..], &["b@1.0.0"], &["a@1.0.0", "b@1.0.0"]] {
        let mut damaged = full.clone();
        for key in lost {
            damaged["snapshots"].as_object_mut().unwrap().remove(*key);
        }
        let result = repair(&damaged.to_string(), &ctx).unwrap();
        assert_eq!(result.project(), Some(&full), "{lost:?}");
    }
}

#[test]
fn restoring_only_package_metadata_keeps_the_locked_tag_selection() {
    use locksmith::{RegistryMetadata, RegistryRequest};
    let digest = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let mut registry = RegistryMetadata::default();
    let a = json!({"name":"a","version":"1.0.0","dependencies":{"b":"latest"},"engines":{"node":">=18"},
        "dist":{"integrity":digest,"tarball":"https://registry.example/a/-/a-1.0.0.tgz"}});
    registry
        .insert(
            &RegistryRequest::Manifest {
                name: "a".into(),
                version: "1.0.0".into(),
            },
            a.clone(),
            "https://registry.example/",
            false,
        )
        .unwrap();
    let full = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"a":{"specifier":"^1","version":"1.0.0"}}}},
        "packages":{"a@1.0.0":{"resolution":{"integrity":digest},"engines":{"node":">=18"}},"b@1.0.0":{"resolution":{"integrity":digest}}},
        "snapshots":{"a@1.0.0":{"dependencies":{"b":"1.0.0"}},"b@1.0.0":{}}});
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"a":"^1"}}))]);
    let ctx = RepairContext {
        manifests: &manifests,
        configuration: &WorkspaceConfig::default(),
        patches: &BTreeMap::new(),
        parents: &[],
        registry: Some(&registry),
        no_orphans: false,
    };
    let mut damaged = full.clone();
    damaged["packages"]
        .as_object_mut()
        .unwrap()
        .remove("a@1.0.0");
    assert_eq!(
        repair(&damaged.to_string(), &ctx).unwrap().project(),
        Some(&full)
    );
    damaged["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("a@1.0.0");
    assert!(
        matches!(repair(&damaged.to_string(),&ctx),Err(LockfileError::ResolutionRequired{request:Some(r),..}) if *r == (RegistryRequest::Version{name:"b".into(),selector:"latest".into()}))
    );
    // A second importer can require contextual resolution in the same repair.
    // A previously selected release still has a witnessed snapshot in the target.
    registry
        .insert(
            &RegistryRequest::Version {
                name: "a".into(),
                selector: "^1".into(),
            },
            a,
            "https://registry.example/",
            false,
        )
        .unwrap();
    registry
        .insert(
            &RegistryRequest::Manifest {
                name: "d".into(),
                version: "1.0.0".into(),
            },
            json!({"name":"d","version":"1.0.0","dependencies":{"b":"^1"},
            "dist":{"integrity":digest,"tarball":"https://registry.example/d/-/d-1.0.0.tgz"}}),
            "https://registry.example/",
            false,
        )
        .unwrap();
    let mut manifests = manifests.clone();
    manifests.insert("app".into(), json!({"dependencies":{"d":"^1"}}));
    let mut expected = full.clone();
    expected["importers"]["app"] =
        json!({"dependencies":{"d":{"specifier":"^1","version":"1.0.0"}}});
    expected["packages"]["d@1.0.0"] = json!({"resolution":{"integrity":digest}});
    expected["snapshots"]["d@1.0.0"] = json!({"dependencies":{"b":"1.0.0"}});
    let mut damaged = expected.clone();
    damaged["packages"]
        .as_object_mut()
        .unwrap()
        .remove("a@1.0.0");
    damaged["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("d@1.0.0");
    let ctx = RepairContext {
        manifests: &manifests,
        registry: Some(&registry),
        configuration: &WorkspaceConfig::default(),
        patches: &BTreeMap::new(),
        parents: &[],
        no_orphans: false,
    };
    assert_eq!(
        repair(&damaged.to_string(), &ctx).unwrap().project(),
        Some(&expected)
    );
}

#[test]
fn missing_direct_peer_instances_use_the_locked_publication() {
    use locksmith::{RegistryMetadata, RegistryRequest};
    let config = WorkspaceConfig::default();
    for (name, recorded, spec, version) in [
        ("tool", "^1", "^1", "1.0.0"),
        ("alias", "npm:tool@^1", "npm:tool@^1", "1.0.0"),
        ("tool", "1.0.0-beta.1", "*", "1.0.0-beta.1"),
    ] {
        let release = format!("tool@{version}");
        let key = format!("{release}(host@2.0.0)");
        let reference = if name == "tool" {
            format!("{version}(host@2.0.0)")
        } else {
            key.clone()
        };
        let manifests = BTreeMap::from([(
            ".".into(),
            json!({"dependencies":{name:spec,"host":"2.0.0"}}),
        )]);
        let mut doc = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{name:{"specifier":recorded,"version":reference},"host":{"specifier":"2.0.0","version":"2.0.0"}}}},
            "packages":{&release:{"resolution":{"integrity":INTEGRITY},"peerDependencies":{"host":"*"}},"host@2.0.0":{"resolution":{}},"child@1.0.0":{"resolution":{}}},
            "snapshots":{"host@2.0.0":{},"child@1.0.0":{}}});
        let ctx = RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: false,
        };
        let request = RegistryRequest::Manifest {
            name: "tool".into(),
            version: version.into(),
        };
        assert!(
            matches!(repair(&doc.to_string(),&ctx),Err(LockfileError::ResolutionRequired{request:Some(r),..}) if *r == request)
        );
        // A different release satisfying the range cannot displace the current pin.
        doc["packages"]["tool@1.1.0"] = doc["packages"][&release].clone();
        doc["snapshots"]["tool@1.1.0(host@2.0.0)"] = json!({"dependencies":{"host":"2.0.0"}});
        let mut registry = RegistryMetadata::default();
        publication(
            &mut registry,
            ("tool", version),
            json!({"dependencies":{"child":"^1"},"peerDependencies":{"host":"*"}}),
        );
        let lock = repair(
            &doc.to_string(),
            &RepairContext {
                registry: Some(&registry),
                ..ctx
            },
        )
        .unwrap();
        let result = lock.project().unwrap();
        doc["importers"]["."]["dependencies"][name]["specifier"] = json!(spec);
        assert_eq!(result["importers"], doc["importers"]);
        assert_eq!(
            result["snapshots"][&key]["dependencies"],
            json!({"host":"2.0.0","child":"1.0.0"})
        );
        // The same release can still rebind offline to a witnessed peer instance.
        doc["snapshots"][&key] = result["snapshots"][&key].clone();
        doc["importers"]["."]["dependencies"][name]["version"] =
            reference.replace("host@2.0.0", "host@1.0.0").into();
        let rebound = repair(&doc.to_string(), &ctx).unwrap();
        assert_eq!(
            rebound.project().unwrap()["importers"]["."]["dependencies"][name]["version"],
            reference
        );
    }
}

#[test]
fn contextual_repair_requests_the_missing_child_even_with_a_deferred_parent_record() {
    use locksmith::{RegistryMetadata, RegistryRequest};
    let data = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"a":{"specifier":"^1","version":"1.0.0"},"z":{"specifier":"^1","version":"1.0.0"}}}},
        "packages":{"a@1.0.0":{"resolution":{"integrity":INTEGRITY}},"z@1.0.0":{"resolution":{"integrity":INTEGRITY}}},"snapshots":{}});
    let source = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"z":{"specifier":"^1","version":"1.0.0"}}}},
        "overrides":{"unrelated":"1.0.0"},"packages":{"z@1.0.0":data["packages"]["z@1.0.0"]},"snapshots":{"z@1.0.0":{}}});
    let parent = Lockfile::parse(&source.to_string()).unwrap();
    let pc = WorkspaceConfig::from_pnpm(&json!({"overrides":source["overrides"]})).unwrap();
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"a":"^1","z":"^1"}}))]);
    let mut registry = RegistryMetadata::default();
    publication(
        &mut registry,
        ("a", "1.0.0"),
        json!({"dependencies":{"child":"^1"}}),
    );
    let ctx = RepairContext {
        manifests: &manifests,
        configuration: &WorkspaceConfig::default(),
        patches: &BTreeMap::new(),
        parents: &[(&parent, &pc)],
        registry: None,
        no_orphans: false,
    };
    let request = RegistryRequest::Version {
        name: "child".into(),
        selector: "^1".into(),
    };
    let run = |r: &RegistryMetadata| {
        repair(
            &data.to_string(),
            &RepairContext {
                registry: Some(r),
                ..ctx
            },
        )
    };
    assert!(
        matches!(run(&registry),Err(LockfileError::ResolutionRequired{request:Some(r),..}) if *r == request)
    );
    registry.insert(&request,json!({"name":"child","version":"1.4.0","dist":{"integrity":INTEGRITY,"tarball":"https://registry.example/child/-/child-1.4.0.tgz"}}),"https://registry.example/",false).unwrap();
    let lock = run(&registry).unwrap();
    let result = lock.project().unwrap();
    assert_eq!(
        result["snapshots"]["a@1.0.0"]["dependencies"]["child"],
        "1.4.0"
    );
    assert_eq!(
        result["snapshots"]["z@1.0.0"],
        source["snapshots"]["z@1.0.0"]
    );
}

#[test]
fn an_unusable_parent_does_not_change_the_requested_transitive_release() {
    use locksmith::{RegistryMetadata, RegistryRequest};
    let package = json!({"resolution":{"integrity":INTEGRITY}});
    let mut doc = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"a":{"specifier":"^1","version":"1.0.0"}}}},
        "packages":{"a@1.0.0":package,"z@1.0.0":package},
        "snapshots":{"a@1.0.0":{"dependencies":{"z":"1.0.0"}},"z@1.0.0":{}}});
    let parent = Lockfile::parse(&doc.to_string()).unwrap();
    doc["snapshots"].as_object_mut().unwrap().remove("z@1.0.0");
    let config = WorkspaceConfig::from_pnpm(&json!({"dedupePeerDependents":false})).unwrap();
    let ctx = RepairContext {
        manifests: &BTreeMap::from([(".".into(), json!({"dependencies":{"a":"^1"}}))]),
        configuration: &WorkspaceConfig::default(),
        patches: &BTreeMap::new(),
        parents: &[(&parent, &config)],
        registry: None,
        no_orphans: false,
    };
    let request = RegistryRequest::Manifest {
        name: "z".into(),
        version: "1.0.0".into(),
    };
    let error = repair(&doc.to_string(), &ctx).unwrap_err();
    assert!(
        matches!(&error,LockfileError::ResolutionRequired{request:Some(r),..} if **r==request),
        "{error:?}"
    );
    let mut registry = RegistryMetadata::default();
    publication(&mut registry, ("z", "1.0.0"), json!({}));
    assert_eq!(
        repair(
            &doc.to_string(),
            &RepairContext {
                registry: Some(&registry),
                ..ctx
            }
        )
        .unwrap()
        .project(),
        parent.project()
    );
}
