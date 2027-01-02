use super::{dep, graph, lock};
use locksmith::{Lockfile, LockfileError, merge};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

#[test]
fn workspace_validation_checks_pnpmfile_checksum_with_effective_manifests() {
    // SHA-256 over the two distinct pnpmfile contents.
    let recorded = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let changed = "sha256-LXEWQrcmsEQBYnyp+6wy9chTD7GQPMTbAiWHF5IaSIE=";
    let project = json!({"lockfileVersion": "9.0", "importers": {".": {}}});
    let manifests = BTreeMap::from([(".".into(), json!({}))]);
    for (lock_checksum, configured, matches) in [
        (None, json!({}), true),
        (Some(recorded), json!({"pnpmfileChecksum": recorded}), true),
        (Some(recorded), json!({"pnpmfileChecksum": changed}), false),
        (Some(recorded), json!({}), false),
        (None, json!({"pnpmfileChecksum": recorded}), false),
    ] {
        let mut document = project.clone();
        if let Some(checksum) = lock_checksum {
            document["pnpmfileChecksum"] = json!(checksum);
        }
        let result = lock(document).validate_workspace(
            &manifests,
            &BTreeSet::new(),
            &locksmith::WorkspaceConfig::from_pnpm(&configured).unwrap(),
            &BTreeMap::new(),
            locksmith::ValidateOptions::default(),
            |_| Ok(None),
        );
        if matches {
            result.unwrap();
        } else {
            assert!(matches!(
                result,
                Err(LockfileError::ManifestMismatch { message, .. })
                    if message.contains("pnpmfileChecksum")
            ));
        }
    }
}

#[test]
fn workspace_validation_checks_every_range_in_a_large_manifest() {
    let mut doc = graph(json!({".": {}}), json!({}));
    let mut manifest = json!({});
    for i in 1..=256 {
        let name = format!("dep-{i:03}");
        let specifier = format!("^{i}.0");
        let version = format!("{i}.1.0");
        doc["importers"]["."]["dependencies"][&name] =
            json!({"specifier":specifier,"version":version});
        manifest["dependencies"][&name] = json!(specifier);
        let key = format!("{name}@{version}");
        doc["packages"][&key] = json!({"resolution": {}});
        doc["snapshots"][&key] = json!({});
    }
    // An injected workspace can record a directory resolution rather than a semver pin.
    doc["importers"]["."]["dependencies"]["local"] =
        json!({"specifier":"^1.0","version":"file:packages/local"});
    doc["packages"]["local@file:packages/local"] =
        json!({"resolution":{"type":"directory","directory":"packages/local"}});
    doc["snapshots"]["local@file:packages/local"] = json!({});
    manifest["dependencies"]["local"] = json!("^1.0");
    let validate = |doc| {
        lock(doc).validate_workspace(
            &BTreeMap::from([(".".into(), manifest.clone())]),
            &BTreeSet::new(),
            &locksmith::WorkspaceConfig::default(),
            &BTreeMap::new(),
            Default::default(),
            |_| Ok(None),
        )
    };
    validate(doc.clone()).unwrap();
    // A late invalid pin still has its own range checked.
    doc["importers"]["."]["dependencies"]["dep-256"]["version"] = json!("257.0.0");
    doc["packages"]["dep-256@257.0.0"] = json!({"resolution": {}});
    doc["snapshots"]["dep-256@257.0.0"] = json!({});
    assert!(
        matches!(validate(doc), Err(LockfileError::ManifestMismatch {message,..}) if message.contains("resolution of dep-256 does not satisfy"))
    );
}

#[test]
fn workspace_validation_reports_a_missing_catalog_for_an_override() {
    let error = lock(graph(json!({".":{}}), json!({})))
        .validate_workspace(
            &BTreeMap::from([(".".into(), json!({}))]),
            &BTreeSet::new(),
            &locksmith::WorkspaceConfig::from_pnpm(&json!({"overrides":{"foo":"catalog:missing"}}))
                .unwrap(),
            &BTreeMap::new(),
            Default::default(),
            |_| Ok(None),
        )
        .unwrap_err();
    assert!(
        matches!(error, LockfileError::ResolutionRequired {path, ..} if path == ["overrides","foo"])
    );
}

#[test]
fn patch_hashes_must_be_declared() {
    let mut donor = graph(
        json!({"app":{"dependencies":{"pkg":dep("1.0.0(patch_hash=abc)")}}}),
        json!({"pkg@1.0.0(patch_hash=abc)":{}}),
    );
    assert!(
        lock(donor.clone())
            .validate(locksmith::ValidateOptions::default())
            .is_err()
    );
    for patch in [
        json!("abc"),
        json!({"hash":"abc","path":"patches/pkg.patch"}),
    ] {
        donor["patchedDependencies"] = json!({"pkg@1.0.0":patch});
        lock(donor.clone())
            .validate(locksmith::ValidateOptions::default())
            .unwrap();
    }
}

#[test]
fn a_snapshot_patch_marker_needs_a_hash_and_closing_parenthesis() {
    for reference in [
        "1.0.0(patch_hash=abc",
        "1.0.0(patch_hash=)",
        "1.0.0(patch_hash=abc)(patch_hash=def)",
        "1.0.0(host@1.0.0)(patch_hash=abc)",
    ] {
        let key = format!("pkg@{reference}");
        let mut document = graph(
            json!({".":{"dependencies":{"pkg":dep(reference)}}}),
            json!({key:{}}),
        );
        assert!(
            lock(document.clone())
                .validate(locksmith::ValidateOptions::default())
                .is_err(),
            "{reference}"
        );
        document["patchedDependencies"] = json!({"pkg@1.0.0":"abc"});
        assert!(
            lock(document)
                .validate(locksmith::ValidateOptions::default())
                .is_err(),
            "{reference}"
        );
    }
}

#[test]
fn missing_snapshot_package_or_version_is_an_error() {
    let baseline = graph(
        json!({"app":{"dependencies":{"pkg":dep("1.0.0")}}}),
        json!({"pkg@1.0.0":{}}),
    );
    for (section, key) in [("packages", "pkg@1.0.0"), ("snapshots", "pkg@1.0.0")] {
        let mut broken = baseline.clone();
        broken[section].as_object_mut().unwrap().remove(key);
        assert!(
            lock(broken)
                .validate(locksmith::ValidateOptions::default())
                .is_err()
        );
    }
    let mut broken = baseline;
    broken["importers"]["app"]["dependencies"]["pkg"]["version"] = json!(null);
    assert!(
        lock(broken)
            .validate(locksmith::ValidateOptions::default())
            .is_err()
    );
}

#[test]
fn a_catalog_tarball_uses_its_url_for_identity_and_its_manifest_version_for_the_catalog() {
    let url = "https://registry.example/tool(1).tgz";
    let key = format!("tool@{url}");
    let mut value = graph(
        json!({".":{"dependencies":{"tool":{"specifier":"catalog:", "version":url}}}}),
        json!({&key:{}}),
    );
    value["catalogs"] = json!({"default":{"tool":{"specifier":url,"version":"1.2.3"}}});
    value["packages"][&key] = json!({"resolution":{"tarball":url},"version":"1.2.3"});
    let validate = |doc| lock(doc).validate(locksmith::ValidateOptions::default());
    validate(value.clone()).unwrap();
    let mut redirected = value.clone();
    redirected["catalogs"]["default"]["tool"]["specifier"] =
        json!("https://REGISTRY.example:443/dir/../tool(1).tgz");
    redirected["packages"][&key]["resolution"] = json!({"tarball":"https://cdn.example/content.tgz",
        "integrity":"sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU="});
    validate(redirected.clone()).unwrap();
    for (field, bad) in [
        ("integrity", "sha256-invalid"),
        ("tarball", "file:tool.tgz"),
    ] {
        let mut invalid = redirected.clone();
        invalid["packages"][&key]["resolution"][field] = json!(bad);
        assert!(validate(invalid).is_err(), "{field}");
    }

    // Aliased tarball URL recorded as `real-package@URL` in the importer and packages section.
    let alias_url = "https://registry.example/real-package(1).tgz";
    let alias_key = format!("real-package@{alias_url}");
    let mut aliased = graph(
        json!({".":{"dependencies":{"alias":{"specifier":"catalog:", "version":&alias_key}}}}),
        json!({&alias_key:{}}),
    );
    aliased["catalogs"] = json!({"default":{"alias":{"specifier":alias_url,"version":"1.2.3"}}});
    aliased["packages"][&alias_key] = json!({"resolution":{"tarball":alias_url},"version":"1.2.3"});
    validate(aliased).unwrap();

    // Tarball URL ending with `)` in pnpm 10's exact lockfile shape:
    // `packages` strips the trailing `(1)` while `snapshots` and `resolution.tarball` keep it.
    let paren_url = "https://registry.example/tool.tgz?build=(1)";
    let paren_doc = json!({
        "lockfileVersion": "9.0",
        "catalogs": {
            "default": {
                "tool": {"specifier": paren_url, "version": "1.2.3"}
            }
        },
        "importers": {
            ".": {
                "dependencies": {
                    "tool": {"specifier": "catalog:", "version": paren_url}
                }
            }
        },
        "packages": {
            "tool@https://registry.example/tool.tgz?build=": {
                "resolution": {"tarball": paren_url},
                "version": "1.2.3"
            }
        },
        "snapshots": {
            format!("tool@{paren_url}"): {}
        }
    });
    validate(paren_doc.clone()).unwrap();
    let mut shadow = paren_doc;
    let normalized = "tool@https://registry.example/tool.tgz?build=";
    shadow["packages"][format!("tool@{paren_url}")] = shadow["packages"][normalized].clone();
    shadow["packages"][normalized]["version"] = json!("9.9.9");
    assert!(validate(shadow).is_err());

    // The catalog URL ends with a literal peer-shaped group. Only groups
    // appended after the complete declared URL identify peer instances.
    let literal = "https://registry.example/tool.tgz?build=(peer@2.0.0)";
    for suffix in [
        "",
        "(host@3.0.0)",
        "(host@3.0.0)(peer@4.0.0)",
        // pnpm can also record the first 16 bytes of SHA-256 of the peer ID.
        "(2086f52767ffbcec3f6ff1e7d8709a05)",
    ] {
        let reference = format!("@scope/tool@{literal}{suffix}");
        let mut doc = graph(
            json!({".":{"dependencies":{"alias":{"specifier":"catalog:","version":reference}}}}),
            json!({&reference:{}}),
        );
        doc["catalogs"] = json!({"default":{"alias":{"specifier":literal,"version":"1.2.3"}}});
        doc["packages"]["@scope/tool@https://registry.example/tool.tgz?build="] =
            json!({"resolution":{"tarball":literal},"version":"1.2.3"});
        validate(doc.clone()).unwrap();
        doc["catalogs"]["default"]["alias"]["specifier"] =
            json!("https://registry.example/tool.tgz?build=(other@2.0.0)");
        assert!(validate(doc).is_err());
    }

    // Percent-encoded parentheses in the importer pin and packages key also validate.
    let encoded_url = "https://registry.example/tool.tgz?build=%281%29";
    let encoded_key = format!("tool@{encoded_url}");
    let encoded_doc = json!({
        "lockfileVersion": "9.0",
        "catalogs": {
            "default": {
                "tool": {"specifier": paren_url, "version": "1.2.3"}
            }
        },
        "importers": {
            ".": {
                "dependencies": {
                    "tool": {"specifier": "catalog:", "version": encoded_url}
                }
            }
        },
        "packages": {
            &encoded_key: {
                "resolution": {"tarball": paren_url},
                "version": "1.2.3"
            }
        },
        "snapshots": {
            &encoded_key: {}
        }
    });
    validate(encoded_doc).unwrap();

    let mut wrong_release = value.clone();
    wrong_release["catalogs"]["default"]["tool"]["version"] = json!("1.2.4");
    assert!(validate(wrong_release).is_err());
    value["catalogs"]["default"]["tool"]["specifier"] = json!("https://registry.example/other.tgz");
    assert!(validate(value).is_err());
}

#[test]
fn catalogs_support_scoped_npm_aliases() {
    let mut value = graph(
        json!({"app":{"dependencies":{"compiler":{"specifier":"catalog:tools","version":"@scope/compiler@6.0.2"}}}}),
        json!({"@scope/compiler@6.0.2":{}}),
    );
    value["catalogs"] =
        json!({"tools":{"compiler":{"specifier":"npm:@scope/compiler@^6.0.0","version":"6.0.2"}}});
    lock(value)
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
}

#[test]
fn inspecting_peer_variants_preserves_legitimate_distinct_instances() {
    let value = graph(
        json!({"app":{"dependencies":{"ui":dep("1.0.0(peer@1.0.0)"),"plugin":dep("1.0.0")}}}),
        json!({
            "ui@1.0.0(peer@1.0.0)":{},"ui@1.0.0(peer@2.0.0)":{},
            "plugin@1.0.0":{"dependencies":{"ui":"1.0.0(peer@2.0.0)"}}
        }),
    );
    let lockfile = lock(value);
    lockfile
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    let closure = lockfile.dependency_closure("app").unwrap();
    assert_eq!(closure.variants()["ui@1.0.0"].len(), 2);
    assert_eq!(closure.snapshots.len(), 3);
    assert!(lockfile.dependency_closure("missing").is_err());
}

#[test]
fn a_patch_for_another_package_does_not_authorize_the_hash() {
    let mut value = graph(
        json!({"app":{"dependencies":{"pkg":dep("1.0.0(patch_hash=abc)")}}}),
        json!({"pkg@1.0.0(patch_hash=abc)":{}}),
    );
    value["patchedDependencies"] =
        json!({"another@1.0.0":{"hash":"abc","path":"patches/another.patch"}});
    assert!(
        lock(value)
            .validate(locksmith::ValidateOptions::default())
            .is_err()
    );
}

#[test]
fn aliases_peers_optional_dependencies_cycles_and_files_are_traversed() {
    let mut value = graph(
        json!({"app":{"dependencies":{"alias":dep("real@1.0.0(peer@2.0.0)"),"local":dep("file:../local")}}}),
        json!({
            "real@1.0.0(peer@2.0.0)":{"dependencies":{"peer":"2.0.0"},"optionalDependencies":{"optional":"1.0.0"}},
            "peer@2.0.0":{"dependencies":{"real":"1.0.0(peer@2.0.0)"}},
            "optional@1.0.0":{},"local@file:../local":{}
        }),
    );
    value["packages"]["local@file:../local"]["resolution"] =
        json!({"type":"directory","directory":"../local"});
    let donor = lock(value);
    let closure = donor.dependency_closure("app").unwrap();
    assert_eq!(closure.snapshots.len(), 4);
    donor
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
}

#[test]
fn a_read_package_hook_controls_platform_evidence_for_an_optional_release() {
    use locksmith::{
        ConvergeOptions, ManifestChange, RegistryMetadata, RegistryRequest, RepairContext,
        RepairInput, WorkspaceConfig, converge,
    };
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"pnpmfileChecksum":"active","supportedArchitectures":{"resolve":["linux-x64"]}}),
        &"12.30.1".parse().unwrap(),
    )
    .unwrap();
    let raw = json!({
        "lockfileVersion":"9.0",
        "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false,"resolvePlatforms":["linux-x64"]},
        "pnpmfileChecksum":"active","importers":{".":{}}
    }).to_string();
    let lock = Lockfile::parse(&raw).unwrap();
    let input = RepairInput::parse(&raw).unwrap();
    let manifest = json!({"optionalDependencies":{"addon":"^1"}});
    let manifests = BTreeMap::from([(".".into(), manifest.clone())]);
    let patch_files = BTreeMap::new();
    let request = RegistryRequest::Version {
        name: "addon".into(),
        selector: "^1".into(),
    };
    let original = json!({"name":"addon","version":"1.2.3","os":["win32"],"dist":{
        "integrity":"sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=",
        "tarball":"https://example.org/addon/-/addon-1.2.3.tgz"}});
    for (processed, os) in [(false, "win32"), (true, "win32"), (true, "linux")] {
        let mut registry = if processed {
            RegistryMetadata::for_pnpmfile()
        } else {
            RegistryMetadata::default()
        };
        let mut release = original.clone();
        release["os"] = json!([os]);
        registry
            .insert(&request, release, "https://example.org/", false)
            .unwrap();
        if processed {
            registry.record_original(original.clone()).unwrap();
        }
        let repaired = input.apply_effective(&RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &patch_files,
            parents: &[],
            registry: Some(&registry),
            no_orphans: false,
        });
        if !processed {
            assert!(matches!(
                repaired,
                Err(LockfileError::ResolutionRequired { request: None, .. })
            ));
        } else {
            let repaired = repaired.unwrap();
            let dependency =
                &repaired.project().unwrap()["importers"]["."]["optionalDependencies"]["addon"];
            assert_eq!(dependency.get("version").is_some(), os == "linux");
        }
        let result = converge(
            &lock,
            &lock,
            &[ManifestChange {
                importer: ".",
                before: Some(&json!({})),
                after: Some(&manifest),
            }],
            ConvergeOptions {
                configuration: Some(&config),
                registry: Some(&registry),
                ..Default::default()
            },
        );
        assert_eq!(result.is_ok(), processed && os == "win32");
    }
}

#[test]
fn a_local_optional_link_is_independent_of_the_published_packages_platforms() {
    use locksmith::{
        ConvergeOptions, ManifestChange, MergeContext, MergeTarget, RegistryMetadata,
        RegistryRequest, RepairContext, WorkspaceConfig, converge, repair,
    };
    let before = json!({"name":"app","private":true});
    let after = json!({"name":"app","private":true,"optionalDependencies":{"lib":"^1"}});
    let lib = json!({"name":"lib","version":"1.0.0"});
    let manifests = BTreeMap::from([
        (".".into(), json!({})),
        ("app".into(), after.clone()),
        ("lib".into(), lib.clone()),
    ]);
    let mut published = RegistryMetadata::default();
    published
        .insert(
            &RegistryRequest::Version {
                name: "lib".into(),
                selector: "^1".into(),
            },
            json!({"name":"lib","version":"1.0.0","os":["win32"],"dist":{
            "integrity":"sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=",
            "tarball":"https://example.org/lib/-/lib-1.0.0.tgz"}}),
            "https://example.org/",
            false,
        )
        .unwrap();
    for (exclude, pinned) in [(false, false), (true, false), (true, true)] {
        let config = WorkspaceConfig::from_pnpm_version(
            &json!({
                "linkWorkspacePackages":true,"excludeLinksFromLockfile":exclude,
                "supportedArchitectures":{"resolve":["linux-x64"]}
            }),
            &"12.30.1".parse().unwrap(),
        )
        .unwrap();
        let mut doc = json!({"lockfileVersion":"9.0","settings":{
            "autoInstallPeers":true,"excludeLinksFromLockfile":exclude,"resolvePlatforms":["linux-x64"]
        },"importers":{".":{},"app":{},"lib":{}}});
        if pinned {
            // An already pinned registry version can outrank the local
            // member even when new links would be omitted.
            doc["importers"]["app"]["optionalDependencies"] =
                json!({"lib":{"specifier":"^1","version":"1.1.0"}});
            doc["packages"] = json!({"lib@1.1.0":{"resolution":{"integrity":"sha512-registered"}}});
            doc["snapshots"] = json!({"lib@1.1.0":{"optional":true}});
        }
        let text = doc.to_string();
        let baseline = Lockfile::parse(&text).unwrap();
        if !exclude {
            doc["importers"]["app"]["optionalDependencies"] =
                json!({"lib":{"specifier":"^1","version":"link:../lib"}});
        }
        let installed = lock(doc);
        let changes = [
            ManifestChange {
                importer: "app",
                before: Some(if pinned { &after } else { &before }),
                after: Some(&after),
            },
            ManifestChange {
                importer: "lib",
                before: Some(&lib),
                after: Some(&lib),
            },
        ];
        if exclude && !pinned {
            let unknown = json!({"name":"app","private":true,"optionalDependencies":{"lib":"catalog:missing"}});
            let mut missing = changes;
            missing[0].after = Some(&unknown);
            assert!(
                converge(
                    &baseline,
                    &baseline,
                    &missing,
                    ConvergeOptions {
                        configuration: Some(&config),
                        ..Default::default()
                    }
                )
                .is_err()
            );
        }
        for registry in [None, Some(&published)] {
            let options = ConvergeOptions {
                configuration: Some(&config),
                registry,
                ..Default::default()
            };
            let resolved = converge(&baseline, &installed, &changes, options).unwrap();
            if !exclude {
                assert!(converge(&baseline, &baseline, &changes, options).is_err());
            }
            let fixed = repair(
                &text,
                &RepairContext {
                    manifests: &manifests,
                    configuration: &config,
                    patches: &BTreeMap::new(),
                    parents: &[],
                    registry,
                    no_orphans: false,
                },
            )
            .unwrap();
            let merged = merge(
                &baseline,
                &baseline,
                &baseline,
                Some(&MergeContext {
                    target: MergeTarget::Ours,
                    manifests: &manifests,
                    configurations: [&config; 3],
                    configuration: &config,
                    patches: &BTreeMap::new(),
                    registry,
                }),
            )
            .unwrap();
            for output in [resolved, fixed, merged] {
                assert_eq!(
                    output.project().unwrap()["importers"]["app"],
                    installed.project().unwrap()["importers"]["app"],
                    "exclude={exclude}"
                );
            }
        }
    }
}

#[test]
fn a_new_optional_tag_needs_a_selected_release_before_omitting_a_workspace_link() {
    use locksmith::{
        ConvergeOptions, ManifestChange, MergeContext, MergeTarget, RegistryMetadata,
        RegistryRequest, RepairContext, WorkspaceConfig, converge, repair,
    };
    let app = json!({"name":"app"});
    let files = BTreeMap::new();
    for exclude in [false, true] {
        // An older transitive release may satisfy ^1 but cannot displace
        // the direct selection that outranks the workspace member.
        let text = json!({"lockfileVersion":"9.0","settings":{
            "autoInstallPeers":true,"excludeLinksFromLockfile":exclude,"resolvePlatforms":["linux-x64"]
        },"importers":{".":{"dependencies":{"parent":{"specifier":"1.0.0","version":"1.0.0"}}},"app":{},"lib":{}},
          "packages":{"parent@1.0.0":{"resolution":{"integrity":"parent"}},"lib@1.0.0":{"resolution":{"integrity":"lib"}}},
          "snapshots":{"parent@1.0.0":{"dependencies":{"lib":"1.0.0"}},"lib@1.0.0":{}}
        }).to_string();
        let input = Lockfile::parse(&text).unwrap();
        for (spec, local, prefer, selected) in [
            ("latest", Some("1.0.0"), false, "1.1.0"),
            ("^1", Some("1.0.1"), false, "1.1.0"),
            ("*", None, true, "link:../lib"),
            ("x", Some("1.0.0-beta.1"), true, "link:../lib"),
            ("catalog:", Some("1.0.0"), false, "1.1.0"),
            ("catalog:", Some("1.2.0"), false, "link:../lib"),
            ("npm:lib@preview", Some("1.2.0"), false, "link:../lib"),
            ("preview", Some("1.2.0"), false, "link:../lib"),
            ("latest", Some("1.0.0"), true, "link:../lib"),
        ] {
            let mut settings = json!({"linkWorkspacePackages":true, "preferWorkspacePackages":prefer,
                "excludeLinksFromLockfile":exclude,"supportedArchitectures":{"resolve":["linux-x64"]}});
            if spec == "catalog:" {
                settings["catalog"] = json!({"lib":"preview"});
            }
            let name = if spec.starts_with("npm:") {
                "alias"
            } else {
                "lib"
            };
            let config =
                WorkspaceConfig::from_pnpm_version(&settings, &"12.30.1".parse().unwrap()).unwrap();
            let after = json!({"name":"app","optionalDependencies":{name:spec}});
            let mut lib = json!({"name":"lib"});
            if let Some(version) = local {
                lib["version"] = json!(version);
            }
            let manifests = BTreeMap::from([
                (".".into(), json!({"dependencies":{"parent":"1.0.0"}})),
                ("app".into(), after.clone()),
                ("lib".into(), lib.clone()),
            ]);
            let changes = [
                ManifestChange {
                    importer: "app",
                    before: Some(&app),
                    after: Some(&after),
                },
                ManifestChange {
                    importer: "lib",
                    before: Some(&lib),
                    after: Some(&lib),
                },
            ];
            let request = RegistryRequest::Version {
                name: "lib".into(),
                selector: match spec {
                    "catalog:" | "npm:lib@preview" => "preview",
                    _ => spec,
                }
                .into(),
            };
            let mut published = RegistryMetadata::default();
            published
                .insert(
                    &request,
                    json!({"name":"lib","version":"1.1.0","os":["linux"],"dist":{
                        "integrity":"sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=",
                        "tarball":"https://example.org/lib/-/lib-1.1.0.tgz"}}),
                    "https://example.org/",
                    false,
                )
                .unwrap();
            let reconcile = |seed: &Lockfile, registry| {
                [
                    repair(
                        &seed.to_yaml(Default::default()).unwrap(),
                        &RepairContext {
                            manifests: &manifests,
                            configuration: &config,
                            patches: &files,
                            parents: &[],
                            registry,
                            no_orphans: false,
                        },
                    ),
                    merge(
                        seed,
                        seed,
                        seed,
                        Some(&MergeContext {
                            target: MergeTarget::Ours,
                            manifests: &manifests,
                            configurations: [&config; 3],
                            configuration: &config,
                            patches: &files,
                            registry,
                        }),
                    ),
                ]
            };
            let converge_empty = |registry| {
                converge(
                    &input,
                    &input,
                    &changes,
                    ConvergeOptions {
                        configuration: Some(&config),
                        registry,
                        ..Default::default()
                    },
                )
            };
            if spec == "latest" && !prefer {
                for result in reconcile(&input, None)
                    .into_iter()
                    .chain([converge_empty(None)])
                {
                    assert!(
                        matches!(result, Err(LockfileError::ResolutionRequired {request:Some(wanted),..}) if *wanted == request)
                    );
                }
            }
            if matches!(spec, "*" | "x") {
                for result in reconcile(&input, None) {
                    let linked = result.unwrap();
                    let pin = &linked.project().unwrap()["importers"]["app"]["optionalDependencies"]
                        ["lib"]["version"];
                    assert_eq!(pin.as_str(), (!exclude).then_some(selected));
                }
            }
            if spec == "^1" {
                // A stale local link, old release or incomplete pin cannot
                // suppress the release selected for the new declaration.
                for prior in [
                    json!({"specifier":"^0.9","version":"0.9.0"}),
                    json!({"specifier":"^0.9","version":"link:../lib"}),
                    json!({"specifier":"^0.9"}),
                ] {
                    let mut stale = input.project().unwrap().clone();
                    if prior["version"] == "0.9.0" {
                        stale["packages"]["lib@0.9.0"] = json!({"resolution":{"integrity":"old"}});
                        stale["snapshots"]["lib@0.9.0"] = json!({"optional":true});
                    }
                    stale["importers"]["app"]["optionalDependencies"]["lib"] = prior;
                    for outcome in reconcile(&lock(stale), Some(&published)) {
                        assert_eq!(
                            outcome.unwrap().project().unwrap()["importers"]["app"]["optionalDependencies"]
                                ["lib"]["version"],
                            selected
                        );
                    }
                }
            }
            let omit = exclude && selected.starts_with("link:");
            let converged = converge_empty(Some(&published));
            if omit {
                assert_eq!(converged.unwrap().project(), input.project());
            } else {
                assert!(matches!(
                    converged,
                    Err(LockfileError::ManifestMismatch { .. })
                ));
            }
            for result in reconcile(&input, Some(&published)) {
                let lock = result.unwrap();
                let doc = lock.project().unwrap();
                if !selected.starts_with("link:") {
                    assert_eq!(
                        doc["snapshots"][format!("lib@{selected}")]["optional"],
                        true
                    );
                }
                if spec == "catalog:" && !omit {
                    let header = &doc["catalogs"]["default"]["lib"]["version"];
                    if selected.starts_with("link:") {
                        assert_eq!(header, &settings["catalog"]["lib"]);
                    } else {
                        assert_eq!(header, selected);
                    }
                }
                for repeated in reconcile(&lock, Some(&published)) {
                    assert!(
                        repeated.unwrap().documents_equal(&lock),
                        "{spec} {local:?} {prefer} {exclude}"
                    );
                }
                let dep = &doc["importers"]["app"]["optionalDependencies"][name];
                assert_eq!(
                    dep["version"].as_str(),
                    (!omit).then_some(selected),
                    "{spec} {local:?} {prefer} {exclude}"
                );
            }
        }
    }
}

#[test]
fn adding_a_registry_optional_keeps_an_uncached_local_catalog_pin() {
    use locksmith::{RegistryMetadata, RegistryRequest, RepairContext, WorkspaceConfig, repair};

    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"linkWorkspacePackages":true,"supportedArchitectures":{"resolve":["linux-x64"]},
            "catalog":{"sdk":"^1","other":"^1"}}),
        &"12.30.1".parse().unwrap(),
    )
    .unwrap();
    let original = json!({"lockfileVersion":"9.0","settings":{
        "resolvePlatforms":["linux-x64"],"autoInstallPeers":true,"excludeLinksFromLockfile":false},
        "catalogs":{"default":{"other":{"specifier":"^1","version":"1.0.0"}}},
        "importers":{".":{"dependencies":{"sdk":{"specifier":"catalog:","version":"link:sdk"}}},"sdk":{}}
    });
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"dependencies":{"sdk":"catalog:"},"optionalDependencies":{"addon":"latest"}}),
        ),
        ("sdk".into(), json!({"name":"sdk","version":"1.0.0"})),
    ]);
    let mut registry = RegistryMetadata::default();
    registry
        .insert(
            &RegistryRequest::Version {
                name: "addon".into(),
                selector: "latest".into(),
            },
            json!({"name":"addon","version":"1.2.0","os":["linux"],"dist":{
            "integrity":"sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=",
            "tarball":"https://example.org/addon/-/addon-1.2.0.tgz"}}),
            "https://example.org/",
            false,
        )
        .unwrap();
    let ctx = RepairContext {
        manifests: &manifests,
        configuration: &config,
        patches: &BTreeMap::new(),
        parents: &[],
        registry: Some(&registry),
        no_orphans: false,
    };
    let output = repair(&original.to_string(), &ctx).unwrap();
    let doc = output.project().unwrap();
    assert_eq!(doc["catalogs"], original["catalogs"]);
    assert_eq!(
        doc["importers"]["."]["dependencies"],
        original["importers"]["."]["dependencies"]
    );
    assert_eq!(
        doc["importers"]["."]["optionalDependencies"]["addon"]["version"],
        "1.2.0"
    );
    assert_eq!(doc["snapshots"]["addon@1.2.0"]["optional"], true);
    assert!(
        repair(&output.to_yaml(Default::default()).unwrap(), &ctx)
            .unwrap()
            .documents_equal(&output)
    );
}

#[test]
fn an_existing_importer_cannot_hide_new_or_changed_optionals_behind_resolve_platforms() {
    use locksmith::{
        ConvergeOptions, ManifestChange, MergeContext, MergeTarget, RegistryMetadata,
        RegistryRequest, RepairContext, WorkspaceConfig, converge, repair,
    };
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"supportedArchitectures":{"resolve":["linux-x64","darwin-arm64"]}}),
        &"12.30.1".parse().unwrap(),
    )
    .unwrap();
    let text = json!({"lockfileVersion":"9.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false,
        "resolvePlatforms":["darwin-arm64","linux-x64"]},"importers":{".":{}}}).to_string();
    let input = Lockfile::parse(&text).unwrap();
    let manifest = json!({"optionalDependencies":{"addon":"^2"}});
    let selection = |os| {
        let mut registry = RegistryMetadata::default();
        registry
            .insert(
                &RegistryRequest::Version {
                    name: "addon".into(),
                    selector: "^2".into(),
                },
                json!({"name":"addon","version":"2.0.0","os":os,"dist":{
                "integrity":"sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=",
                "tarball":"https://example.org/addon/-/addon-2.0.0.tgz"}}),
                "https://example.org/",
                false,
            )
            .unwrap();
        registry
    };
    let supported = selection(json!(["linux"]));
    let excluded = selection(json!(["win32"]));
    let reconcile = |registry| {
        let manifests = BTreeMap::from([(".".into(), manifest.clone())]);
        let patches = BTreeMap::new();
        [
            repair(
                &text,
                &RepairContext {
                    manifests: &manifests,
                    configuration: &config,
                    patches: &patches,
                    parents: &[],
                    registry,
                    no_orphans: false,
                },
            ),
            merge(
                &input,
                &input,
                &input,
                Some(&MergeContext {
                    target: MergeTarget::Ours,
                    manifests: &manifests,
                    configurations: [&config; 3],
                    configuration: &config,
                    patches: &patches,
                    registry,
                }),
            ),
        ]
    };
    for outcome in reconcile(None) {
        assert!(
            matches!(outcome,Err(LockfileError::ResolutionRequired {request:Some(request),..})
            if *request == RegistryRequest::Version{name:"addon".into(),selector:"^2".into()})
        );
    }
    for outcome in reconcile(Some(&supported)) {
        assert_eq!(
            outcome.unwrap().project().unwrap()["importers"]["."]["optionalDependencies"]["addon"]
                ["version"],
            "2.0.0"
        );
    }
    for outcome in reconcile(Some(&excluded)) {
        assert_eq!(
            outcome.unwrap().project().unwrap()["importers"],
            input.project().unwrap()["importers"]
        );
    }
    let check = |before: &serde_json::Value, registry| {
        converge(
            &input,
            &input,
            &[ManifestChange {
                importer: ".",
                before: Some(before),
                after: Some(&manifest),
            }],
            ConvergeOptions {
                configuration: Some(&config),
                registry,
                ..Default::default()
            },
        )
    };
    for before in [json!({}), json!({"optionalDependencies":{"addon":"^1"}})] {
        assert!(check(&before, None).is_err());
        assert!(check(&before, Some(&supported)).is_err());
        check(&before, Some(&excluded)).unwrap();
    }
    check(&manifest, None).unwrap();
    assert!(matches!(
        check(&json!({"optionalDependencies":42}), None),
        Err(LockfileError::InvalidManifest(_))
    ));
}

#[test]
fn repair_and_merge_preserve_a_platform_omission_but_keep_an_installed_optional() {
    use locksmith::{MergeContext, MergeTarget, RepairContext, WorkspaceConfig, repair};
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"supportedArchitectures":{"resolve":["darwin-arm64","linux-x64-musl"]}}),
        &"12.30.1".parse().unwrap(),
    )
    .unwrap();
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"optionalDependencies":{"skipped":"^1","installed":"^1"}}),
    )]);
    let patches = BTreeMap::new();
    let mut registry = locksmith::RegistryMetadata::default();
    registry
        .insert(
            &locksmith::RegistryRequest::Version {
                name: "skipped".into(),
                selector: "^1".into(),
            },
            json!({"name":"skipped","version":"1.0.0","cpu":["!arm64"],"libc":["glibc"],"dist":{
            "integrity":"sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=",
            "tarball":"https://example.org/skipped/-/skipped-1.0.0.tgz"}}),
            "https://example.org/",
            false,
        )
        .unwrap();
    let text=json!({"lockfileVersion":"9.0",
        "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false,"resolvePlatforms":["darwin-arm64","linux-x64-musl"]},
        "importers":{".":{"optionalDependencies":{"installed":{"specifier":"^1","version":"1.0.0"}}}},
        "packages":{"installed@1.0.0":{"resolution":{"integrity":"sha512-present"}}},
        "snapshots":{"installed@1.0.0":{"optional":true}}
    }).to_string();
    let input = Lockfile::parse(&text).unwrap();
    let same = &manifests["."];
    let changed = locksmith::ManifestChange {
        importer: ".",
        before: Some(same),
        after: Some(same),
    };
    let options = locksmith::ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };
    locksmith::converge(&input, &input, &[changed], options).unwrap();
    let empty = json!({});
    let removed = locksmith::ManifestChange {
        importer: ".",
        before: Some(same),
        after: Some(&empty),
    };
    let mut no_pins = input.project().unwrap().clone();
    no_pins["importers"]["."] = json!({});
    locksmith::converge(&input, &lock(no_pins), &[removed], options).unwrap();
    let fixed = repair(
        &text,
        &RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &patches,
            parents: &[],
            registry: Some(&registry),
            no_orphans: false,
        },
    )
    .unwrap();
    assert_eq!(fixed.project(), input.project());
    let merged = merge(
        &input,
        &input,
        &input,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&config; 3],
            configuration: &config,
            patches: &patches,
            registry: Some(&registry),
        }),
    )
    .unwrap();
    assert_eq!(
        merged.project().unwrap()["importers"],
        input.project().unwrap()["importers"]
    );

    // No input has resolved this new project for those platforms.
    let mut added = manifests;
    added.insert(
        "new".into(),
        json!({"optionalDependencies":{"unresolved":"1.0.0"}}),
    );
    let result = repair(
        &text,
        &RepairContext {
            manifests: &added,
            configuration: &config,
            patches: &patches,
            parents: &[],
            registry: Some(&registry),
            no_orphans: false,
        },
    );
    assert!(
        matches!(result,Err(LockfileError::ResolutionRequired{path,..})
        if path == ["importers","new","optionalDependencies","unresolved"])
    );
}

#[test]
fn only_matching_resolution_platforms_can_explain_an_omitted_project_optional() {
    let validate = |settings: serde_json::Value, platforms: serde_json::Value, manifest| {
        let config = locksmith::WorkspaceConfig::from_pnpm_version(
            &json!({"supportedArchitectures":settings}),
            &"12.30.1".parse().unwrap(),
        )?;
        let mut doc = json!({"lockfileVersion":"9.0","importers":{".":{}}});
        if !platforms.is_null() {
            doc["settings"] = json!({"resolvePlatforms":platforms});
        }
        lock(doc).validate_workspace(
            &BTreeMap::from([(".".into(), manifest)]),
            &BTreeSet::new(),
            &config,
            &BTreeMap::new(),
            Default::default(),
            |_| Ok(None),
        )
    };
    let optional = json!({"optionalDependencies":{"addon":"^1"}});
    let targets = json!({"resolve":["linux-x64","darwin-arm64","linux-x64"],"fetch":["linux-x64"]});
    let recorded = json!(["darwin-arm64", "linux-x64"]);
    validate(targets.clone(), recorded.clone(), optional.clone()).unwrap();
    assert!(
        validate(
            targets.clone(),
            recorded.clone(),
            json!({"dependencies":{"addon":"^1"}})
        )
        .is_err()
    );
    assert!(validate(targets, json!(["linux-x64"]), optional.clone()).is_err());
    assert!(validate(json!({}), recorded, optional.clone()).is_err());
    assert!(
        validate(
            json!({"fetch":["linux-x64"]}),
            json!(null),
            optional.clone()
        )
        .is_err()
    );
    for bad in [
        json!([]),
        json!(["all"]),
        json!(["-apple-darwin"]),
        json!(["-unknown-linux-gnu"]),
        json!(["-pc-windows-msvc"]),
        json!(["linux--musl"]),
        json!(["linux-amd64-gnu--napi8"]),
        json!(["linux-amd64-gnu-"]),
        json!(["linux-x64-gnu-musl-napi8"]),
        json!(["linux-x64-musllinux_1_1-gnu"]),
        json!(["linux-x64-napi8-musl"]),
        json!(["linux-x64-node115-musllinux_1_1"]),
        json!(["linux-x64-napi8-manylinux_2_28"]),
        json!(["linux-x64-musl-napi8-musl"]),
        json!(["darwin-arm64-gnu-napi8"]),
    ] {
        assert!(matches!(
            validate(json!({"resolve":bad}), json!(null), optional.clone()),
            Err(LockfileError::InvalidDocument(_))
        ));
    }
    for (target, tag) in [
        ("linux-x86_64", "linux-x64"),
        ("linux-amd64-glibc", "linux-x64"),
        ("linux-amd64-gnu-napi8", "linux-x64-napi8"),
        ("linux-amd64-napi8-glibc", "linux-x64-napi8"),
        (
            "linux-x64-glibc-gnu-manylinux_2_28-node115",
            "linux-x64-manylinux_2_28-node115",
        ),
        ("linux-amd64-musl-napi8", "linux-x64-musl-napi8"),
        (
            "linux-amd64-musllinux_1_1-napi8",
            "linux-x64-musllinux_1_1-napi8",
        ),
        ("linux-x86", "linux-ia32"),
        ("darwin-aarch64", "darwin-arm64"),
        ("aarch64-unknown-linux-musl", "linux-arm64-musl"),
        ("x86_64-unknown-linux-gnu", "linux-x64"),
        ("arm64-apple-darwin", "darwin-arm64"),
        ("x86_64-pc-windows-msvc", "win32-x64"),
    ] {
        validate(json!({"resolve":[target]}), json!([tag]), optional.clone()).unwrap();
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
    validate(
        json!({"resolve":["current"]}),
        json!(["linux-x64"]),
        optional,
    )
    .unwrap();
}

#[test]
fn unused_patch_pruning_is_versioned_and_keeps_the_patch_path() {
    for patches in [
        json!({"rules":{"lib@1":"lib.patch"}, "unused":"prune"}),
        json!({"lib@1":{"path":"lib.patch","unused":"prune"}}),
    ] {
        let raw = json!({"patchedDependencies":patches});
        let settings =
            |v: &str| locksmith::WorkspaceConfig::from_pnpm_version(&raw, &v.parse().unwrap());
        assert!(settings("12.30.1").is_err());
        for config in [
            settings("12.31.0"),
            locksmith::WorkspaceConfig::from_pnpm(&raw),
        ] {
            assert_eq!(config.unwrap().patches.unwrap()["lib@1"], "lib.patch");
        }
    }
    let flat = json!({"patchedDependencies":{"unused":"prune"}});
    let config =
        locksmith::WorkspaceConfig::from_pnpm_version(&flat, &"12.30.1".parse().unwrap()).unwrap();
    assert_eq!(config.patches.unwrap()["unused"], "prune");
}

#[test]
fn pnpm_12_30_checks_patch_identifiers_and_detailed_entries() {
    let settings = |version: &str, patches| {
        locksmith::WorkspaceConfig::from_pnpm_version(
            &json!({"patchedDependencies":patches}),
            &version.parse().unwrap(),
        )
    };
    let detailed = json!({"rules":{"lib@1.2+build":{"path":"lib.patch","unused":"error","fixes":["GHSA-2345-6789-cfgh"]},"other":"other.patch"},"unused":"warn"});
    assert!(settings("12.29.0", detailed.clone()).is_err());
    let config = settings("12.30.0", detailed).unwrap();
    assert_eq!(config.patches.unwrap()["lib@1.2+build"], "lib.patch");
    for bad in [
        json!({"lib@v1.2.3":"a","lib@1.2.3":"b"}),
        json!({"lib@01.02.03":"a"}),
        json!({"lib":{"path":"a","unused":"later"}}),
        json!({"lib":{"path":"a","unknown":true}}),
        json!({"rules":{"lib":"a"},"other":"b"}),
        json!({"rules":{"lib":"a"},"unused":"sometimes"}),
    ] {
        assert!(settings("12.30.1", bad.clone()).is_err(), "{bad}");
    }
    // A recorded hash alone cannot authorize a binding to an invalid selector.
    let invalid = lock(json!({"lockfileVersion":"9.0","importers":{".":{}},
        "patchedDependencies":{"lib@x.1.0":"selected"},
        "packages":{"lib@1.1.0":{"resolution":{}}},"snapshots":{"lib@1.1.0(patch_hash=selected)":{}}}));
    assert!(matches!(
        invalid
            .with_pnpm_version(&"12.30.1".parse().unwrap())
            .unwrap()
            .validate(Default::default()),
        Err(LockfileError::InvalidGraph(_))
    ));
    for (selector, version, patched) in [
        ("lib@1.2+build", "1.2.3", true),
        ("lib@==*", "1.1.0", true),
        ("lib@1.0.0 - 2.0.0 +build", "1.1.0", true),
        ("lib@^1.0.900719925474100", "1.1.0", true),
        ("lib@^1.0.900719925474100+build", "1.1.0", true),
        ("lib@^1.0.900719925474100", "1.0.0", false),
        ("lib@>=1.0.0 <1.0.9007199254740991", "1.1.0", false),
        ("lib@1.2+build", "1.3.0", false),
        ("lib@^1.2.3+build || ^2.0.0", "1.2.3", true),
        ("lib@^1.2.3+build || ^2.0.0", "2.1.0", true),
        ("lib@^1.2.3+build || ^2.0.0", "3.0.0", false),
    ] {
        let key = format!("lib@{version}");
        let reference = if patched {
            format!("{key}(patch_hash=selected)")
        } else {
            key.clone()
        };
        let input = lock(json!({"lockfileVersion":"9.0","importers":{".":{}},
            "patchedDependencies":{selector:"selected"},
            "packages":{key:{"resolution":{}}},"snapshots":{reference:{}}}));
        input
            .with_pnpm_version(&"12.30.1".parse().unwrap())
            .unwrap()
            .validate(Default::default())
            .unwrap();
    }
}

#[test]
fn standalone_validation_and_closures_use_the_bootstrap_patch_policy() {
    let selector = "lib@>=1.0.0 <1.0.9007199254740991";
    let compact = json!({"lockfileVersion":"13.0","settings":{"patchedDependencies":{selector:"selected"}},
        "projects":{".":{"dependencies":{"lib":"1.1.0"}}},
        "packages":{"lib@1.1.0":{"integrity":"sha512-lib"}}
    });
    let project = |patched: bool| {
        let reference = if patched {
            "1.1.0(patch_hash=selected)"
        } else {
            "1.1.0"
        };
        json!({"lockfileVersion":"9.0","patchedDependencies":{selector:"selected"},
            "importers":{".":{"dependencies":{"lib":{"specifier":"1.1.0","version":reference}}}},
            "packages":{"lib@1.1.0":{"resolution":{"integrity":"sha512-lib"}}},
            "snapshots":{format!("lib@{reference}"):{}}
        })
    };
    for (version, applied) in [("12.29.0", true), ("12.30.1", false)] {
        let manager = format!("pnpm@{version}");
        let env = json!({"lockfileVersion":"9.0",
            "importers":{".":{"packageManagerDependencies":{"pnpm":{"specifier":version,"version":version}}}},
            "packages":{&manager:{"resolution":{}}},"snapshots":{&manager:{}}
        });
        let read = |doc: &serde_json::Value| {
            Lockfile::parse(&format!("---\n{env}\n---\n{doc}\n")).unwrap()
        };
        let expected = if applied {
            "lib@1.1.0(patch_hash=selected)"
        } else {
            "lib@1.1.0"
        };
        for document in [&project(applied), &compact] {
            let lock = read(document);
            lock.validate(Default::default()).unwrap();
            let closure = lock.dependency_closure(".").unwrap();
            assert_eq!(closure.snapshots, BTreeSet::from([expected.to_owned()]));
            assert_eq!(closure, lock.workspace_closure().unwrap());
            let merged = merge(&lock, &lock, &lock, None).unwrap();
            assert_eq!(merged.workspace_closure().unwrap(), closure);
            let rendered = lock
                .to_yaml(locksmith::FormatOptions {
                    canonical: true,
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(
                Lockfile::parse(&rendered).unwrap().project(),
                lock.project()
            );
        }
        let wrong = read(&project(!applied));
        assert!(matches!(
            wrong.validate(Default::default()),
            Err(LockfileError::InvalidGraph(_))
        ));
        assert!(wrong.dependency_closure(".").is_err());
        assert!(wrong.workspace_closure().is_err());
    }
    assert!(lock(project(false)).validate(Default::default()).is_err());
    lock(project(true)).validate(Default::default()).unwrap();
}

#[test]
fn patch_matching_prefers_exact_then_one_range_then_a_literal_wildcard() {
    let select = |runner: &str, selectors, hash: &str| {
        let input = lock(json!({"lockfileVersion":"9.0","importers":{".":{}},
            "patchedDependencies":selectors,
            "packages":{"lib@1.1.0":{"resolution":{}}},
            "snapshots":{format!("lib@1.1.0(patch_hash={hash})"):{}}
        }));
        input
            .with_pnpm_version(&runner.parse().unwrap())
            .unwrap()
            .validate(Default::default())
    };
    let exact = json!({"lib@>=1":"range","lib@v1.1.0":"exact"});
    select("12.29.0", exact.clone(), "range").unwrap();
    select("12.30.1", exact, "exact").unwrap();
    select("12.30.1", json!({"lib@*":"all","lib@==*":"range"}), "range").unwrap();
    for runner in ["12.29.0", "12.30.1"] {
        select(runner, json!({"lib@*":"all","lib@^2":"other"}), "all").unwrap();
        // Frozen pnpm validates against the explicit wildcard even when
        // the bare selector was written last in the lockfile.
        for rules in [
            json!({"lib":"bare","lib@*":"star"}),
            json!({"lib@*":"star","lib":"bare"}),
        ] {
            select(runner, rules.clone(), "star").unwrap();
            assert!(select(runner, rules.clone(), "bare").is_err());
            let compact = json!({"lockfileVersion":"13.0","settings":{"patchedDependencies":rules},
                "projects":{".":{"dependencies":{"lib":"1.1.0"}}},
                "packages":{"lib@1.1.0":{"integrity":"sha512-lib"}}});
            let parsed =
                Lockfile::parse_for_pnpm(compact.to_string(), Some(&runner.parse().unwrap()))
                    .unwrap();
            assert_eq!(
                parsed.project().unwrap()["importers"]["."]["dependencies"]["lib"]["version"],
                "1.1.0(patch_hash=star)"
            );
        }
        select(
            runner,
            json!({"lib@>=1":"range","lib@1.1.0+build":"other"}),
            "range",
        )
        .unwrap();
        let overlapping = json!({"lib@>=1":"broad","lib@^1":"narrow"});
        assert!(matches!(
            select(runner, overlapping, "narrow"),
            Err(LockfileError::InvalidGraph(_))
        ));
    }
}

#[test]
fn an_unpinned_v9_lock_cannot_silently_drop_conflicting_native_patch_bindings() {
    let doc = json!({"lockfileVersion":"9.0",
        "patchedDependencies":{
            "lib@>=1.0.0 <1.0.9007199254740991":"outer",
            "lib@>=1.0.1 <1.0.9007199254740990":"inner"
        },
        "importers":{".":{"dependencies":{"lib":{"specifier":"1.1.0","version":"1.1.0"}}}},
        "packages":{"lib@1.1.0":{"resolution":{}}},
        "snapshots":{"lib@1.1.0":{}}
    });
    let raw = doc.to_string();
    for (runner, valid) in [
        (None, false),
        (Some("12.29.0"), false),
        (Some("12.30.1"), true),
    ] {
        let version = runner.map(|v| v.parse().unwrap());
        let input = Lockfile::parse_for_pnpm(&raw, version.as_ref()).unwrap();
        assert_eq!(
            input.validate(Default::default()).is_ok(),
            valid,
            "{runner:?}"
        );
        assert_eq!(input.dependency_closure(".").is_ok(), valid, "{runner:?}");
    }
}

#[test]
fn a_legacy_conflict_cannot_imply_a_patch_on_an_unpinned_compact_lock() {
    let compact = json!({"lockfileVersion":"13.0",
        "settings":{"patchedDependencies":{
            "lib@>=1.0.0 <1.0.9007199254740991":"outer",
            "lib@>=1.0.1 <1.0.9007199254740990":"inner"
        }},
        "projects":{".":{"dependencies":{"lib":"1.1.0"}}},
        "packages":{"lib@1.1.0":{"integrity":"sha512-lib"}}
    });
    let raw = compact.to_string();
    let lock = Lockfile::parse(&raw).unwrap();
    assert_eq!(
        lock.workspace_closure().unwrap().snapshots,
        BTreeSet::from(["lib@1.1.0".to_owned()])
    );
    assert!(lock.with_pnpm_version(&"12.29.0".parse().unwrap()).is_err());
    let selected = Lockfile::parse_for_pnpm(raw, Some(&"12.30.1".parse().unwrap())).unwrap();
    assert_eq!(
        selected.workspace_closure().unwrap().snapshots,
        BTreeSet::from(["lib@1.1.0".to_owned()])
    );
}

#[test]
fn disjoint_patch_ranges_do_not_compete_during_compact_decoding() {
    let compact = json!({"lockfileVersion":"13.0",
        "settings":{"patchedDependencies":{
            "lib@>=1.0.0 <1.0.9007199254740991":"below",
            "lib@>=1.0.9007199254740991":"above"
        }},
        "projects":{".":{"dependencies":{"lib":"1.1.0"}},"older":{"dependencies":{"lib":"0.9.0"}}},
        "packages":{"lib@1.1.0":{"integrity":"sha512-lib"},"lib@0.9.0":{"integrity":"sha512-older"}}
    });
    let raw = compact.to_string();
    let input = Lockfile::parse(&raw).unwrap();
    assert_eq!(
        input.dependency_closure("older").unwrap().snapshots,
        BTreeSet::from(["lib@0.9.0".to_owned()])
    );
    let selected = input
        .with_pnpm_version(&"12.30.1".parse().unwrap())
        .unwrap();
    selected.validate(Default::default()).unwrap();
    assert_eq!(
        selected.dependency_closure(".").unwrap().snapshots,
        BTreeSet::from(["lib@1.1.0(patch_hash=above)".to_owned()])
    );
    assert_eq!(selected.to_yaml(Default::default()).unwrap(), raw);
}

#[test]
fn a_compact_lock_without_a_bootstrap_uses_the_workspace_patch_selection() {
    let selector = "lib@>=1.0.0 <1.0.9007199254740991";
    let hash = "01d09d19c2139a46aebfb577780d123d7396e97201bc7ead210a2ebff8239dee";
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"lib":"1.1.0"}}))]);
    let patches = BTreeMap::from([("lib.patch".into(), "old\n".into())]);
    let compact = json!({"lockfileVersion":"13.0",
        "settings":{"autoDedupe":false,"autoInstallPeers":true,"excludeLinksFromLockfile":false,"dedupeInjectedDeps":true,"dedupePeerDependents":true,"linkWorkspacePackages":false,"patchedDependencies":{selector:hash}},
        "projects":{".":{"dependencies":{"lib":"1.1.0"}}},
        "packages":{"lib@1.1.0":{"integrity":"sha512-lib"}}});
    let raw = compact.to_string();
    let lock = Lockfile::parse(&raw).unwrap();
    for (runner, applied) in [("12.29.0", true), ("12.30.1", false)] {
        let version = runner.parse().unwrap();
        let config = locksmith::WorkspaceConfig::from_pnpm_version(
            &json!({"lockfile":{"format":"v13"},"patchedDependencies":{selector:"lib.patch"}}),
            &version,
        )
        .unwrap();
        let selected = lock.clone().with_pnpm_version(&version).unwrap();
        assert_eq!(selected.to_yaml(Default::default()).unwrap(), raw);
        assert!(
            selected
                .validate(locksmith::ValidateOptions {
                    canonical: true,
                    ..Default::default()
                })
                .is_err()
        );
        let expected = if applied {
            format!("lib@1.1.0(patch_hash={hash})")
        } else {
            "lib@1.1.0".into()
        };
        assert_eq!(
            selected.workspace_closure().unwrap().snapshots,
            BTreeSet::from([expected])
        );
        lock.validate_workspace(
            &manifests,
            &BTreeSet::new(),
            &config,
            &patches,
            Default::default(),
            |_| Ok(None),
        )
        .unwrap();
        let merged = merge(
            &lock,
            &lock,
            &lock,
            Some(&locksmith::MergeContext {
                target: locksmith::MergeTarget::Ours,
                manifests: &manifests,
                configurations: [&config; 3],
                configuration: &config,
                patches: &patches,
                registry: None,
            }),
        )
        .unwrap();
        let repaired = locksmith::repair(
            &raw,
            &locksmith::RepairContext {
                manifests: &manifests,
                configuration: &config,
                patches: &patches,
                parents: &[],
                registry: None,
                no_orphans: true,
            },
        )
        .unwrap();
        let converged = locksmith::converge(
            &lock,
            &lock,
            &[],
            locksmith::ConvergeOptions {
                configuration: Some(&config),
                patches: Some(&patches),
                ..Default::default()
            },
        )
        .unwrap();
        for output in [merged, repaired, converged] {
            assert_eq!(
                output.workspace_closure().unwrap(),
                selected.workspace_closure().unwrap()
            );
            let text = output
                .to_yaml(locksmith::FormatOptions {
                    canonical: true,
                    ..Default::default()
                })
                .unwrap();
            let read = Lockfile::parse(&text)
                .unwrap()
                .with_pnpm_version(&version)
                .unwrap();
            assert_eq!(read.project(), selected.project());
        }
    }
}

#[test]
fn compact_parent_patch_bindings_can_restore_a_missing_snapshot() {
    let selector = "lib@>=1.0.0 <1.0.9007199254740991";
    let hash = "01d09d19c2139a46aebfb577780d123d7396e97201bc7ead210a2ebff8239dee";
    let config = locksmith::WorkspaceConfig::from_pnpm_version(
        &json!({"patchedDependencies":{selector:"lib.patch"}}),
        &"12.30.1".parse().unwrap(),
    )
    .unwrap();
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"lib":"1.1.0","host":"1.0.0"}}),
    )]);
    let patches = BTreeMap::from([("lib.patch".into(), "old\n".into())]);
    let parent = lock(json!({"lockfileVersion":"13.0",
        "settings":{"autoDedupe":false,"autoInstallPeers":true,"excludeLinksFromLockfile":false,"dedupeInjectedDeps":true,"dedupePeerDependents":true,"linkWorkspacePackages":false,"patchedDependencies":{selector:hash}},
        "projects":{".":{"dependencies":{"lib":"1.1.0","host":"1.0.0"}}},
        "packages":{"lib@1.1.0":{"integrity":"sha512-lib","dependencies":{"host":"1.0.0"}},
            "host@1.0.0":{"integrity":"sha512-host"}}}));
    let current = json!({"lockfileVersion":"9.0","patchedDependencies":{selector:hash},
        "importers":{".":{"dependencies":{"lib":{"specifier":"1.1.0","version":"1.1.0"},"host":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "packages":{"lib@1.1.0":{"resolution":{"integrity":"sha512-lib"}},
            "host@1.0.0":{"resolution":{"integrity":"sha512-host"}}},
        "snapshots":{"host@1.0.0":{}}
    });
    let key = "lib@1.1.0";
    let duplicated = format!(
        "lockfileVersion: '9.0'\nsnapshots:\n  {key}: {{dependencies: {{host: 1.0.0}}}}\n  {key}: {{dependencies: {{host: 2.0.0}}}}\n"
    );
    for source in [
        &parent
            .clone()
            .with_pnpm_version(&"12.30.1".parse().unwrap())
            .unwrap(),
        &parent,
    ] {
        let restored = locksmith::repair(
            &current.to_string(),
            &locksmith::RepairContext {
                manifests: &manifests,
                configuration: &config,
                patches: &patches,
                parents: &[(source, &config)],
                registry: None,
                no_orphans: true,
            },
        )
        .unwrap();
        assert_eq!(
            restored.project().unwrap()["snapshots"][key]["dependencies"]["host"],
            "1.0.0"
        );
        locksmith::RepairInput::parse_with_merge_witness(
            &duplicated,
            [source; 3],
            &locksmith::MergeContext {
                target: locksmith::MergeTarget::Ours,
                manifests: &manifests,
                configurations: [&config; 3],
                configuration: &config,
                patches: &patches,
                registry: None,
            },
        )
        .unwrap();
    }
}

#[test]
fn a_large_patch_bound_is_enforced_only_by_the_runner_that_recognizes_it() {
    let selector = "lib@>=1.0.0 <1.0.9007199254740991";
    let hash = "01d09d19c2139a46aebfb577780d123d7396e97201bc7ead210a2ebff8239dee";
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"lib":"1.1.0"}}))]);
    let patches = BTreeMap::from([("lib.patch".into(), "old\n".into())]);
    for (runner, applies) in [("12.29.0", true), ("12.30.1", false)] {
        let config = locksmith::WorkspaceConfig::from_pnpm_version(
            &json!({"patchedDependencies":{selector:"lib.patch"}}),
            &runner.parse().unwrap(),
        )
        .unwrap();
        let reference = if applies {
            format!("1.1.0(patch_hash={hash})")
        } else {
            "1.1.0".to_owned()
        };
        let doc = json!({"lockfileVersion":"9.0","patchedDependencies":{selector:hash},
            "importers":{".":{"dependencies":{"lib":{"specifier":"1.1.0","version":reference}}}},
            "packages":{"lib@1.1.0":{"resolution":{"integrity":"sha512-lib"}}},
            "snapshots":{format!("lib@{reference}"):{}}
        });
        let lock = Lockfile::parse(&doc.to_string()).unwrap();
        let mut unpinned = config.clone();
        unpinned.pnpm_version = None;
        let input =
            locksmith::RepairInput::parse_for_pnpm(&doc.to_string(), config.pnpm_version.as_ref())
                .unwrap();
        for no_orphans in [false, true] {
            let repaired = input
                .apply(&locksmith::RepairContext {
                    manifests: &manifests,
                    configuration: &unpinned,
                    patches: &patches,
                    parents: &[],
                    registry: None,
                    no_orphans,
                })
                .unwrap();
            assert_eq!(repaired.project(), lock.project());
        }
        lock.validate_workspace(
            &manifests,
            &BTreeSet::new(),
            &config,
            &patches,
            Default::default(),
            |_| Ok(None),
        )
        .unwrap();
        let output = locksmith::repair(
            &doc.to_string(),
            &locksmith::RepairContext {
                manifests: &manifests,
                configuration: &config,
                patches: &patches,
                parents: &[],
                registry: None,
                no_orphans: true,
            },
        )
        .unwrap();
        assert_eq!(lock.project(), output.project());
        let merged = merge(
            &lock,
            &lock,
            &lock,
            Some(&locksmith::MergeContext {
                target: locksmith::MergeTarget::Ours,
                manifests: &manifests,
                configurations: [&config; 3],
                configuration: &config,
                patches: &patches,
                registry: None,
            }),
        )
        .unwrap();
        assert_eq!(merged.project().unwrap()["snapshots"], doc["snapshots"]);

        let mut changed = doc.clone();
        changed["importers"]["."]["dependencies"]["extra"] =
            json!({"specifier":"link:./extra","version":"link:extra"});
        let candidate = Lockfile::parse(&changed.to_string()).unwrap();
        let mut after = manifests["."].clone();
        after["dependencies"]["extra"] = "link:./extra".into();
        let output = locksmith::converge(
            &lock,
            &candidate,
            &[locksmith::ManifestChange {
                importer: ".",
                before: Some(&manifests["."]),
                after: Some(&after),
            }],
            locksmith::ConvergeOptions {
                configuration: Some(&config),
                patches: Some(&patches),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(output.project().unwrap()["snapshots"], doc["snapshots"]);
    }
}

#[test]
fn each_snapshot_must_use_the_patch_for_its_own_release() {
    let mut doc = json!({"lockfileVersion":"9.0","importers":{".":{}},
        "patchedDependencies":{"pkg@^1":"one","pkg@2.0.0":"two"},
        "packages":{"pkg@1.0.0":{"resolution":{}},"pkg@2.0.0":{"resolution":{}}},
        "snapshots":{"pkg@1.0.0(patch_hash=one)":{},"pkg@2.0.0(patch_hash=two)":{}}});
    lock(doc.clone())
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    for wrong in [
        "pkg@1.0.0(patch_hash=two)",
        "pkg@2.0.0(patch_hash=one)",
        "pkg@2.0.0",
    ] {
        doc["snapshots"] = json!({wrong:{}});
        assert!(
            lock(doc.clone())
                .validate(locksmith::ValidateOptions::default())
                .is_err(),
            "{wrong}"
        );
    }
}

#[test]
fn self_workspace_link_records_dot_path() {
    let base = Lockfile::parse("lockfileVersion: '9.0'\nimporters: {.: {}, app: {}}\n").unwrap();
    let manifests = std::collections::BTreeMap::from([
        (".".into(), json!({})),
        (
            "app".into(),
            json!({"name": "app", "version": "1.0.0", "dependencies": {"app": "workspace:*"}}),
        ),
    ]);
    let cfg = locksmith::WorkspaceConfig::default();
    let merged = merge(
        &base,
        &base,
        &base,
        Some(&locksmith::MergeContext {
            target: locksmith::MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&cfg; 3],
            configuration: &cfg,
            patches: &std::collections::BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap();
    assert_eq!(
        merged.project().unwrap()["importers"]["app"]["dependencies"]["app"]["version"],
        "link:."
    );
}

#[test]
fn validates_each_package_record_under_its_own_key() {
    let lock = Lockfile::parse("lockfileVersion: '9.0'\npackages:\n  plugin@1.0.0: {resolution: {}}\n  plugin@1.0.0(host@1.0.0): null\n").unwrap();
    let Err(LockfileError::InvalidGraph(issues)) = lock.validate(Default::default()) else {
        panic!("expected an invalid package record");
    };
    assert!(
        issues
            .iter()
            .any(|issue| issue.path == ["packages", "plugin@1.0.0(host@1.0.0)", "resolution"])
    );
}

#[test]
fn injected_workspace_paths_keep_literal_parentheses_before_the_peer_suffix() {
    let path = "vendor/leaf(1)";
    let meta = json!({"alias":{"injected":true}});
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"dependencies":{"alias":"workspace:leaf@*", "host":"1.0.0"},"dependenciesMeta":meta}),
        ),
        (path.into(), json!({"name":"leaf","version":"1.0.0"})),
    ]);
    let config =
        locksmith::WorkspaceConfig::from_pnpm_version(&json!({}), &"11.28.12".parse().unwrap())
            .unwrap();
    let key = "leaf@file:vendor/leaf(1)(host@1.0.0)";
    for directory in [path, "vendor/leaf", "vendor/leaf(2)"] {
        let input = lock(json!({
            "lockfileVersion":"9.0",
            "importers":{".":{"dependenciesMeta":meta,"dependencies":{
                "alias":{"specifier":"workspace:leaf@*","version":key},
                "host":{"specifier":"1.0.0","version":"1.0.0"}
            }},(path):{}},
            "packages":{"leaf@file:vendor/leaf":{"version":"1.0.0","peerDependencies":{"host":"*"},
                "resolution":{"type":"directory","directory":directory}},"host@1.0.0":{"resolution":{}}},
            "snapshots":{(key):{"dependencies":{"host":"1.0.0"}},"host@1.0.0":{}}
        }));
        let result = input.validate_workspace(
            &manifests,
            &BTreeSet::new(),
            &config,
            &BTreeMap::new(),
            Default::default(),
            |_| Ok(None),
        );
        if directory == path {
            result.unwrap();
        } else {
            assert!(matches!(
                result,
                Err(LockfileError::ManifestMismatch { .. })
            ));
        }
    }
}

#[test]
fn catalog_wildcards_are_expanded_in_catalog_order_without_overlapping_rules() {
    let check = |version: &str, rules, recorded| {
        let config = locksmith::WorkspaceConfig::from_pnpm_version(&json!({
            "catalog":{"@suite/b":"1.3.0","@suite/a":"1.0.0","@suite/b@2":"3.0.0","other":"3.0.0"},
            "catalogs":{"next":{"@suite/a":"2.0.0"}},
            "overrides":rules
        }), &version.parse().unwrap()).unwrap();
        let input =
            lock(json!({"lockfileVersion":"9.0","overrides":recorded,"importers":{".":{}}}));
        input.validate_workspace(
            &BTreeMap::from([(".".into(), json!({}))]),
            &BTreeSet::new(),
            &config,
            &BTreeMap::new(),
            Default::default(),
            |_| Ok(None),
        )
    };
    let rules = json!({"pkg@*>@suite/*@^2:prod":"catalog:","other>@suite/a":"3.0.0"});
    let expanded = json!({"pkg@*>@suite/a@^2:prod":"1.0.0","pkg@*>@suite/b@^2:prod":"1.3.0","other>@suite/a":"3.0.0"});
    check("12.30.0", rules.clone(), expanded.clone()).unwrap();
    assert!(check("12.29.0", rules, expanded).is_err());
    check(
        "12.30.1",
        json!({"@suite/*":"catalog:next"}),
        json!({"@suite/a":"2.0.0"}),
    )
    .unwrap();
    for conflicting in [
        json!({"@suite/*":"catalog:next","@suite/a":"2.0.0"}),
        json!({"pkg@^2>@suite/a":"1.0.0","pkg>@suite/*":"catalog:"}),
    ] {
        assert!(matches!(
            check("12.30.1", conflicting, json!({})),
            Err(LockfileError::InvalidDocument(_))
        ));
    }
    assert!(matches!(
        check("12.30.1", json!({"pkg>@missing/*":"catalog:"}), json!({})),
        Err(LockfileError::ResolutionRequired { .. })
    ));
}

#[test]
fn native_override_ranking_and_applicability_have_distinct_wildcard_bounds() {
    for (version, selected) in [
        ("12.22.0", "3.0.0"),
        ("12.27.0", "3.0.0"),
        ("12.28.0", "2.0.0"),
        ("12.30.1", "2.0.0"),
    ] {
        for (declared, selected) in [("1.0.0", selected), ("3.0.0", "3.0.0")] {
            let manifests =
                BTreeMap::from([(".".into(), json!({"dependencies":{"leaf":declared}}))]);
            let overrides = json!({"leaf@>* || 1.0.0":"2.0.0","leaf@^1":"3.0.0"});
            let doc = json!({"lockfileVersion":"9.0","overrides":overrides,
            "importers":{".":{"dependencies":{"leaf":{"specifier":selected,"version":selected}}}},
            "packages":{(format!("leaf@{selected}")):{"resolution":{"integrity":"sha512-leaf"}}},
            "snapshots":{(format!("leaf@{selected}")):{}}});
            let config = locksmith::WorkspaceConfig::from_pnpm_version(
                &json!({"overrides":overrides}),
                &version.parse().unwrap(),
            )
            .unwrap();
            lock(doc)
                .validate_workspace(
                    &manifests,
                    &BTreeSet::new(),
                    &config,
                    &BTreeMap::new(),
                    Default::default(),
                    |_| Ok(None),
                )
                .unwrap();
        }
    }
}
