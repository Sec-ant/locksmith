use super::{LOCK, run};
use locksmith::{Lockfile, RepairContext, WorkspaceConfig, repair};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn repair_retains_a_prerelease_resolved_under_modern_npm_wildcard_shorthand() {
    let version = "1.0.0-beta.1";
    for (runner, specifier, pin, valid) in [
        ("11.28.11", "*", version, true),
        ("11.28.11", "npm:*", version, true),
        ("12.21.0", "npm:*", "tool@1.0.0-beta.1", true),
        ("12.21.0", "npm:*", "other@1.0.0-beta.1", false),
        ("10.34.9", "npm:*", version, false),
    ] {
        let name = if pin.starts_with("other@") {
            "other"
        } else {
            "tool"
        };
        let key = format!("{name}@{version}");
        let project = json!({"lockfileVersion":"9.0",
            "importers":{".":{"dependencies":{"tool":{"specifier":specifier,"version":pin}}}},
            "packages":{&key:{"resolution":{}}},"snapshots":{&key:{}}
        });
        let input = format!("{project}\n");
        let config =
            WorkspaceConfig::from_pnpm_version(&json!({}), &runner.parse().unwrap()).unwrap();
        let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"tool":specifier}}))]);
        let result = repair(
            &input,
            &RepairContext {
                manifests: &manifests,
                configuration: &config,
                patches: &BTreeMap::new(),
                parents: &[],
                registry: None,
                no_orphans: false,
            },
        );
        if valid {
            let result = result.unwrap();
            assert_eq!(
                result.to_yaml(locksmith::FormatOptions::default()).unwrap(),
                input
            );
            result
                .validate_workspace(
                    &manifests,
                    &Default::default(),
                    &config,
                    &BTreeMap::new(),
                    locksmith::ValidateOptions::default(),
                    |_| Ok(None),
                )
                .unwrap();
        } else {
            assert!(result.is_err(), "{runner}: {specifier} resolved to {pin}");
        }
    }
}

#[test]
fn repair_reuses_only_the_recorded_tag_and_alias_target() {
    let spec = "npm:tool@latest";
    for (name, recorded, pin, valid) in [
        ("tool", spec, "1.2.0", true),
        ("compat", spec, "tool@1.2.0", true),
        ("compat", spec, "other@1.2.0", false),
        ("compat", "npm:tool@beta", "tool@1.2.0", false),
    ] {
        let target = if pin.starts_with("other@") {
            "other"
        } else {
            "tool"
        };
        let key = format!("{target}@1.2.0");
        let doc = json!({"lockfileVersion":"9.0",
            "importers":{".":{"dependencies":{name:{"specifier":recorded,"version":pin}}}},
            "packages":{&key:{"resolution":{}}},"snapshots":{&key:{}}
        });
        let text = format!("{doc}\n");
        let result = repair(
            &text,
            &RepairContext {
                manifests: &BTreeMap::from([(".".into(), json!({"dependencies":{name:spec}}))]),
                configuration: &WorkspaceConfig::default(),
                patches: &BTreeMap::new(),
                parents: &[],
                registry: None,
                no_orphans: false,
            },
        );
        if valid {
            assert_eq!(result.unwrap().to_yaml(Default::default()).unwrap(), text);
        } else {
            assert!(result.is_err());
        }
    }
}

#[test]
fn repair_keeps_a_qualified_numeric_alias_without_a_recorded_runner() {
    let input = "lockfileVersion: '9.0'\nimporters:\n  .:\n    dependencies:\n      tool: {specifier: 'npm:1', version: '1@2.0.0'}\npackages:\n  1@2.0.0: {resolution: {}}\nsnapshots:\n  1@2.0.0: {}\n";
    let result = repair(
        input,
        &RepairContext {
            manifests: &BTreeMap::from([(".".into(), json!({"dependencies":{"tool":"npm:1"}}))]),
            configuration: &WorkspaceConfig::default(),
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: false,
        },
    )
    .unwrap();
    assert_eq!(
        result.to_yaml(locksmith::FormatOptions::default()).unwrap(),
        input
    );
}

#[test]
fn repair_and_validation_use_importer_evidence_for_numeric_catalog_aliases() {
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"tool":"catalog:"}}))]);
    let raw = json!({"catalog":{"tool":"npm:1"}});
    for (runner, pin, package, header, repaired_header) in [
        // Without a runner, the qualified pin witnesses the alias target.
        (None, "1@2.0.0", "1@2.0.0", "2.0.0", Some("2.0.0")),
        (None, "1@2.1.0", "1@2.1.0", "2.0.0", Some("2.0.0")),
        // A bare pin witnesses shorthand; its header is still constrained to major 1.
        (None, "1.2.0", "tool@1.2.0", "1.2.0", Some("1.2.0")),
        (None, "1.2.0", "tool@1.2.0", "2.0.0", Some("1.2.0")),
        (None, "2.0.0", "tool@2.0.0", "2.0.0", None),
        (None, "other@2.0.0", "other@2.0.0", "2.0.0", None),
        // Known runner semantics take precedence over pin-shape inference.
        (
            Some("10.34.9"),
            "1@2.0.0",
            "1@2.0.0",
            "2.0.0",
            Some("2.0.0"),
        ),
        (Some("10.34.9"), "1.2.0", "tool@1.2.0", "1.2.0", None),
        (
            Some("11.1.0"),
            "1.2.0",
            "tool@1.2.0",
            "1.2.0",
            Some("1.2.0"),
        ),
        (Some("11.1.0"), "1@2.0.0", "1@2.0.0", "2.0.0", None),
        (
            Some("12.21.0"),
            "tool@1.2.0",
            "tool@1.2.0",
            "1.2.0",
            Some("1.2.0"),
        ),
    ] {
        let config = match runner {
            Some(runner) => {
                WorkspaceConfig::from_pnpm_version(&raw, &runner.parse().unwrap()).unwrap()
            }
            None => WorkspaceConfig::from_pnpm(&raw).unwrap(),
        };
        let doc = json!({"lockfileVersion":"9.0",
            "catalogs":{"default":{"tool":{"specifier":"npm:1","version":header}}},
            "importers":{".":{"dependencies":{"tool":{"specifier":"catalog:","version":pin}}}},
            "packages":{package:{"resolution":{}}},"snapshots":{package:{}}
        });
        let text = format!("{doc}\n");
        let validate = |lock: &Lockfile| {
            lock.validate_workspace(
                &manifests,
                &Default::default(),
                &config,
                &BTreeMap::new(),
                locksmith::ValidateOptions::default(),
                |_| Ok(None),
            )
        };
        let original = Lockfile::parse(&text).unwrap();
        let label = format!("{runner:?}, {pin}, {header}");
        assert_eq!(
            validate(&original).is_ok(),
            repaired_header == Some(header),
            "{label}"
        );
        if runner.is_none() {
            assert_eq!(
                original.validate(Default::default()).is_ok(),
                repaired_header == Some(header),
                "{label}"
            );
        }
        let result = repair(
            &text,
            &RepairContext {
                manifests: &manifests,
                configuration: &config,
                patches: &BTreeMap::new(),
                parents: &[],
                registry: None,
                no_orphans: false,
            },
        );
        if let Some(expected) = repaired_header {
            let result = result.unwrap_or_else(|error| panic!("{label}: {error}"));
            validate(&result).unwrap_or_else(|error| panic!("{label}: {error}"));
            if runner.is_none() {
                result.validate(Default::default()).unwrap();
            }
            let project = result.project().unwrap();
            assert_eq!(
                project["catalogs"]["default"]["tool"]["version"], expected,
                "{label}"
            );
            assert_eq!(
                project["importers"]["."]["dependencies"]["tool"]["version"], pin,
                "{label}"
            );
            if header == expected {
                assert_eq!(result.to_yaml(Default::default()).unwrap(), text, "{label}");
            }
        } else {
            assert!(result.is_err(), "{label}");
        }
    }
}

#[test]
fn repair_rebuilds_numeric_alias_catalog_from_the_retained_package() {
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"tool":"catalog:"}}))]);
    let config = WorkspaceConfig::from_pnpm(&json!({"catalog":{"tool":"npm:1"}})).unwrap();
    let doc = json!({"lockfileVersion":"9.0",
        "catalogs":{"default":{"tool":{"specifier":"^1","version":"1.0.0"}}},
        "importers":{".":{"dependencies":{"tool":{"specifier":"catalog:","version":"1@2.0.0"}}}},
        "packages":{"1@2.0.0":{"resolution":{}},"tool@1.0.0":{"resolution":{}}},
        "snapshots":{"1@2.0.0":{},"tool@1.0.0":{}}
    });
    let result = repair(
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
    let project = result.project().unwrap();
    assert_eq!(
        project["catalogs"]["default"]["tool"],
        json!({"specifier":"npm:1","version":"2.0.0"})
    );
    assert_eq!(project["importers"], doc["importers"]);
    assert_eq!(project["packages"], doc["packages"]);
    assert_eq!(project["snapshots"], doc["snapshots"]);
    result
        .validate_workspace(
            &manifests,
            &Default::default(),
            &config,
            &BTreeMap::new(),
            Default::default(),
            |_| Ok(None),
        )
        .unwrap();
}

#[test]
fn a_valid_catalog_range_can_have_two_different_locked_versions() {
    let source = LOCK
        .replace(
            "stable@2.0.2: {}",
            "\"stable@2.0.2\": {}  # leave as written",
        )
        .replace('\n', "\r\n");
    assert_eq!(run(&source, "^1.0.0", None).unwrap(), source);
}

#[test]
fn repair_rebuilds_a_wildcard_catalog_from_a_retained_prerelease_pin() {
    let release = "1.0.0-beta.1";
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"tool":"catalog:"}}))]);
    for range in ["*", "npm:*"] {
        let config = WorkspaceConfig::from_pnpm_version(
            &json!({"catalog":{"tool":range}}),
            &"12.21.0".parse().unwrap(),
        )
        .unwrap();
        for pin in ["tool@1.0.0-beta.1", release] {
            let input = json!({"lockfileVersion":"9.0",
                "catalogs":{"default":{"tool":{"specifier":"npm:old-tool@^1","version":"1.0.0"}}},
                "importers":{".":{"dependencies":{"tool":{"specifier":"catalog:","version":pin}}}},
                "packages":{"tool@1.0.0-beta.1":{"resolution":{}}},
                "snapshots":{"tool@1.0.0-beta.1":{}}
            });
            let output = repair(
                &input.to_string(),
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
            let project = output.project().unwrap();
            assert_eq!(
                project["catalogs"]["default"]["tool"],
                json!({"specifier":range,"version":release})
            );
            assert_eq!(
                project["importers"]["."]["dependencies"]["tool"]["version"],
                pin
            );
            output
                .validate_workspace(
                    &manifests,
                    &Default::default(),
                    &config,
                    &BTreeMap::new(),
                    locksmith::ValidateOptions::default(),
                    |_| Ok(None),
                )
                .unwrap();
        }
    }
}

#[test]
fn repair_recovers_a_nested_members_link_to_the_workspace_root() {
    let manifests = BTreeMap::from([
        (".".into(), json!({"name": "root-lib", "version": "1.0.0"})),
        (
            "packages/app".into(),
            json!({"dependencies": {"root-lib": "workspace:*"}}),
        ),
    ]);
    let input = json!({"lockfileVersion": "9.0", "importers": {".": {}, "packages/app": {}}});
    let repaired = repair(
        &input.to_string(),
        &RepairContext {
            manifests: &manifests,
            configuration: &WorkspaceConfig::default(),
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: false,
        },
    )
    .unwrap();
    assert_eq!(
        repaired.project().unwrap()["importers"]["packages/app"]["dependencies"]["root-lib"],
        json!({"specifier": "workspace:*", "version": "link:../.."})
    );
}

#[test]
fn local_catalog_links_keep_the_recorded_catalog_shape() {
    let manifests = BTreeMap::from([
        (".".into(), json!({"dependencies":{"sdk":"catalog:"}})),
        ("sdk".into(), json!({"name":"sdk","version":"1.2.0"})),
    ]);
    let config =
        WorkspaceConfig::from_pnpm(&json!({"catalog":{"sdk":"^1"},"linkWorkspacePackages":true}))
            .unwrap();
    for version in [None, Some("1.2.0"), Some("^1")] {
        let mut doc = json!({"lockfileVersion":"9.0","importers":{
            ".":{"dependencies":{"sdk":{"specifier":"catalog:","version":"link:sdk"}}},
            "sdk":{}
        }});
        if let Some(version) = version {
            doc["catalogs"]["default"]["sdk"] = json!({"specifier":"^1","version":version});
        }
        let lock = doc.to_string();
        let parsed = Lockfile::parse(&lock).unwrap();
        locksmith::inspect(&parsed, &Default::default(), None).unwrap();
        let repaired = repair(
            &lock,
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
fn leaves_an_unreachable_old_snapshot_and_a_satisfied_uncached_catalog_alone() {
    let start = LOCK.find("catalogs:").unwrap();
    let end = LOCK.find("importers:").unwrap();
    let raw = format!(
        "{}{}\n  orphan@1.0.0: {{dependencies: {{lost: 2.0.0}}}}\n",
        &LOCK[..start],
        &LOCK[end..]
    );
    assert_eq!(run(&raw, "^1.0.0", None).unwrap(), raw);
}

#[test]
fn removes_an_obsolete_unused_catalog_entry_without_removing_a_valid_one() {
    let stale = LOCK.replace(
        "  default:\n",
        "  default:\n    old:\n      specifier: 0.5.0\n      version: 0.5.0\n",
    );
    assert_eq!(run(&stale, "^1.0.0", None).unwrap(), LOCK);
}

#[test]
fn repairs_a_catalog_snapshot_whose_own_pin_violates_its_recorded_range() {
    let expected = LOCK
        .replace("^1.0.0", "1.0.0")
        .replace("        version: 1.0.1", "        version: 1.0.0");
    let corrupt = expected
        .replace(
            "      version: 1.0.0\n\nimporters:",
            "      version: 1.0.1\n\nimporters:",
        )
        .replace("        version: 1.0.0", "        version: 1.0.1");
    assert_eq!(run(&corrupt, "1.0.0", None).unwrap(), expected);
}

#[test]
fn repair_preserves_legacy_catalog_self_link_without_registry_evidence() {
    let manifests = BTreeMap::from([
        (".".into(), json!({})),
        (
            "app".into(),
            json!({"name":"app","version":"1.2.0","dependencies":{"app":"catalog:"}}),
        ),
    ]);
    let config =
        WorkspaceConfig::from_pnpm(&json!({"catalog":{"app":"^1"}, "linkWorkspacePackages":true}))
            .unwrap();
    let lock = json!({
        "lockfileVersion": "9.0",
        "catalogs": {"default": {"app": {"specifier": "^1", "version": "^1"}}},
        "importers": {".": {}, "app": {"dependencies": {"app": {"specifier": "catalog:", "version": "link:"}}}}
    });
    let result = repair(
        &lock.to_string(),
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
    assert_eq!(result.project().unwrap(), &lock);

    // A stale catalog header must be reconstructed from the known linked
    // workspace version, without consulting the registry.
    let mut stale = lock.clone();
    stale["catalogs"]["default"]["app"] = json!({"specifier":"^0", "version":"0.1.0"});
    let repaired = repair(
        &stale.to_string(),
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
        repaired.project().unwrap()["catalogs"]["default"]["app"],
        json!({"specifier":"^1","version":"1.2.0"})
    );
    assert_eq!(repaired.project().unwrap()["importers"], lock["importers"]);
}

#[test]
fn repair_preserves_unused_workspace_link_catalog_entries() {
    let mut manifests = BTreeMap::from([
        (".".into(), json!({})),
        ("sdk".into(), json!({"name": "sdk", "version": "1.2.0"})),
    ]);
    let config = WorkspaceConfig::from_pnpm(
        &json!({"catalog": {"sdk": "^1", "compat": "npm:sdk@^1"}, "linkWorkspacePackages": true}),
    )
    .unwrap();
    let doc = json!({
        "lockfileVersion": "9.0",
        "catalogs": {"default": {
            "sdk": {"specifier": "^1", "version": "^1"},
            "compat": {"specifier": "npm:sdk@^1", "version": "npm:sdk@^1"}
        }},
        "importers": {".": {}, "sdk": {}}
    });
    for expected in [Some(&doc["catalogs"]), None] {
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
        assert_eq!(repaired.project().unwrap().get("catalogs"), expected);
        manifests.get_mut("sdk").unwrap()["name"] = "other".into();
    }
}

#[test]
fn repair_preserves_aliased_dist_tag_pins() {
    for tag_spec in [
        "npm:real-package@2-canary",
        "npm:real-package@_canary",
        "npm:real-package@-canary",
        "npm:real-package@next!",
        "npm:real-package@_",
        "npm:real-package@--",
        "npm:real-package@!",
        "npm:real-package@()",
        "npm:real-package@~",
        "npm:real-package@.",
    ] {
        let tag_lock = json!({
            "lockfileVersion": "9.0",
            "importers": {
                ".": {
                    "dependencies": {
                        "alias": {"specifier": tag_spec, "version": "real-package@1.2.3"}
                    }
                }
            },
            "packages": {
                "real-package@1.2.3": {"resolution": {"integrity": "sha512-real"}}
            },
            "snapshots": {
                "real-package@1.2.3": {}
            }
        })
        .to_string();
        let tag_out = repair(
            &tag_lock,
            &RepairContext {
                manifests: &BTreeMap::from([(
                    ".".into(),
                    json!({"dependencies": {"alias": tag_spec}}),
                )]),
                configuration: &WorkspaceConfig::default(),
                patches: &BTreeMap::new(),
                parents: &[],
                registry: None,
                no_orphans: false,
            },
        )
        .unwrap();
        assert_eq!(
            tag_out
                .to_yaml(locksmith::FormatOptions::default())
                .unwrap(),
            tag_lock,
            "{tag_spec}"
        );
    }
}

#[test]
fn repair_preserves_and_recovers_parenthesized_catalog_tarballs() {
    for (url, pkg_key) in [
        (
            "https://registry.example/tool(1).tgz",
            "tool@https://registry.example/tool(1).tgz",
        ),
        (
            "https://registry.example/tool.tgz?build=(1)",
            "tool@https://registry.example/tool.tgz?build=",
        ),
        (
            "https://registry.example/tool.tgz?build=(peer@2.0.0)",
            "tool@https://registry.example/tool.tgz?build=",
        ),
    ] {
        let snap_key = format!("tool@{url}");
        let tarball_lock = json!({
            "lockfileVersion": "9.0",
            "catalogs": {
                "default": {
                    "tool": {"specifier": url, "version": "1.2.3"}
                }
            },
            "importers": {
                ".": {
                    "dependencies": {
                        "tool": {"specifier": "catalog:", "version": url}
                    }
                }
            },
            "packages": {
                pkg_key: {"resolution": {"tarball": url}, "version": "1.2.3"}
            },
            "snapshots": {
                &snap_key: {}
            }
        });
        let cfg = WorkspaceConfig::from_pnpm(&json!({"catalog": {"tool": url}})).unwrap();
        let context = RepairContext {
            manifests: &BTreeMap::from([(
                ".".into(),
                json!({"dependencies": {"tool": "catalog:"}}),
            )]),
            configuration: &cfg,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: false,
        };
        let tarball_out = repair(&tarball_lock.to_string(), &context).unwrap();
        assert_eq!(
            tarball_out
                .to_yaml(locksmith::FormatOptions::default())
                .unwrap(),
            tarball_lock.to_string(),
            "{url}"
        );
        let mut missing_package = tarball_lock.clone();
        missing_package["packages"]
            .as_object_mut()
            .unwrap()
            .remove(pkg_key);
        let recovered = repair(
            &missing_package.to_string(),
            &RepairContext {
                parents: &[(&tarball_out, &cfg)],
                ..context
            },
        )
        .unwrap();
        assert_eq!(recovered.project().unwrap(), &tarball_lock);
        let parent_context = RepairContext {
            parents: &[(&tarball_out, &cfg)],
            ..context
        };
        let mut wrong_header = tarball_lock.clone();
        wrong_header["catalogs"]["default"]["tool"]["version"] = json!("9.9.9");
        assert_eq!(
            repair(&wrong_header.to_string(), &parent_context)
                .unwrap()
                .project()
                .unwrap(),
            &tarball_lock
        );
        assert!(repair(&wrong_header.to_string(), &context).is_err());
        wrong_header["packages"] = json!({});
        assert_eq!(
            repair(&wrong_header.to_string(), &parent_context)
                .unwrap()
                .project()
                .unwrap(),
            &tarball_lock
        );
        let mut other_url = tarball_lock.clone();
        other_url["catalogs"]["default"]["tool"]["specifier"] =
            json!("https://elsewhere.example/tool.tgz");
        let wrong_parent = Lockfile::parse(&other_url.to_string()).unwrap();
        assert!(
            repair(
                &wrong_header.to_string(),
                &RepairContext {
                    parents: &[(&wrong_parent, &cfg)],
                    ..context
                }
            )
            .is_err()
        );
        for stale_importer in [false, true] {
            let mut damaged = tarball_lock.clone();
            damaged.as_object_mut().unwrap().remove("catalogs");
            if stale_importer {
                damaged["importers"]["."]["dependencies"]["tool"]["version"] =
                    json!("https://registry.example/old.tgz");
            }
            let recovered = repair(&damaged.to_string(), &parent_context).unwrap();
            assert_eq!(recovered.project().unwrap(), &tarball_lock);
        }
        for (field, wrong) in [
            ("version", json!("2.0.0")),
            (
                "resolution",
                json!({"tarball":"https://other.example/tool.tgz"}),
            ),
        ] {
            let mut stale = tarball_lock.clone();
            stale["packages"][pkg_key][field] = wrong;
            assert!(
                repair(&stale.to_string(), &context).is_err(),
                "{field}: {url}"
            );
        }
    }
}

#[test]
fn a_removed_local_catalog_provider_is_replaced_by_the_locked_registry_release() {
    let config =
        WorkspaceConfig::from_pnpm(&json!({"catalog":{"sdk":"^1"},"linkWorkspacePackages":true}))
            .unwrap();
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"sdk":"catalog:"}}))]);
    let stale = json!({
        "lockfileVersion":"9.0",
        "catalogs":{"default":{"sdk":{"specifier":"^1","version":"^1"}}},
        "importers":{
            ".":{"dependencies":{"sdk":{"specifier":"catalog:","version":"link:sdk"}}},
            "sdk":{}
        }
    });
    let installed = json!({
        "lockfileVersion":"9.0",
        "catalogs":{"default":{"sdk":{"specifier":"^1","version":"1.2.0"}}},
        "importers":{".":{"dependencies":{"sdk":{"specifier":"catalog:","version":"1.2.0"}}}},
        "packages":{"sdk@1.2.0":{"resolution":{}}},
        "snapshots":{"sdk@1.2.0":{}}
    });
    let parent = Lockfile::parse(&installed.to_string()).unwrap();
    let patches = BTreeMap::new();
    let repaired = repair(
        &stale.to_string(),
        &RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &patches,
            parents: &[(&parent, &config)],
            registry: None,
            no_orphans: false,
        },
    )
    .unwrap();
    assert_eq!(repaired.project().unwrap(), &installed);
    repaired
        .validate_workspace(
            &manifests,
            &Default::default(),
            &config,
            &patches,
            Default::default(),
            |_| Ok(None),
        )
        .unwrap();
}
