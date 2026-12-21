use locksmith::{Lockfile, LockfileError, RegistryMetadata, RegistryRequest, WorkspaceConfig};
use serde_json::{Value, json};

#[test]
fn extension_order_and_precedence_match_the_native_read_package_input() {
    let settings = json!({"packageExtensions":{
        "widget":{"dependencies":{"first":"1", "shared":"1", "authored":"3"}},
        "widget@1":{"dependencies":{"second":"2", "shared":"2"}}
    }});
    let raw =
        json!({"name":"widget","version":"1.0.0","dependencies":{"authored":"0","other":"*"}});
    for (version, keys) in [
        (
            "10.33.0",
            ["second", "shared", "first", "authored", "other"],
        ),
        (
            "11.28.6",
            ["second", "shared", "first", "authored", "other"],
        ),
        (
            "12.15.0",
            ["second", "shared", "authored", "first", "other"],
        ),
    ] {
        let config =
            WorkspaceConfig::from_pnpm_version(&settings, &version.parse().unwrap()).unwrap();
        let effective = config.extend_manifest(&raw).unwrap();
        let deps = &effective["dependencies"];
        assert!(
            deps.as_object().unwrap().keys().eq(keys),
            "{version}: {deps}"
        );
        assert_eq!(deps["authored"], "0");
        assert_eq!(deps["shared"], "1");
    }
}

#[test]
fn disjoint_extension_rules_can_be_reordered_without_changing_a_hook_input() {
    let a = json!({"dependencies":{"child":"^1"}});
    let b = json!({"dependencies":{"child":"^2"}});
    let config = |rules| WorkspaceConfig::from_pnpm(&json!({"packageExtensions":rules})).unwrap();
    let left = config(json!({"widget@1":a,"other":a,"widget@2":b}));
    let right = config(json!({"widget@2":b,"widget@1":a,"other":a}));
    for (name, version) in [("widget", "1.0.0"), ("widget", "2.0.0"), ("other", "1.0.0")] {
        let raw = json!({"name":name,"version":version});
        assert_eq!(
            left.extend_manifest(&raw).unwrap().to_string(),
            right.extend_manifest(&raw).unwrap().to_string()
        );
    }
    assert!(left.matches_hook_extensions(&right));
}

#[test]
fn convergence_batches_publication_evidence_and_preserves_only_unchanged_orphans() {
    let config = WorkspaceConfig::from_pnpm(&json!({"pnpmfileChecksum":"effective"})).unwrap();
    let parse = |doc: &serde_json::Value| Lockfile::parse(&doc.to_string()).unwrap();
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let mut doc = json!({"lockfileVersion":"9.0","importers":{".":{}}});
    let installed = parse(&doc);
    for name in ["a", "b"] {
        doc["packages"][format!("{name}@1.0.0")] = json!({"resolution":{"integrity":integrity}});
        doc["snapshots"][format!("{name}@1.0.0")] = json!({});
    }
    let baseline = parse(&doc);
    config
        .verify_converged_publications(&baseline, &baseline, &installed, None)
        .unwrap();

    let request = |name: &str| RegistryRequest::Manifest {
        name: name.into(),
        version: "1.0.0".into(),
    };
    let mut registry = RegistryMetadata::for_pnpmfile();
    let requested = |result: &Lockfile, registry: &RegistryMetadata| {
        let mut requests: Vec<_> = config
            .verify_converged_publications(result, &baseline, &installed, Some(registry))
            .unwrap_err()
            .into_iter()
            .map(|e| match e {
                LockfileError::ResolutionRequired {
                    request: Some(r), ..
                } => *r,
                e => panic!("unexpected error: {e}"),
            })
            .collect();
        requests.sort();
        requests
    };
    let mut changed = doc.clone();
    changed["packages"]["a@1.0.0"]["deprecated"] = json!("deprecated");
    changed["snapshots"]["b@1.0.0"]["optional"] = json!(true);
    changed["packages"]["new@1.0.0"] = json!({"resolution":{"integrity":integrity}});
    assert_eq!(
        requested(&parse(&changed), &registry),
        [request("a"), request("b"), request("new")]
    );
    for name in ["a", "b"] {
        doc["importers"]["."]["dependencies"][name] =
            json!({"specifier":"1.0.0","version":"1.0.0"});
    }
    let reachable = parse(&doc);
    assert_eq!(
        requested(&reachable, &registry),
        [request("a"), request("b")]
    );
    for name in ["a", "b"] {
        registry.insert(&request(name), json!({"name":name,"version":"1.0.0","dist":{
            "integrity":integrity,"tarball":format!("https://example.org/{name}/-/{name}-1.0.0.tgz")
        }}), "https://example.org/", false).unwrap();
    }
    config
        .verify_converged_publications(&reachable, &baseline, &installed, Some(&registry))
        .unwrap();
    doc["packages"]["b@1.0.0"]["resolution"]["integrity"] = json!("sha512-wrong");
    let errors = config
        .verify_converged_publications(&parse(&doc), &baseline, &installed, Some(&registry))
        .unwrap_err();
    assert!(matches!(
        errors.as_slice(),
        [LockfileError::ResolutionRequired { request: None, .. }]
    ));
}

#[test]
fn an_installed_snapshot_witnesses_edges_only_for_the_same_package_record() {
    let config = WorkspaceConfig::from_pnpm(&json!({"pnpmfileChecksum":"active"})).unwrap();
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let mut doc = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{
        "parent":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "packages":{"parent@1.0.0":{"resolution":{"integrity":integrity}}},
        "snapshots":{"parent@1.0.0":{}}});
    let result = Lockfile::parse(&doc.to_string()).unwrap();
    config
        .verify_converged_publications(&result, &result, &result, None)
        .unwrap();
    doc["packages"]["parent@1.0.0"]["resolution"]["integrity"] = json!("sha512-old");
    let installed = Lockfile::parse(&doc.to_string()).unwrap();
    for (dependencies, matches) in [(json!({}), true), (json!({"child":"^1"}), false)] {
        let mut registry = RegistryMetadata::for_pnpmfile();
        registry
            .insert(
                &RegistryRequest::Manifest {
                    name: "parent".into(),
                    version: "1.0.0".into(),
                },
                json!({"name":"parent","version":"1.0.0","dependencies":dependencies,"dist":{
                "integrity":integrity,"tarball":"https://example.org/parent/-/parent-1.0.0.tgz"}}),
                "https://example.org/",
                false,
            )
            .unwrap();
        let checked =
            config.verify_converged_publications(&result, &result, &installed, Some(&registry));
        assert_eq!(checked.is_ok(), matches, "{checked:?}");
    }
}

#[test]
fn convergence_checks_each_installed_peer_instance_against_one_publication() {
    let config = WorkspaceConfig::from_pnpm(&json!({"pnpmfileChecksum":"active"})).unwrap();
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let parse = |doc: &serde_json::Value| Lockfile::parse(&doc.to_string()).unwrap();
    let package = json!({"resolution":{"integrity":integrity}});
    let mut doc = json!({"lockfileVersion":"9.0","packages":{
        "wrapper@1.0.0":package,"consumer@1.0.0":package}});
    doc["packages"]["consumer@1.0.0"]["peerDependencies"] = json!({"host":"*"});
    for (importer, host) in [(".", "1.0.0"), ("other", "2.0.0")] {
        let pin = format!("1.0.0(host@{host})");
        doc["importers"][importer]["dependencies"] = json!({
            "wrapper":{"specifier":"1.0.0","version":pin},"host":{"specifier":host,"version":host}
        });
        doc["packages"][format!("host@{host}")] = package.clone();
        doc["snapshots"][format!("host@{host}")] = json!({});
        doc["snapshots"][format!("consumer@{pin}")] = json!({"dependencies":{"host":host}});
        doc["snapshots"][format!("wrapper@{pin}")] =
            json!({"dependencies":{"consumer":pin},"transitivePeerDependencies":["host"]});
    }
    let installed = parse(&doc);
    let mut peer_result = doc.clone();
    peer_result["packages"]["consumer@1.0.0"]["engines"] = json!({"node":">=18"});
    let mut peer_registry = RegistryMetadata::for_pnpmfile();
    peer_registry.insert(&RegistryRequest::Manifest{name:"consumer".into(),version:"1.0.0".into()},
        json!({"name":"consumer","version":"1.0.0","engines":{"node":">=18"},"peerDependencies":{"host":"*"},
            "dist":{"integrity":integrity,"tarball":"https://example.org/consumer/-/consumer-1.0.0.tgz"}}),
        "https://example.org/",false).unwrap();
    let verify = |value: &serde_json::Value, source: &Lockfile| {
        let result = parse(value);
        config.verify_converged_publications(&result, &result, source, Some(&peer_registry))
    };
    verify(&peer_result, &installed).unwrap();
    let mut no_instance = doc.clone();
    no_instance["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("consumer@1.0.0(host@1.0.0)");
    assert!(verify(&peer_result, &parse(&no_instance)).is_err());
    let mut wrong = peer_result.clone();
    wrong["snapshots"]["consumer@1.0.0(host@1.0.0)"]["dependencies"]["host"] = json!("2.0.0");
    assert!(verify(&wrong, &installed).is_err());
    peer_result["packages"]["consumer@1.0.0"]["peerDependencies"]["host"] = json!("^7");
    assert!(verify(&peer_result, &installed).is_err());
    doc["packages"]["wrapper@1.0.0"]["deprecated"] = json!("old");
    doc["snapshots"]["wrapper@1.0.0(host@2.0.0)"]["optional"] = json!(true);
    let same = parse(&doc);
    config
        .verify_converged_publications(&same, &same, &installed, None)
        .unwrap();
    doc["packages"]["wrapper@1.0.0"]["engines"] = json!({"node":">=18"});
    let result = parse(&doc);
    let request = RegistryRequest::Manifest {
        name: "wrapper".into(),
        version: "1.0.0".into(),
    };
    let mut registry = RegistryMetadata::for_pnpmfile();
    let errors = config
        .verify_converged_publications(&result, &result, &installed, Some(&registry))
        .unwrap_err();
    assert!(matches!(errors.as_slice(),
        [LockfileError::ResolutionRequired { request: Some(r), .. }] if **r == request));
    registry
        .insert(
            &request,
            json!({"name":"wrapper","version":"1.0.0","engines":{"node":">=18"},
        "dependencies":{"consumer":"^1"},"dist":{"integrity":integrity,
        "tarball":"https://example.org/wrapper/-/wrapper-1.0.0.tgz"}}),
            "https://example.org/",
            false,
        )
        .unwrap();
    config
        .verify_converged_publications(&result, &result, &installed, Some(&registry))
        .unwrap();

    // Even a dependency missing from just one of the two installed instances
    // must be checked against the same effective release.
    let broken_instance = "wrapper@1.0.0(host@2.0.0)";
    doc["snapshots"][broken_instance]["dependencies"] = json!({});
    let stale = parse(&doc);
    doc["packages"]["wrapper@1.0.0"]
        .as_object_mut()
        .unwrap()
        .remove("engines");
    let errors = config
        .verify_converged_publications(&stale, &stale, &parse(&doc), Some(&registry))
        .unwrap_err();
    assert!(matches!(
        errors.as_slice(),
        [LockfileError::ResolutionRequired { path, request: None, .. }]
            if path.starts_with(&["snapshots".into(), broken_instance.into()])
    ));
}

#[test]
fn publication_evidence_checks_tarball_locations_and_tag_selections() {
    let config = WorkspaceConfig::from_pnpm(&json!({"pnpmfileChecksum":"active"})).unwrap();
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let base = "https://registry.example";
    let empty = Lockfile::parse(r#"{"lockfileVersion":"9.0","importers":{".":{}}}"#).unwrap();
    let parent_req = RegistryRequest::Manifest {
        name: "parent".into(),
        version: "1.0.0".into(),
    };
    let tag_req = RegistryRequest::Version {
        name: "actual".into(),
        selector: "next".into(),
    };
    for custom in [false, true] {
        let url = if custom {
            "https://cdn.example/artifact.tgz"
        } else {
            "https://registry.example/parent/-/parent-1.0.0.tgz"
        };
        let mut registry = RegistryMetadata::for_pnpmfile();
        registry.insert(&parent_req,json!({"name":"parent","version":"1.0.0","dependencies":{"alias":"npm:actual@next"},"dist":{"integrity":integrity,"tarball":url}}),base,false).unwrap();
        let verify = |registry: &RegistryMetadata, reference: &str, recorded: Option<&str>| {
            let mut doc = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"parent":{"specifier":"1","version":"1.0.0"}}}},
                "packages":{"parent@1.0.0":{"resolution":{"integrity":integrity}}},
                "snapshots":{"parent@1.0.0":{"dependencies":{"alias":reference}}}});
            if let Some(tarball) = recorded {
                doc["packages"]["parent@1.0.0"]["resolution"]["tarball"] = json!(tarball);
            }
            let lock = Lockfile::parse(&doc.to_string()).unwrap();
            config.verify_converged_publications(&lock, &empty, &empty, Some(registry))
        };
        let missing = verify(&registry, "actual@2.0.0", Some(url)).unwrap_err();
        assert!(
            matches!(missing.as_slice(),[LockfileError::ResolutionRequired{request:Some(r),..}] if **r==tag_req)
        );
        registry.insert(&tag_req,json!({"name":"actual","version":"2.0.0","dist":{"integrity":integrity,"tarball":"https://registry.example/actual/-/actual-2.0.0.tgz"}}),base,false).unwrap();
        verify(&registry, "actual@2.0.0", Some(url)).unwrap();
        assert_eq!(verify(&registry, "actual@2.0.0", None).is_ok(), !custom);
        for (pin, recorded) in [
            ("wrong@2.0.0", url),
            ("actual@1.0.0", url),
            ("actual@2.0.0", "https://wrong.example/file"),
        ] {
            assert!(verify(&registry, pin, Some(recorded)).is_err());
        }
    }
}

#[test]
fn an_ordinary_edge_can_supply_its_own_peer_and_wildcard_prerelease() {
    let cfg = WorkspaceConfig::from_pnpm(&json!({"pnpmfileChecksum":"active"})).unwrap();
    let base = "https://registry.example/";
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let original = RegistryRequest::Manifest {
        name: "parent".into(),
        version: "1.0.0".into(),
    };
    let choice = RegistryRequest::Version {
        name: "child".into(),
        selector: "*".into(),
    };
    let empty = Lockfile::parse(r#"{"lockfileVersion":"9.0","importers":{".":{}}}"#).unwrap();
    let mut data = RegistryMetadata::for_pnpmfile();
    data.insert(&original,json!({"name":"parent","version":"1.0.0","dependencies":{"host":"npm:child@*"},
        "peerDependencies":{"host":"*"},"dist":{"integrity":integrity,"tarball":"https://registry.example/parent/-/parent-1.0.0.tgz"}}),base,false).unwrap();
    let verify = |data: &RegistryMetadata, pin: &str| {
        let doc = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"parent":{"specifier":"1","version":"1.0.0"}}}},
            "packages":{"parent@1.0.0":{"resolution":{"integrity":integrity},"peerDependencies":{"host":"*"}}},
            "snapshots":{"parent@1.0.0":{"dependencies":{"host":pin}}}});
        let lock = Lockfile::parse(&doc.to_string()).unwrap();
        cfg.verify_converged_publications(&lock, &empty, &empty, Some(data))
    };
    verify(&data, "child@1.0.0").unwrap();
    assert!(
        matches!(verify(&data,"child@2.0.0-beta.1").unwrap_err().as_slice(),
        [LockfileError::ResolutionRequired{request:Some(r),..}] if **r==choice)
    );
    data.insert(&choice,json!({"name":"child","version":"2.0.0-beta.1","dist":{"integrity":integrity,"tarball":"https://registry.example/child/-/child-2.0.0-beta.1.tgz"}}),base,false).unwrap();
    verify(&data, "child@2.0.0-beta.1").unwrap();
    assert!(verify(&data, "child@2.0.0-beta.2").is_err());
    assert!(verify(&data, "wrong@2.0.0-beta.1").is_err());
}

#[test]
fn an_exact_tarball_edge_needs_both_the_declaration_and_installed_artifact() {
    let config = WorkspaceConfig::from_pnpm(&json!({"pnpmfileChecksum":"active"})).unwrap();
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let declared = "https://example.org/child(1).tgz";
    for url in [declared, "https://example.org/child%281%29.tgz"] {
        let other = "https://example.org/other.tgz";
        let mut registry = RegistryMetadata::for_pnpmfile();
        registry.insert(&RegistryRequest::Manifest{name:"parent".into(),version:"1.0.0".into()},
        json!({"name":"parent","version":"1.0.0","engines":{"node":">=18"},"dependencies":{"child":declared},
            "dist":{"integrity":integrity,"tarball":"https://registry.example/parent/-/parent-1.0.0.tgz"}}),
        "https://registry.example/",false).unwrap();
        let installed = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"parent":{"specifier":"^1","version":"1.0.0"}}}},
            "packages":{"parent@1.0.0":{"resolution":{"integrity":integrity}},
                        format!("child@{url}"):{"resolution":{"tarball":url},"version":"1.0.0"}},
            "snapshots":{"parent@1.0.0":{"dependencies":{"child":url}},format!("child@{url}"):{}}
        });
        let mut result = installed.clone();
        result["packages"]["parent@1.0.0"]["engines"] = json!({"node":">=18"});
        let verify = |result: &Value, installed: &Value| {
            let lock = Lockfile::parse(&result.to_string()).unwrap();
            let installed = Lockfile::parse(&installed.to_string()).unwrap();
            config.verify_converged_publications(&lock, &installed, &installed, Some(&registry))
        };
        verify(&result, &installed).unwrap();
        let mut changed = installed.clone();
        changed["packages"]["parent@1.0.0"]["resolution"]["integrity"] = json!("sha512-other");
        assert!(verify(&result, &changed).is_err());
        changed = installed.clone();
        changed["snapshots"]["parent@1.0.0"]["dependencies"]["child"] = json!(other);
        assert!(verify(&result, &changed).is_err());
        result["snapshots"]["parent@1.0.0"]["dependencies"]["child"] = json!(other);
        assert!(verify(&result, &installed).is_err());
        assert!(verify(&result, &changed).is_err());
        result["snapshots"]["parent@1.0.0"] = json!({});
        assert!(verify(&result, &installed).is_err());
    }
}

#[test]
fn an_unbound_peer_needs_no_installed_snapshot_when_policy_allows_it() {
    let digest = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let empty = Lockfile::parse("lockfileVersion: '9.0'\nimporters: {.: {}}").unwrap();

    let mut raw = json!({"name":"tool","version":"1.0.0","dist":{"integrity":digest,"tarball":"https://example.org/tool/-/tool-1.0.0.tgz"},
        "peerDependencies":{"host":"*"}});
    let mut doc = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"tool":{"specifier":"^1","version":"1.0.0"}}}},
        "packages":{"tool@1.0.0":{"resolution":{"integrity":digest},"peerDependencies":{"host":"*"}}},"snapshots":{"tool@1.0.0":{}}});
    for optional in [false, true] {
        if optional {
            raw["peerDependenciesMeta"] = json!({"host":{"optional":true}});
            doc["packages"]["tool@1.0.0"]["peerDependenciesMeta"] =
                raw["peerDependenciesMeta"].clone();
        }
        let mut registry = RegistryMetadata::for_pnpmfile();
        registry
            .insert(
                &RegistryRequest::Manifest {
                    name: "tool".into(),
                    version: "1.0.0".into(),
                },
                raw.clone(),
                "https://example.org/",
                false,
            )
            .unwrap();
        let result = Lockfile::parse(&doc.to_string()).unwrap();
        for auto_install in [false, true] {
            let config = WorkspaceConfig::from_pnpm(
                &json!({"globalPnpmfile":"policy.cjs", "autoInstallPeers":auto_install}),
            )
            .unwrap();
            assert_eq!(
                config
                    .verify_converged_publications(&result, &result, &empty, Some(&registry))
                    .is_ok(),
                optional || !auto_install
            );

            let unbound = Lockfile::parse(&doc.to_string()).unwrap();
            let mut bound_doc = doc.clone();
            bound_doc["snapshots"]["tool@1.0.0"]["optionalDependencies"] = json!({"host":"1.0.0"});
            let bound = Lockfile::parse(&bound_doc.to_string()).unwrap();
            for (result, installed) in [(&bound, &unbound), (&unbound, &bound)] {
                assert!(
                    config
                        .verify_converged_publications(result, result, installed, Some(&registry))
                        .is_err()
                );
            }
        }
    }
}

#[test]
fn a_hook_processed_manifest_cannot_replace_the_installed_edges_of_a_patched_package() {
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let hash = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let parent = format!("parent@1.0.0(patch_hash={hash})");
    let lock = |child| {
        let doc = json!({
            "lockfileVersion":"9.0",
            "patchedDependencies":{"parent@1.0.0":{"hash":hash,"path":"patches/parent.patch"}},
            "importers":{".":{"dependencies":{"parent":{"specifier":"1.0.0","version":format!("1.0.0(patch_hash={hash})")}}}},
            "packages":{"parent@1.0.0":{"resolution":{"integrity":integrity}},format!("child@{child}"):{"resolution":{"integrity":integrity}}},
            "snapshots":{parent.clone():{"dependencies":{"child":child}},format!("child@{child}"):{}}
        });
        Lockfile::parse(&doc.to_string()).unwrap()
    };
    let (installed, older) = (lock("1.1.0"), lock("1.0.0"));
    let mut registry = RegistryMetadata::for_pnpmfile();
    registry.insert(
        &RegistryRequest::Manifest{name:"parent".into(),version:"1.0.0".into()},
        json!({"name":"parent","version":"1.0.0","dependencies":{"child":"^1"},
               "dist":{"integrity":integrity,"tarball":"https://registry.example/parent/-/parent-1.0.0.tgz"}}),
        "https://registry.example/",false).unwrap();
    let cfg = WorkspaceConfig::default();
    cfg.verify_converged_publications(&installed, &older, &installed, Some(&registry))
        .unwrap();
    let errors = cfg
        .verify_converged_publications(&older, &older, &installed, Some(&registry))
        .unwrap_err();
    assert!(
        matches!(errors.as_slice(), [LockfileError::ResolutionRequired{path,request:None,..}] if path==&["snapshots",&parent])
    );
}
