use super::{LOCK, run};
use locksmith::{Lockfile, RepairContext, WorkspaceConfig, repair};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn repair_keeps_the_first_incomparable_override_after_discarding_broader_ranges() {
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"leaf":"1.0.0"}}))]);
    // The right range is narrower than both 1.x selectors, but neither
    // remaining range contains the other. pnpm keeps their authored order.
    let left = ("leaf@>=0.5.0 <1.3.0", "3.0.0");
    let right = ("leaf@>=1.0.0 <1.6.0", "1.0.0");
    for ((first, pin), (second, other)) in [(left, right), (right, left)] {
        let overrides = json!({"leaf@^1":"2.0.0","leaf@1.x":"2.0.0",first:pin,second:other});
        let key = format!("leaf@{pin}");
        let input = json!({
            "lockfileVersion":"9.0", "overrides":overrides,
            "importers":{".":{"dependencies":{"leaf":{"specifier":pin,"version":pin}}}},
            "packages":{&key:{"resolution":{}}},"snapshots":{&key:{}}
        });
        for runner in ["11.28.13", "12.22.0"] {
            let config = WorkspaceConfig::from_pnpm_version(
                &json!({"overrides":overrides}),
                &runner.parse().unwrap(),
            )
            .unwrap();
            let result = repair(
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
            assert_eq!(result.project().unwrap(), &input, "{runner}: {first}");
        }
    }
}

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
fn repair_keeps_only_installable_wildcard_pins_for_the_declared_package() {
    let beta = "2.0.0-beta.1";
    for (runner, specifier, package, keep) in [
        ("10.28.1", "*", "entry", false),
        ("12.31.0", "*", "entry", true),
        ("10.28.1", "npm:tool@*", "tool", true),
        ("12.31.0", "npm:tool@*", "tool", true),
        ("12.31.0", "npm:tool@*", "other", false),
    ] {
        let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"entry":specifier}}))]);
        let config =
            WorkspaceConfig::from_pnpm_version(&json!({}), &runner.parse().unwrap()).unwrap();
        let key = format!("{package}@{beta}");
        let version = if package == "entry" { beta } else { &key };
        let text = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{
            "entry":{"specifier":specifier,"version":version}
        }}},"packages":{&key:{"resolution":{}}},"snapshots":{&key:{}}})
        .to_string();
        let fixed = repair(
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
        if keep {
            assert!(
                fixed
                    .unwrap()
                    .documents_equal(&Lockfile::parse(&text).unwrap())
            );
        } else {
            assert!(
                matches!(
                    fixed,
                    Err(locksmith::LockfileError::ResolutionRequired { .. })
                ),
                "{runner}: {fixed:?}"
            );
        }
    }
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
fn repair_keeps_eligible_workspace_links_before_ranking_other_versions() {
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"linkWorkspacePackages":true}),
        &"12.31.0".parse().unwrap(),
    )
    .unwrap();
    for (spec, recorded, member, expected) in [
        ("workspace:^1", "link:a", "1.0.0", "link:a"),
        ("^1", "link:a", "1.0.0", "link:a"),
        ("workspace:^1", "link:a", "2.0.0", "link:b"),
        ("workspace:^1", "link:gone", "1.0.0", "link:b"),
        ("workspace:^1", "link:other", "1.0.0", "link:b"),
        ("workspace:^1", "link:/a", "1.0.0", "link:b"),
        ("workspace:x", "link:a", "1.0.0-beta.1", "link:b"),
    ] {
        let manifests = BTreeMap::from([
            (".".into(), json!({"dependencies":{"lib":spec}})),
            ("a".into(), json!({"name":"lib","version":member})),
            ("b".into(), json!({"name":"lib","version":"1.2.0"})),
            ("other".into(), json!({"name":"other","version":"1.0.0"})),
        ]);
        let input = format!(
            "{}\n",
            json!({"lockfileVersion":"9.0","importers":{
                ".":{"dependencies":{"lib":{"specifier":spec,"version":recorded}}},
                "a":{}, "b":{}, "other":{}
            }})
        );
        let ctx = RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: false,
        };
        let result = repair(&input, &ctx).unwrap();
        assert_eq!(
            result.project().unwrap()["importers"]["."]["dependencies"]["lib"]["version"],
            expected,
            "{spec} {recorded} {member}"
        );
        result
            .validate_workspace(
                &manifests,
                &Default::default(),
                &config,
                ctx.patches,
                Default::default(),
                |_| Ok(None),
            )
            .unwrap();
        let output = result.to_yaml(Default::default()).unwrap();
        if recorded == expected {
            assert_eq!(output, input);
        }
        assert_eq!(
            repair(&output, &ctx)
                .unwrap()
                .to_yaml(Default::default())
                .unwrap(),
            output
        );
    }
}

#[test]
fn repair_keeps_a_recorded_publish_directory_while_resolving_another_link() {
    let manifests = BTreeMap::from([
        (".".into(), json!({})),
        (
            "apps/web".into(),
            json!({"dependencies":{"alias":"workspace:lib@^1","added":"workspace:./local"}}),
        ),
        (
            "a".into(),
            json!({"name":"lib","version":"1.0.0","publishConfig":{"directory":"dist"}}),
        ),
        ("b".into(), json!({"name":"lib","version":"1.2.0"})),
        ("c".into(), json!({"name":"lib","version":"1.2.0"})),
    ]);
    let mut input = json!({"lockfileVersion":"9.0","importers":{
        ".":{}, "apps/web":{"dependencies":{"alias":{"specifier":"workspace:lib@^1","version":"link:../../a/dist"}}},
        "a":{"publishDirectory":"dist"}, "b":{}, "c":{}
    }});
    let config =
        WorkspaceConfig::from_pnpm_version(&json!({}), &"12.31.0".parse().unwrap()).unwrap();
    let ctx = RepairContext {
        manifests: &manifests,
        configuration: &config,
        patches: &BTreeMap::new(),
        parents: &[],
        registry: None,
        no_orphans: false,
    };
    // Both the importer pass and the contextual donor see the recorded link.
    // A fresh lookup would fail because two directories offer the highest version.
    let result = repair(&input.to_string(), &ctx).unwrap();
    let deps = &result.project().unwrap()["importers"]["apps/web"]["dependencies"];
    assert_eq!(deps["alias"]["version"], "link:../../a/dist");
    assert_eq!(deps["added"]["version"], "link:local");
    let mut moved = input.clone();
    let web = &mut moved["importers"]["apps/web"];
    web["devDependencies"] = web.as_object_mut().unwrap().remove("dependencies").unwrap();
    assert!(
        repair(&moved.to_string(), &ctx)
            .unwrap()
            .documents_equal(&result)
    );
    input["importers"]["apps/web"]["dependencies"]["alias"]["version"] = json!("link:../../a");
    assert!(matches!(repair(&input.to_string(), &ctx),
        Err(locksmith::LockfileError::ResolutionRequired { message, .. })
            if message.contains("lib@1.2.0") && message.contains("b, c")));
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
    let context = RepairContext {
        manifests: &manifests,
        configuration: &WorkspaceConfig::default(),
        patches: &BTreeMap::new(),
        parents: &[],
        registry: None,
        no_orphans: false,
    };
    for app in [
        json!({}),
        json!({"dependencies":{"root-lib":{"specifier":"workspace:*"}}}),
    ] {
        let input = json!({"lockfileVersion": "9.0", "importers": {".": {}, "packages/app": app}});
        let repaired = repair(&input.to_string(), &context).unwrap();
        assert_eq!(
            repaired.project().unwrap()["importers"]["packages/app"]["dependencies"]["root-lib"],
            json!({"specifier": "workspace:*", "version": "link:../.."})
        );
    }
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

#[test]
fn fixed_link_repair_follows_only_the_final_reachable_graph() {
    let target = "link:vendor/real(1)";
    let rules = json!({"host>leaf":target,"leaf>child":"link:vendor/new-child"});
    let cfg = WorkspaceConfig::from_pnpm_version(
        &json!({"overrides":rules}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    let context = RepairContext {
        manifests: &BTreeMap::from([(".".into(), json!({"dependencies":{"host":"6.0.0"}}))]),
        configuration: &cfg,
        patches: &BTreeMap::new(),
        parents: &[],
        registry: None,
        no_orphans: false,
    };
    let outside = json!({"dependencies":{"missing":"99.0.0"}});
    let old_leaf = json!({"dependencies":{"child":"link:vendor/old-child"}});
    let base = json!({"lockfileVersion":"9.0","overrides":rules,
        "importers":{".":{"dependencies":{"host":{"specifier":"6.0.0","version":"6.0.0"}}}},
        "packages":{"host@6.0.0":{"resolution":{}},"leaf@3.0.0":{"resolution":{}},"outside@1.0.0":{"resolution":{}}},
        "snapshots":{"host@6.0.0":{"optionalDependencies":{"leaf":target}},"leaf@3.0.0":old_leaf,"outside@1.0.0":outside}
    });
    let healthy = base.to_string();
    assert_eq!(
        repair(&healthy, &context)
            .unwrap()
            .to_yaml(Default::default())
            .unwrap(),
        healthy
    );
    for (pin, retains_old_release) in [
        ("link:vendor/real", true),
        ("3.0.0", true),
        ("3.0.0", false),
    ] {
        let mut damaged = base.clone();
        damaged["snapshots"]["host@6.0.0"]["optionalDependencies"]["leaf"] = json!(pin);
        damaged["importers"]["removed-workspace"] =
            json!({"dependencies":{"missing":{"specifier":"99.0.0","version":"99.0.0"}}});
        if !retains_old_release {
            for section in ["packages", "snapshots"] {
                damaged[section]
                    .as_object_mut()
                    .unwrap()
                    .remove("leaf@3.0.0");
            }
        }
        let output = repair(&damaged.to_string(), &context).unwrap();
        let doc = output.project().unwrap();
        assert_eq!(
            doc["snapshots"]["host@6.0.0"]["optionalDependencies"]["leaf"],
            target
        );
        assert_eq!(doc["snapshots"]["outside@1.0.0"], outside);
        assert!(doc["importers"].get("removed-workspace").is_none());
        assert_eq!(
            doc["snapshots"].get("leaf@3.0.0"),
            retains_old_release.then_some(&old_leaf)
        );
        assert_eq!(
            doc["packages"].get("leaf@3.0.0"),
            retains_old_release.then_some(&base["packages"]["leaf@3.0.0"])
        );
        let text = output.to_yaml(Default::default()).unwrap();
        assert_eq!(
            repair(&text, &context)
                .unwrap()
                .to_yaml(Default::default())
                .unwrap(),
            text
        );
    }
    let mut missing_parent = base.clone();
    missing_parent["packages"]
        .as_object_mut()
        .unwrap()
        .remove("host@6.0.0");
    assert!(repair(&missing_parent.to_string(), &context).is_err());
    let mut missing_child = base.clone();
    missing_child["snapshots"]["host@6.0.0"]["dependencies"] =
        json!({"child":"file:vendor/child.tgz"});
    missing_child["snapshots"]["child@file:vendor/child.tgz"] = json!({});
    assert!(repair(&missing_child.to_string(), &context).is_err());
    let other_rules = json!({"other>leaf":target});
    let other_config = WorkspaceConfig::from_pnpm_version(
        &json!({"overrides":other_rules}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    let mut other = base.clone();
    other["overrides"] = other_rules;
    other["snapshots"]["host@6.0.0"]["optionalDependencies"]["leaf"] = json!("link:vendor/real");
    let unchanged = repair(
        &other.to_string(),
        &RepairContext {
            configuration: &other_config,
            ..context
        },
    )
    .unwrap();
    assert_eq!(unchanged.project().unwrap(), &other);
    let mut omitted = base.clone();
    omitted["snapshots"]["host@6.0.0"] = json!({});
    assert_eq!(
        repair(&omitted.to_string(), &context)
            .unwrap()
            .project()
            .unwrap(),
        &omitted
    );
}

#[test]
fn fixed_link_repair_respects_existing_peer_bindings() {
    let target = "link:vendor/real(1)";
    let rules = json!({"host>leaf":target});
    let cfg = WorkspaceConfig::from_pnpm_version(
        &json!({"overrides":rules}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    let context = RepairContext {
        manifests: &BTreeMap::from([(".".into(), json!({"dependencies":{"host":"6.0.0"}}))]),
        configuration: &cfg,
        patches: &BTreeMap::new(),
        parents: &[],
        registry: None,
        no_orphans: false,
    };
    for (provider, accepts) in [(target, true), ("3.0.0", false)] {
        let sink = if accepts {
            "sink@1.0.0(leaf@vendor+real(1))"
        } else {
            "sink@1.0.0(leaf@3.0.0)"
        };
        let doc = json!({"lockfileVersion":"9.0","overrides":rules,
            "importers":{".":{"dependencies":{"host":{"specifier":"6.0.0","version":"6.0.0"}}}},
            "packages":{"host@6.0.0":{"resolution":{}},"sink@1.0.0":{"resolution":{},"peerDependencies":{"leaf":"*"}},"leaf@3.0.0":{"resolution":{}}},
            "snapshots":{"host@6.0.0":{"dependencies":{"raw":"link:vendor/raw","sink":sink.strip_prefix("sink@").unwrap()},"optionalDependencies":{"leaf":"3.0.0"}},
                         "leaf@3.0.0":{},sink:{"dependencies":{"leaf":provider}}}
        });
        let parent = Lockfile::parse(&doc.to_string()).unwrap();
        let parents = [(&parent, &cfg)];
        for (missing_package, missing_snapshot) in
            [(false, false), (false, true), (true, false), (true, true)]
        {
            let mut damaged = doc.clone();
            if missing_package {
                damaged["packages"]
                    .as_object_mut()
                    .unwrap()
                    .remove("sink@1.0.0");
            }
            if missing_snapshot {
                damaged["snapshots"].as_object_mut().unwrap().remove(sink);
            }
            // The old registry leaf is needed only when the surviving sink still consumes it.
            if accepts {
                for section in ["packages", "snapshots"] {
                    damaged[section]
                        .as_object_mut()
                        .unwrap()
                        .remove("leaf@3.0.0");
                }
            }
            let repaired = repair(
                &damaged.to_string(),
                &RepairContext {
                    parents: if missing_package || missing_snapshot {
                        &parents
                    } else {
                        &[]
                    },
                    ..context
                },
            );
            if accepts {
                let repaired = repaired.unwrap();
                let output = repaired.project().unwrap();
                assert_eq!(
                    output["snapshots"]["host@6.0.0"]["optionalDependencies"]["leaf"],
                    target
                );
                assert_eq!(output["snapshots"][sink], doc["snapshots"][sink]);
                assert!(output["packages"].get("leaf@3.0.0").is_none());
                assert!(output["snapshots"].get("leaf@3.0.0").is_none());
            } else {
                assert!(matches!(
                    repaired,
                    Err(locksmith::LockfileError::ResolutionRequired { path, request: None, .. })
                        if path == ["snapshots", "host@6.0.0", "leaf"]
                ));
            }
        }
        let mut missing = doc.clone();
        missing["packages"]
            .as_object_mut()
            .unwrap()
            .remove("sink@1.0.0");
        missing["snapshots"].as_object_mut().unwrap().remove(sink);
        assert!(matches!(
            repair(&missing.to_string(), &context),
            Err(locksmith::LockfileError::ResolutionRequired { path, request: Some(_), .. })
                if path == ["packages", "sink@1.0.0"]
        ));
    }
}

#[test]
fn fixed_links_replace_all_obsolete_siblings_before_checking_peer_bindings() {
    let leaf = "link:vendor/leaf";
    let sink = "link:vendor/sink";
    let rules = json!({"host>leaf":leaf, "host>sink":sink});
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"overrides":rules}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    let context = RepairContext {
        manifests: &BTreeMap::from([(".".into(), json!({"dependencies":{"host":"1.0.0"}}))]),
        configuration: &config,
        patches: &BTreeMap::new(),
        parents: &[],
        registry: None,
        no_orphans: false,
    };
    for (leaf_group, sink_group) in [
        ("dependencies", "optionalDependencies"),
        ("optionalDependencies", "dependencies"),
    ] {
        let mut doc = json!({"lockfileVersion":"9.0","overrides":rules,
            "importers":{".":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"}}}},
            "packages":{"host@1.0.0":{"resolution":{}},"sink@1.0.0":{"resolution":{},"peerDependencies":{"leaf":"*"}}},
            "snapshots":{"host@1.0.0":{leaf_group:{"leaf":"3.0.0"},sink_group:{"sink":"1.0.0(leaf@3.0.0)"}},
                         "sink@1.0.0(leaf@3.0.0)":{"dependencies":{"leaf":"3.0.0"}}}
        });
        let repaired = repair(&doc.to_string(), &context).unwrap();
        doc["snapshots"]["host@1.0.0"][leaf_group]["leaf"] = json!(leaf);
        doc["snapshots"]["host@1.0.0"][sink_group]["sink"] = json!(sink);
        assert_eq!(repaired.project().unwrap(), &doc);
    }
}

#[test]
fn fixed_link_repair_checks_the_consumers_of_a_transitive_peer() {
    let target = "link:vendor/leaf";
    let rules = json!({"host>leaf":target, "consumer>leaf:peer":target, "second>leaf:peer":target});
    let configuration = WorkspaceConfig::from_pnpm_version(
        &json!({"overrides":rules, "autoInstallPeers":false}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"host":"1.0.0"}}))]);
    let context = RepairContext {
        manifests: &manifests,
        configuration: &configuration,
        patches: &BTreeMap::new(),
        parents: &[],
        registry: None,
        no_orphans: false,
    };
    let bound = "1.0.0(leaf@vendor+leaf)";
    let bridge = format!("bridge@{bound}");
    let middle = format!("middle@{bound}");
    let second = format!("second@{bound}");
    // pnpm propagates the two outer consumers through bridge. The private
    // consumer obtains leaf@4 from shadow's own ordinary dependency.
    let lock = json!({"lockfileVersion":"9.0","overrides":rules,
        "settings":{"autoInstallPeers":false},
        "importers":{".":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "packages":{"host@1.0.0":{"resolution":{}},"bridge@1.0.0":{"resolution":{}},
            "middle@1.0.0":{"resolution":{}},"shadow@1.0.0":{"resolution":{}},"leaf@4.0.0":{"resolution":{}},
            "consumer@1.0.0":{"resolution":{},"peerDependencies":{"leaf":"*"}},
            "second@1.0.0":{"resolution":{},"peerDependencies":{"leaf":"*"}},
            "private-consumer@1.0.0":{"resolution":{},"peerDependencies":{"leaf":"*"}}},
        "snapshots":{"host@1.0.0":{"dependencies":{"bridge":bound,"leaf":target}},
            (&bridge):{"dependencies":{"consumer":bound,"middle":bound,"shadow":"1.0.0"},"transitivePeerDependencies":["leaf"]},
            (&middle):{"dependencies":{"second":bound},"transitivePeerDependencies":["leaf"]},
            (format!("consumer@{bound}")):{"dependencies":{"leaf":target}},(&second):{"dependencies":{"leaf":target}},
            "shadow@1.0.0":{"dependencies":{"leaf":"4.0.0","private-consumer":"1.0.0(leaf@4.0.0)"}},
            "private-consumer@1.0.0(leaf@4.0.0)":{"dependencies":{"leaf":"4.0.0"}},"leaf@4.0.0":{}}});
    let repair_stale = |mut doc: serde_json::Value| {
        doc["snapshots"]["host@1.0.0"]["dependencies"]["leaf"] = json!("3.0.0");
        repair(&doc.to_string(), &context)
    };
    let mut cycle = lock.clone();
    cycle["snapshots"]["host@1.0.0"]["dependencies"]["shadow"] = json!("1.0.0");
    cycle["snapshots"][&middle]["dependencies"]["bridge"] = json!(bound);
    cycle["snapshots"][&middle]["optionalDependencies"] =
        json!({"external":"link:vendor/external"});
    let mut alias = lock.clone();
    alias["snapshots"]["shadow@1.0.0"]["dependencies"] =
        json!({"local-alias":"leaf@4.0.0","private-consumer":"1.0.0(leaf@4.0.0)"});
    alias["snapshots"]["shadow@1.0.0"]["transitivePeerDependencies"] = json!(["leaf"]);
    let mut only_alias = alias.clone();
    only_alias["snapshots"][&bridge]["dependencies"] = json!({"shadow":"1.0.0"});
    // With no outer consumer, pnpm records the locally supplied version on bridge.
    let local = "1.0.0(leaf@4.0.0)";
    let mut local_identity = only_alias.clone();
    let body = local_identity["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove(&bridge)
        .unwrap();
    local_identity["snapshots"][format!("bridge@{local}")] = body;
    local_identity["snapshots"]["host@1.0.0"]["dependencies"]["bridge"] = json!(local);
    for expected in [&lock, &cycle, &alias, &local_identity] {
        let result = repair_stale(expected.clone()).unwrap();
        assert_eq!(result.project(), Some(expected));
    }
    let mut wrong = lock.clone();
    wrong["snapshots"][&middle]["dependencies"]["second"] = json!("1.0.0(leaf@4.0.0)");
    wrong["snapshots"]["second@1.0.0(leaf@4.0.0)"] = json!({"dependencies":{"leaf":"4.0.0"}});
    let mut missing = lock.clone();
    missing["snapshots"][&second]["dependencies"] = json!({});
    let mut contradictory = lock.clone();
    contradictory["snapshots"][&second]["optionalDependencies"] = json!({"leaf":"4.0.0"});
    let mut outside = alias.clone();
    outside["snapshots"][&middle]["dependencies"]["private-consumer"] = json!("1.0.0(leaf@4.0.0)");
    let mut borrowed = alias.clone();
    borrowed["packages"]["shadow@1.0.0"]["peerDependencies"] = json!({"local-alias":"*"});
    let mut forged = local_identity;
    forged["snapshots"]["shadow@1.0.0"]["dependencies"]["private-consumer"] = json!(bound);
    forged["snapshots"][format!("private-consumer@{bound}")] =
        json!({"dependencies":{"leaf":target}});
    let mut false_spelling = alias.clone();
    false_spelling["snapshots"]["local-alias@leaf@4.0.0"] = json!({});
    false_spelling["packages"]["local-alias@leaf@4.0.0"] = json!({"resolution":{}});
    let mut lookalike = alias.clone();
    lookalike["snapshots"]["shadow@1.0.0"]["dependencies"]["local-alias"] =
        json!("leaf-extra@4.0.0");
    lookalike["packages"]["leaf-extra@4.0.0"] = json!({"resolution":{}});
    lookalike["snapshots"]["leaf-extra@4.0.0"] = json!({});
    let mut ambiguous = alias;
    ambiguous["snapshots"]["shadow@1.0.0"]["dependencies"]["second-alias"] = json!("leaf@5.0.0");
    ambiguous["packages"]["leaf@5.0.0"] = json!({"resolution":{}});
    ambiguous["snapshots"]["leaf@5.0.0"] = json!({});
    let mut shadowed = lock;
    shadowed["snapshots"][&bridge]["dependencies"] = json!({"shadow":"1.0.0","consumer":bound});
    shadowed["packages"]["bridge@1.0.0"]["peerDependencies"] = json!({"consumer":"*"});
    shadowed["snapshots"]["shadow@1.0.0"]["transitivePeerDependencies"] = json!(["leaf"]);
    shadowed["snapshots"]["shadow@1.0.0"]["dependencies"]["leaf"] = json!(target);
    for doc in [
        wrong,
        only_alias,
        missing,
        contradictory,
        shadowed,
        outside,
        borrowed,
        forged,
        false_spelling,
        lookalike,
        ambiguous,
    ] {
        assert!(matches!(
            repair_stale(doc),
            Err(locksmith::LockfileError::ResolutionRequired { path, request: None, .. })
                if path == ["snapshots", "host@1.0.0", "leaf"]
        ));
    }
}

#[test]
fn fixed_link_repair_verifies_instance_keys_and_children_of_a_peer_consumer() {
    let target = "link:vendor/leaf";
    let rules = json!({"host>leaf":target,"first>leaf:peer":target,"second>leaf:peer":target});
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"overrides":rules,"autoInstallPeers":false}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"host":"1.0.0","another-host":"npm:host@2.0.0"}}),
    )]);
    let context = RepairContext {
        manifests: &manifests,
        configuration: &config,
        patches: &BTreeMap::new(),
        parents: &[],
        registry: None,
        no_orphans: false,
    };
    // pnpm 12 encodes the same provider as a token or as its truncated SHA-256
    // digest when peersSuffixMaxLength is 1.
    let token = "1.0.0(leaf@vendor+leaf)";
    let hash = "1.0.0(ca5ac1bdc300c5a65fa2e19d5ebbd60b)";
    for (bridge, first, second, pin, accepts) in [
        (token, token, token, target, true),
        (hash, hash, hash, target, true),
        ("1.0.0(leaf@3.0.0)", token, token, target, false),
        (
            "1.0.0(00000000000000000000000000000000)",
            hash,
            hash,
            target,
            false,
        ),
        ("1.0.0(other@1.0.0)", token, token, target, false),
        (token, "1.0.0(leaf@3.0.0)", token, target, false),
        (token, token, "1.0.0(leaf@4.0.0)", "4.0.0", false),
    ] {
        let mut lock = json!({"lockfileVersion":"9.0","overrides":rules,"settings":{"autoInstallPeers":false},
            "importers":{".":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"},"another-host":{"specifier":"npm:host@2.0.0","version":"host@2.0.0"}}}},
            "packages":{"host@1.0.0":{"resolution":{}},"host@2.0.0":{"resolution":{}},"bridge@1.0.0":{"resolution":{}},"first@1.0.0":{"resolution":{},"peerDependencies":{"leaf":"*"}},"second@1.0.0":{"resolution":{},"peerDependencies":{"leaf":"*"}},"leaf@4.0.0":{"resolution":{}}},
            "snapshots":{"host@1.0.0":{"dependencies":{"bridge":bridge,"leaf":"3.0.0"}},"host@2.0.0":{"dependencies":{"bridge":bridge,"leaf":"3.0.0"}},
                (format!("bridge@{bridge}")):{"dependencies":{"first":first},"transitivePeerDependencies":["leaf"]},
                (format!("first@{first}")):{"dependencies":{"leaf":target,"second":second}},
                (format!("second@{second}")):{"dependencies":{"leaf":pin}},"leaf@4.0.0":{}}});
        let result = repair(&lock.to_string(), &context);
        if accepts {
            lock["snapshots"]["host@1.0.0"]["dependencies"]["leaf"] = json!(target);
            lock["snapshots"]["host@2.0.0"]["dependencies"]["leaf"] = json!(target);
            assert_eq!(result.unwrap().project(), Some(&lock));
        } else {
            assert!(
                matches!(result,Err(locksmith::LockfileError::ResolutionRequired {path, request:None,..}) if path==["snapshots","host@1.0.0","leaf"])
            );
        }
    }
}

#[test]
fn fixed_link_repair_selects_the_highest_local_registry_alias() {
    let target = "link:vendor/leaf";
    let rules = json!({"host>leaf":target, "shared>leaf:peer":target});
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"overrides":rules,"autoInstallPeers":false}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    let context = RepairContext {
        manifests: &BTreeMap::from([(".".into(), json!({"dependencies":{"host":"1.0.0"}}))]),
        configuration: &config,
        patches: &BTreeMap::new(),
        parents: &[],
        registry: None,
        no_orphans: false,
    };
    // pnpm 12 selects the higher published version under either alias spelling.
    // The bridge and its consumer both retain that instance in the native lock.
    let selected = "1.0.0(leaf@5.0.0)";
    let bridge = format!("bridge@{selected}");
    let shared = format!("shared@{selected}");
    let mut doc = json!({"lockfileVersion":"9.0","overrides":rules,"settings":{"autoInstallPeers":false},
        "importers":{".":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "packages":{"host@1.0.0":{"resolution":{}},"bridge@1.0.0":{"resolution":{}},
            "shared@1.0.0":{"resolution":{},"peerDependencies":{"leaf":"*"}},
            "leaf@4.0.0":{"resolution":{}},"leaf@5.0.0":{"resolution":{}}},
        "snapshots":{"host@1.0.0":{"dependencies":{"bridge":selected,"leaf":target}},
            (&bridge):{"dependencies":{"left":"leaf@4.0.0","right":"leaf@5.0.0","shared":selected},"transitivePeerDependencies":["leaf"]},
            (&shared):{"dependencies":{"leaf":"5.0.0"}},"leaf@4.0.0":{},"leaf@5.0.0":{}}});
    let repair_stale = |mut lock: serde_json::Value| {
        lock["snapshots"]["host@1.0.0"]["dependencies"]["leaf"] = json!("3.0.0");
        repair(&lock.to_string(), &context)
    };
    for (left, right) in [("leaf@4.0.0", "leaf@5.0.0"), ("leaf@5.0.0", "leaf@4.0.0")] {
        doc["snapshots"][&bridge]["dependencies"]["left"] = json!(left);
        doc["snapshots"][&bridge]["dependencies"]["right"] = json!(right);
        assert_eq!(repair_stale(doc.clone()).unwrap().project(), Some(&doc));
    }
    // Equal release versions in distinct physical instances and a file source
    // have no unique registry winner.
    for (other, release) in [
        ("leaf@5.0.0(extra@1.0.0)", "leaf@5.0.0"),
        ("leaf@file:vendor/leaf.tgz", "leaf@file:vendor/leaf.tgz"),
    ] {
        let mut ambiguous = doc.clone();
        ambiguous["packages"][release]["resolution"] = json!({});
        ambiguous["snapshots"][other] = json!({});
        ambiguous["snapshots"][&bridge]["dependencies"]["right"] = json!(other);
        assert!(matches!(repair_stale(ambiguous),
            Err(locksmith::LockfileError::ResolutionRequired { path, request: None, .. })
                if path == ["snapshots", "host@1.0.0", "leaf"]
        ));
    }
}

#[test]
fn fixed_link_repair_preserves_unused_aliases_of_different_peer_instances() {
    let link = "link:vendor/leaf";
    let rules = json!({"host>leaf":link,"sibling>leaf:prod":link,"sibling>leaf:peer":link});
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"overrides":rules,"autoInstallPeers":false}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    let context = RepairContext {
        manifests: &BTreeMap::from([(
            ".".into(),
            json!({"dependencies":{"host":"1.0.0","mate":"1.0.0"}}),
        )]),
        configuration: &config,
        patches: &BTreeMap::new(),
        parents: &[],
        registry: None,
        no_orphans: false,
    };
    let parent = "1.0.0(mate@1.0.0)";
    let host = format!("host@{parent}");
    let sibling = format!("sibling@{parent}");
    let left = "leaf@5.0.0(mate@1.0.0)";
    let right = "leaf@5.0.0(mate@2.0.0)";
    let mut doc = json!({"lockfileVersion":"9.0","overrides":rules,"settings":{"autoInstallPeers":false},
        "importers":{".":{"dependencies":{"host":{"specifier":"1.0.0","version":parent},"mate":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "packages":{"host@1.0.0":{"resolution":{}},"sibling@1.0.0":{"resolution":{},"peerDependencies":{"leaf":"*"}},
            "leaf@5.0.0":{"resolution":{},"peerDependencies":{"mate":"*"}},"mate@1.0.0":{"resolution":{}},"mate@2.0.0":{"resolution":{}}},
        "snapshots":{(&host):{"dependencies":{"sibling":parent,"leaf":link},"transitivePeerDependencies":["mate"]},
            (&sibling):{"dependencies":{"leaf":link,"left":left,"right":right},"transitivePeerDependencies":["mate"]},
            (left):{"dependencies":{"mate":"1.0.0"}},(right):{"dependencies":{"mate":"2.0.0"}},"mate@1.0.0":{},"mate@2.0.0":{}}});
    let expected = doc.clone();
    doc["snapshots"][&host]["dependencies"]["leaf"] = json!("3.0.0");
    assert_eq!(
        repair(&doc.to_string(), &context).unwrap().project(),
        Some(&expected)
    );

    doc["snapshots"][&sibling]["dependencies"]["leaf"] = json!("5.0.0(mate@1.0.0)");
    assert!(matches!(repair(&doc.to_string(), &context),
        Err(locksmith::LockfileError::ResolutionRequired { path, request: None, .. })
        if path == ["snapshots", &host, "leaf"]));
}

#[test]
fn fixed_link_repair_checks_which_aliases_the_runner_treats_as_peer_providers() {
    let link = "link:vendor/leaf";
    let rules = json!({"host>leaf":link});
    let settings = json!({"overrides":rules,"autoInstallPeers":false});
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"host":"1.0.0","holder":"1.0.0"}}),
    )]);
    for (runner, peers, metadata, partial, accepted) in [
        (Some("9.15.9"), json!({}), json!({}), false, Some(link)),
        (
            Some("10.34.9"),
            json!({"left":"*"}),
            json!({}),
            false,
            Some("4.0.0"),
        ),
        (
            Some("11.7.0"),
            json!({}),
            json!({"right":{"optional":true}}),
            false,
            Some("5.0.0"),
        ),
        (Some("11.8.0"), json!({}), json!({}), false, Some("5.0.0")),
        (Some("12.0.0"), json!({}), json!({}), false, Some("5.0.0")),
        (Some("10.34.9"), json!({"left":"*"}), json!({}), true, None),
        (None, json!({}), json!({}), false, None),
        (
            None,
            json!({"left":"*","right":"*"}),
            json!({}),
            true,
            Some("5.0.0"),
        ),
    ] {
        let config = runner
            .map_or_else(
                || WorkspaceConfig::from_pnpm(&settings),
                |v| WorkspaceConfig::from_pnpm_version(&settings, &v.parse().unwrap()),
            )
            .unwrap();
        let context = RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: false,
        };
        for pin in [link, "4.0.0", "5.0.0"] {
            let token = if pin == link { "vendor+leaf" } else { pin };
            let selected = format!("1.0.0(leaf@{token})");
            let mut doc = json!({"lockfileVersion":"9.0","overrides":rules,"settings":{"autoInstallPeers":false},
                "importers":{".":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"},"holder":{"specifier":"1.0.0","version":"1.0.0"}}}},
                "packages":{"host@1.0.0":{"resolution":{}},"bridge@1.0.0":{"resolution":{}},
                    "holder@1.0.0":{"resolution":{},"peerDependencies":peers,"peerDependenciesMeta":metadata},
                    "inactive@1.0.0":{"resolution":{},"peerDependencies":{"right":"*"}},
                    "shared@1.0.0":{"resolution":{},"peerDependencies":{"leaf":"*"}},
                    "leaf@4.0.0":{"resolution":{}},"leaf@5.0.0":{"resolution":{}}},
                "snapshots":{"host@1.0.0":{"dependencies":{"bridge":selected,"leaf":"3.0.0"}},
                    (format!("bridge@{selected}")):{"dependencies":{"left":"leaf@4.0.0","right":"leaf@5.0.0","shared":selected},"transitivePeerDependencies":["leaf"]},
                    (format!("shared@{selected}")):{"dependencies":{"leaf":pin}},"leaf@4.0.0":{},"leaf@5.0.0":{},"holder@1.0.0":{},"inactive@1.0.0":{}}});
            // The retained orphan cannot activate right. A second project can
            // activate it only when that project belongs to the checked scope.
            if partial {
                doc["importers"]["other"] =
                    json!({"dependencies":{"inactive":{"specifier":"1.0.0","version":"1.0.0"}}});
            }
            let output = repair(&doc.to_string(), &context);
            if accepted == Some(pin) {
                doc["importers"].as_object_mut().unwrap().remove("other");
                doc["snapshots"]["host@1.0.0"]["dependencies"]["leaf"] = json!(link);
                assert_eq!(output.unwrap().project(), Some(&doc));
            } else {
                assert!(
                    matches!(output, Err(locksmith::LockfileError::ResolutionRequired { path, request: None, .. })
                    if path == ["snapshots","host@1.0.0","leaf"]),
                    "{runner:?} {pin}"
                );
            }
        }
    }
}

#[test]
fn a_peer_named_patch_hash_still_constrains_the_snapshot() {
    let rules = json!({"host>patch_hash":"link:vendor/patch_hash"});
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"overrides":rules,"autoInstallPeers":false}),
        &"11.28.12".parse().unwrap(),
    )
    .unwrap();
    let context = RepairContext {
        manifests: &BTreeMap::from([(".".into(), json!({"dependencies":{"host":"1.0.0"}}))]),
        configuration: &config,
        patches: &BTreeMap::new(),
        parents: &[],
        registry: None,
        no_orphans: false,
    };
    let consumer = "1.0.0(patch_hash@4.0.0)";
    for claim in ["4.0.0", "5.0.0"] {
        let bridge = format!("1.0.0(patch_hash@{claim})");
        let lock = json!({"lockfileVersion":"9.0","overrides":rules,"settings":{"autoInstallPeers":false},
            "importers":{".":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"}}}},
            "packages":{"host@1.0.0":{"resolution":{}},"bridge@1.0.0":{"resolution":{}},
                "consumer@1.0.0":{"resolution":{},"peerDependencies":{"patch_hash":"*"}},"patch_hash@4.0.0":{"resolution":{}}},
            "snapshots":{"host@1.0.0":{"dependencies":{"patch_hash":"3.0.0","bridge":bridge}},
                (format!("bridge@{bridge}")):{"dependencies":{"alias":"patch_hash@4.0.0","consumer":consumer},"transitivePeerDependencies":["patch_hash"]},
                (format!("consumer@{consumer}")):{"dependencies":{"patch_hash":"4.0.0"}},"patch_hash@4.0.0":{}}});
        let outcome = repair(&lock.to_string(), &context);
        if claim == "4.0.0" {
            let mut expected = lock;
            expected["snapshots"]["host@1.0.0"]["dependencies"]["patch_hash"] =
                json!("link:vendor/patch_hash");
            assert_eq!(outcome.unwrap().project(), Some(&expected));
        } else {
            assert!(
                matches!(outcome, Err(locksmith::LockfileError::ResolutionRequired { path, request: None, .. })
                if path == ["snapshots","host@1.0.0","patch_hash"])
            );
        }
    }
}

#[test]
fn fixed_link_repair_requires_evidence_for_an_unrecorded_extension_peer() {
    let link = "link:vendor/leaf";
    let rules = json!({"host>leaf":link});
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"overrides":rules,"autoInstallPeers":false,"packageExtensions":{"holder@1":{"peerDependencies":{"left":"*"}}}}),
        &"10.34.9".parse().unwrap(),
    ).unwrap();
    let context = RepairContext {
        manifests: &BTreeMap::from([(
            ".".into(),
            json!({"dependencies":{"host":"1.0.0","holder":"1.0.0"}}),
        )]),
        configuration: &config,
        patches: &BTreeMap::new(),
        parents: &[],
        registry: None,
        no_orphans: false,
    };
    for (token, pin, recorded) in [
        ("4.0.0", "4.0.0", true),
        ("4.0.0", "4.0.0", false),
        ("vendor+leaf", link, false),
    ] {
        let selected = format!("1.0.0(leaf@{token})");
        // pnpm 10.34.9 records this checksum for the extension above. Its
        // scope can use left only when the matching declaration is recorded.
        let mut doc = json!({"lockfileVersion":"9.0","overrides":rules,"settings":{"autoInstallPeers":false},
            "packageExtensionsChecksum":"sha256-ZQB8Skw7py4kWeAmmb+CmFB3Sb8mT5moMGywbJhRJVk=",
            "importers":{".":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"},"holder":{"specifier":"1.0.0","version":"1.0.0"}}}},
            "packages":{"host@1.0.0":{"resolution":{}},"holder@1.0.0":{"resolution":{}},"bridge@1.0.0":{"resolution":{}},
                "shared@1.0.0":{"resolution":{},"peerDependencies":{"leaf":"*"}},"leaf@4.0.0":{"resolution":{}},"leaf@5.0.0":{"resolution":{}}},
            "snapshots":{"host@1.0.0":{"dependencies":{"bridge":selected,"leaf":"3.0.0"}},"holder@1.0.0":{},
                (format!("bridge@{selected}")):{"dependencies":{"left":"leaf@4.0.0","right":"leaf@5.0.0","shared":selected},"transitivePeerDependencies":["leaf"]},
                (format!("shared@{selected}")):{"dependencies":{"leaf":pin}},"leaf@4.0.0":{},"leaf@5.0.0":{}}});
        if recorded {
            doc["packages"]["holder@1.0.0"]["peerDependencies"] = json!({"left":"*"});
        }
        let output = repair(&doc.to_string(), &context);
        if recorded {
            doc["snapshots"]["host@1.0.0"]["dependencies"]["leaf"] = json!(link);
            assert_eq!(output.unwrap().project(), Some(&doc));
        } else {
            assert!(
                matches!(output, Err(locksmith::LockfileError::ResolutionRequired { path, request: None, .. })
                if path == ["snapshots","host@1.0.0","leaf"])
            );
        }
    }
}

#[test]
fn fixed_link_repair_validates_only_owners_retained_after_extensions() {
    use sha2::{Digest, Sha256};

    let link = "link:vendor/leaf";
    let rules = json!({"container>host":"2.0.0","host>leaf":link});
    // These snapshot records occur together in the earlier native install.
    // The final container override moves its host to 2.0.0.
    let doc = json!({"lockfileVersion":"9.0","overrides":rules,"settings":{"autoInstallPeers":false},
        "packageExtensionsChecksum":"sha256-9Y2vtrD2PRDDsr16XQ5YgW+tME1mHilIAwQHn7Kkqwc=",
        "importers":{".":{"dependencies":{"container":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "packages":{"container@1.0.0":{"resolution":{}},"host@1.0.0":{"resolution":{}},"host@2.0.0":{"resolution":{"integrity":"sha512-host-two"}},
            "shared@1.0.0":{"resolution":{},"peerDependencies":{"leaf":"*"}},"leaf@3.0.0":{"resolution":{}}},
        "snapshots":{"container@1.0.0":{"dependencies":{"host":"1.0.0"}},"host@2.0.0":{},"leaf@3.0.0":{},
            "host@1.0.0":{"dependencies":{"leaf":"3.0.0","shared":"1.0.0(leaf@3.0.0)"}},
            "shared@1.0.0(leaf@3.0.0)":{"dependencies":{"leaf":"3.0.0"}}}});
    for runner in ["10.34.9", "11.28.12"] {
        let config = WorkspaceConfig::from_pnpm_version(
            &json!({"overrides":rules,"autoInstallPeers":false,"packageExtensions":{"container@1":{"dependencies":{"host":"1.0.0"}}}}),
            &runner.parse().unwrap(),
        ).unwrap();
        let manifests =
            BTreeMap::from([(".".into(), json!({"dependencies":{"container":"1.0.0"}}))]);
        let context = RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: true,
        };
        let repaired = repair(&doc.to_string(), &context).unwrap();
        let output = repaired.project().unwrap();
        assert_eq!(
            output["snapshots"],
            json!({"container@1.0.0":{"dependencies":{"host":"2.0.0"}},"host@2.0.0":{}})
        );
        assert_eq!(
            output["packages"],
            json!({"container@1.0.0":{"resolution":{}},"host@2.0.0":{"resolution":{"integrity":"sha512-host-two"}}})
        );

        let keep = RepairContext {
            no_orphans: false,
            ..context
        };
        for (previous, retained) in [
            ("3.0.0", "3.0.0"),
            ("link:vendor/original", "link:vendor/original"),
            ("9.0.0", link),
        ] {
            let mut input = doc.clone();
            input["snapshots"]["host@1.0.0"]["dependencies"]["leaf"] = json!(previous);
            let mut expected = input.clone();
            expected["snapshots"]["container@1.0.0"]["dependencies"]["host"] = json!("2.0.0");
            expected["snapshots"]["host@1.0.0"]["dependencies"]["leaf"] = json!(retained);
            assert_eq!(
                repair(&input.to_string(), &keep).unwrap().project(),
                Some(&expected)
            );
        }

        let directory = "leaf@file:vendor/leaf";
        let archive = "leaf@file:vendor/old.tgz";
        for (reference, release, resolution, retained) in [
            (
                "file:vendor/old.tgz",
                archive,
                json!({"tarball":"file:vendor/old.tgz"}),
                true,
            ),
            (
                "file:vendor/old.tgz",
                archive,
                json!({"tarball":"file:vendor/different.tgz"}),
                false,
            ),
            (
                "file:vendor/leaf",
                directory,
                json!({"type":"directory","directory":"vendor/leaf"}),
                true,
            ),
            (
                "file:vendor/leaf",
                directory,
                json!({"type":"directory","directory":"vendor/other"}),
                false,
            ),
            // pnpm 10 and 11 omit trailing groups from the package key,
            // including parentheses that are part of the directory name.
            (
                "file:vendor/leaf(1)",
                directory,
                json!({"type":"directory","directory":"vendor/leaf(1)"}),
                true,
            ),
            (
                "file:vendor/leaf(1)",
                directory,
                json!({"type":"directory","directory":"vendor/leaf"}),
                false,
            ),
            (
                "file:vendor/leaf(mate@1.0.0)",
                directory,
                json!({"type":"directory","directory":"vendor/leaf(mate@1.0.0)"}),
                true,
            ),
            (
                "file:vendor/leaf(mate@1.0.0)",
                directory,
                json!({"type":"directory","directory":"vendor/leaf"}),
                false,
            ),
        ] {
            let mut input = doc.clone();
            let key = format!("leaf@{reference}");
            input["snapshots"]["host@1.0.0"]["dependencies"]["leaf"] = json!(reference);
            input["snapshots"][&key] = json!({});
            input["packages"][release] = json!({"version":"3.0.0","resolution":resolution});
            let output = repair(&input.to_string(), &keep).unwrap();
            assert_eq!(
                output.project().unwrap()["snapshots"]["host@1.0.0"]["dependencies"]["leaf"],
                if retained { reference } else { link },
                "{runner}: {reference}, {resolution}"
            );
        }

        // pnpm strips a trailing literal group from the release key. The same
        // key can therefore hold the metadata of a different downloaded file.
        let url = "https://example.org/assets@scope/previous.tgz(1)";
        let other = "https://example.org/assets@scope/previous.tgz(2)";
        let bare = "https://example.org/assets@scope/previous.tgz";
        let literal_peer = format!("{bare}(mate@1.0.0)");
        let peer_instance = format!("{url}(mate@1.0.0)");
        let patch_peer = format!("{url}(patch_hash@1.0.0)");
        let digest = Sha256::digest("mate@1.0.0");
        let hashed_peer = format!(
            "{url}({})",
            digest[..16]
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
        for (reference, recorded_url, peer_pin, expected) in [
            (url, Some(url), None, url),
            (
                literal_peer.as_str(),
                Some(literal_peer.as_str()),
                None,
                literal_peer.as_str(),
            ),
            (literal_peer.as_str(), Some(bare), None, link),
            (
                peer_instance.as_str(),
                Some(url),
                Some(("mate", "1.0.0")),
                peer_instance.as_str(),
            ),
            (
                peer_instance.as_str(),
                Some(url),
                Some(("mate", "2.0.0")),
                link,
            ),
            (
                patch_peer.as_str(),
                Some(url),
                Some(("patch_hash", "1.0.0")),
                patch_peer.as_str(),
            ),
            (
                patch_peer.as_str(),
                Some(url),
                Some(("patch_hash", "2.0.0")),
                link,
            ),
            (
                hashed_peer.as_str(),
                Some(url),
                Some(("mate", "1.0.0")),
                hashed_peer.as_str(),
            ),
            (hashed_peer.as_str(), Some(url), None, link),
            (url, Some(other), None, link),
            (url, None, None, link),
        ] {
            let mut input = doc.clone();
            let snapshot = format!("leaf@{reference}");
            let release = "leaf@https://example.org/assets@scope/previous.tgz";
            input["snapshots"]["host@1.0.0"]["dependencies"]["leaf"] = json!(reference);
            input["snapshots"][&snapshot] = json!({});
            input["packages"][release] = json!({"version":"3.0.0","resolution":{}});
            if let Some(recorded_url) = recorded_url {
                input["packages"][release]["resolution"]["tarball"] = json!(recorded_url);
            }
            if let Some((name, peer_pin)) = peer_pin {
                let peer = format!("{name}@{peer_pin}");
                input["packages"][release]["peerDependencies"] = json!({ name:"*" });
                input["snapshots"][&snapshot]["dependencies"] = json!({ name:peer_pin });
                input["packages"][&peer] = json!({"resolution":{}});
                input["snapshots"][&peer] = json!({});
            }
            let output = repair(&input.to_string(), &keep).unwrap();
            assert_eq!(
                output.project().unwrap()["snapshots"]["host@1.0.0"]["dependencies"]["leaf"],
                expected,
                "{runner}: reference {reference}, recorded URL {recorded_url:?}, peer {peer_pin:?}"
            );
        }

        let patch = "diff --git a/index.js b/index.js\n";
        let hash = format!("{:x}", Sha256::digest(patch));
        let patch_path = "patches/leaf.patch";
        let patched = format!("{bare}(patch_hash={hash})");
        let snapshot = format!("leaf@{patched}");
        let mut input = doc.clone();
        input["snapshots"]["host@1.0.0"]["dependencies"]["leaf"] = json!(patched);
        input["packages"][format!("leaf@{bare}")] =
            json!({"version":"3.2.0","resolution":{"tarball":bare}});
        input["snapshots"][&snapshot] = json!({});
        let unverified = repair(&input.to_string(), &keep).unwrap();
        assert_eq!(
            unverified.project().unwrap()["snapshots"]["host@1.0.0"]["dependencies"]["leaf"],
            link
        );
        let record = if runner == "10.34.9" {
            json!({"hash":hash,"path":patch_path})
        } else {
            json!(hash)
        };
        input["patchedDependencies"] = json!({"leaf@3.2.0":record});
        let patched_config = WorkspaceConfig::from_pnpm_version(
            &json!({"overrides":rules,"autoInstallPeers":false,
                "packageExtensions":{"container@1":{"dependencies":{"host":"1.0.0"}}},
                "patchedDependencies":{"leaf@3.2.0":patch_path}}),
            &runner.parse().unwrap(),
        )
        .unwrap();
        let patches = BTreeMap::from([(patch_path.into(), patch.into())]);
        let verified = repair(
            &input.to_string(),
            &RepairContext {
                configuration: &patched_config,
                patches: &patches,
                ..keep
            },
        )
        .unwrap();
        assert_eq!(
            verified.project().unwrap()["snapshots"]["host@1.0.0"]["dependencies"]["leaf"],
            patched
        );

        for only_record in ["snapshots", "packages"] {
            let mut incomplete = doc.clone();
            incomplete["snapshots"]["host@1.0.0"]["dependencies"]["leaf"] = json!("9.0.0");
            incomplete[only_record]["leaf@9.0.0"] = json!({});
            let output = repair(&incomplete.to_string(), &keep).unwrap();
            assert_eq!(
                output.project().unwrap()["snapshots"]["host@1.0.0"]["dependencies"]["leaf"],
                link
            );
        }

        // An owner recovered from a parent did not appear in the original
        // workspace lock, so it has no recorded edge to restore.
        let donor = Lockfile::try_from(doc.to_string()).unwrap();
        let mut missing = doc.clone();
        missing["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove("host@1.0.0");
        let parents = [(&donor, &config)];
        let from_parent = RepairContext {
            parents: &parents,
            ..keep
        };
        let recovered = repair(&missing.to_string(), &from_parent).unwrap();
        assert_eq!(
            recovered.project().unwrap()["snapshots"]["host@1.0.0"]["dependencies"]["leaf"],
            link
        );

        // The same stale host now has an independent importer. Its sibling still
        // consumes the earlier registry peer and cannot vouch for the fixed link.
        let mut input = doc.clone();
        input["importers"]["."]["dependencies"]["archive"] =
            json!({"specifier":"npm:host@1.0.0","version":"host@1.0.0"});
        let mut retained_manifests = manifests.clone();
        retained_manifests.get_mut(".").unwrap()["dependencies"]["archive"] =
            json!("npm:host@1.0.0");
        let context = RepairContext {
            manifests: &retained_manifests,
            ..context
        };
        assert!(matches!(repair(&input.to_string(), &context),
            Err(locksmith::LockfileError::ResolutionRequired { path, request: None, .. })
            if path == ["snapshots", "host@1.0.0", "leaf"]));
    }
}

#[test]
fn fixed_link_repair_rejects_malformed_evidence_from_a_patched_release() {
    use md5::Md5;
    use sha2::{Digest, Sha256};

    let rules = json!({"host>leaf":"link:vendor/leaf"});
    let extensions = json!({"holder@1":{"dependencies":"malformed"}});
    let cfg = WorkspaceConfig::from_pnpm(&json!({
        "overrides":rules,"autoInstallPeers":false,"packageExtensions":extensions,
        "patchedDependencies":{"holder":"patches/holder.patch"}
    }))
    .unwrap();
    let patch = "diff --git a/index.js b/index.js\n";
    let hash = format!("{:x}", Sha256::digest(patch));
    let holder = format!("1.0.0(patch_hash={hash})");
    let context = RepairContext {
        manifests: &BTreeMap::from([(
            ".".into(),
            json!({"dependencies":{"host":"1.0.0","holder":"1.0.0"}}),
        )]),
        configuration: &cfg,
        patches: &BTreeMap::from([("patches/holder.patch".into(), patch.into())]),
        parents: &[],
        registry: None,
        no_orphans: false,
    };
    let consumer = "1.0.0(leaf@5.0.0)";
    let doc = json!({"lockfileVersion":"9.0","overrides":rules,"settings":{"autoInstallPeers":false},
        "packageExtensionsChecksum":format!("{:x}",Md5::digest(extensions.to_string())),
        "patchedDependencies":{"holder":{"hash":hash,"path":"patches/holder.patch"}},
        "importers":{".":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"},"holder":{"specifier":"1.0.0","version":holder}}}},
        "packages":{"host@1.0.0":{"resolution":{}},"holder@1.0.0":{"resolution":{},"peerDependencies":{"left":"*","right":"*"}},
            "bridge@1.0.0":{"resolution":{}},"shared@1.0.0":{"resolution":{},"peerDependencies":{"leaf":"*"}},
            "leaf@4.0.0":{"resolution":{}},"leaf@5.0.0":{"resolution":{}}},
        "snapshots":{(format!("holder@{holder}")):{},"host@1.0.0":{"dependencies":{"leaf":"3.0.0","bridge":consumer}},
            (format!("bridge@{consumer}")):{"transitivePeerDependencies":["leaf"],"dependencies":{"left":"leaf@4.0.0","right":"leaf@5.0.0","shared":consumer}},
            (format!("shared@{consumer}")):{"dependencies":{"leaf":"5.0.0"}},"leaf@4.0.0":{},"leaf@5.0.0":{}}});
    assert!(
        matches!(repair(&doc.to_string(),&context), Err(locksmith::LockfileError::ResolutionRequired {path,request:None,..}) if path==["snapshots","host@1.0.0","leaf"])
    );
}
