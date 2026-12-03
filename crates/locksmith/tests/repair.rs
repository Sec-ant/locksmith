use locksmith::{Lockfile, LockfileError, RepairContext, Value, WorkspaceConfig, repair};
use serde_json::json;
use std::collections::BTreeMap;

const LOCK: &str = r#"# application
lockfileVersion: '9.0'

catalogs:
  default:
    chosen:
      specifier: ^1.0.0
      version: 1.0.0

importers:

  .:
    dependencies:
      chosen:
        specifier: 'catalog:'
        version: 1.0.1
      stable:
        specifier: ^2.0.0
        version: 2.0.2

packages:

  chosen@1.0.0:
    resolution: {integrity: sha512-a}

  chosen@1.0.1:
    resolution: {integrity: sha512-b}

  stable@2.0.2:
    resolution: {integrity: sha512-c}

snapshots:

  chosen@1.0.0: {}

  chosen@1.0.1: {}

  stable@2.0.2: {}
"#;

fn run(text: &str, range: &str, parent: Option<&Lockfile>) -> Result<String, LockfileError> {
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"chosen":"catalog:","stable":"^2.0.0"}}),
    )]);
    let config = WorkspaceConfig::from_pnpm(&json!({"catalog":{"chosen":range}})).unwrap();
    let parents = parent.into_iter().map(|p| (p, &config)).collect::<Vec<_>>();
    repair(
        text,
        &RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &parents,
            registry: None,
            no_orphans: false,
        },
    )?
    .to_yaml(locksmith::FormatOptions::default())
}

#[test]
fn repairs_directive_documents_in_place_with_block_and_flow_roots() {
    let block = "%YAML 1.2\n---\nlockfileVersion: '9.0'\nimporters: {'.': {}}\nextra: !!str 42 # retained }\n";
    let flow =
        "%YAML 1.2\n--- {lockfileVersion: '9.0', extra: '42', importers: {'.': {}}} # retained }\n";
    let tagged = "%YAML 1.2\n--- {lockfileVersion: '9.0', importers: {'.': {}}, !!str extra: '42', note: ['雪 # }']} # retained }\n";
    let commented = "%YAML 1.2\n--- {lockfileVersion: '9.0', extra: '42', importers: {'.': {} # importer\n  }} # retained }\n";
    for original in [block, flow, tagged, commented] {
        let manifests = BTreeMap::from([(".".into(), json!({})), ("apps/new".into(), json!({}))]);
        let repaired = repair(
            original,
            &RepairContext {
                manifests: &manifests,
                configuration: &WorkspaceConfig::default(),
                patches: &BTreeMap::new(),
                parents: &[],
                registry: None,
                no_orphans: false,
            },
        )
        .unwrap()
        .to_yaml(Default::default())
        .unwrap();
        let (prefix, suffix) = original.split_once("{'.': {}").unwrap();
        assert!(repaired.starts_with(prefix));
        assert!(repaired.ends_with(suffix));
        let lock = Lockfile::parse(&repaired).unwrap();
        assert_eq!(lock.project().unwrap()["extra"], "42");
        assert!(lock.project().unwrap()["importers"]["apps/new"].is_object());
    }
}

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
fn repair_accepts_equivalent_pnpm_settings_and_rejects_changed_rules() {
    let lock = "lockfileVersion: '9.0'\n\nimporters:\n\n  .: {}\n";
    let ignored = lock.replace(
        "importers:",
        "ignoredOptionalDependencies:\n  - a\n  - z\n\nimporters:",
    );
    let mixed = ignored.replace("- a\n  - z", "- '!foo'\n  - '*'");
    let manifests = BTreeMap::from([(".".into(), json!({}))]);
    let explicit = lock.replace(
        "importers:",
        "overrides: {}\npatchedDependencies: {}\n\nimporters:",
    );
    for (source, raw, compatible) in [
        (&explicit[..], json!({}), true),
        (lock, json!({"overrides": {}}), true),
        (lock, json!({"patchedDependencies": {}}), true),
        (lock, json!({"ignoredOptionalDependencies": []}), true),
        (
            &ignored,
            json!({"ignoredOptionalDependencies": ["z", "a"]}),
            true,
        ),
        (&ignored, json!({"ignoredOptionalDependencies": []}), false),
        (
            &mixed,
            json!({"ignoredOptionalDependencies":["*","!foo"]}),
            false,
        ),
        (
            &mixed,
            json!({"ignoredOptionalDependencies":["!foo","*"]}),
            true,
        ),
        (lock, json!({"overrides": {"a": "1.0.0"}}), false),
    ] {
        let configuration = WorkspaceConfig::from_pnpm(&raw).unwrap();
        let result = repair(
            source,
            &RepairContext {
                manifests: &manifests,
                configuration: &configuration,
                patches: &BTreeMap::new(),
                parents: &[],
                registry: None,
                no_orphans: false,
            },
        );
        if compatible {
            assert_eq!(
                result
                    .unwrap()
                    .to_yaml(locksmith::FormatOptions::default())
                    .unwrap(),
                source,
                "{raw}"
            );
        } else {
            assert!(
                matches!(result, Err(LockfileError::ResolutionRequired { .. })),
                "{raw}"
            );
        }
    }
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
fn repair_recognizes_pnpm12_hook_checksums_in_path_order() {
    let doc = json!({"lockfileVersion":"9.0",
        "pnpmfileChecksum":"sha256-9MLJWe9FUrG3CTTmxsnTx3igVKlNnaMgopkOVRnc8Qc=",
        "importers":{".":{}}
    });
    let config = WorkspaceConfig::from_pnpm(&json!({"pnpmfileChecksum":{
        "a-.cjs":"module.exports = { hooks: {} };\n",
        "a/z.cjs":"module.exports = {};\n"
    }}))
    .unwrap();
    let repaired = repair(
        &doc.to_string(),
        &RepairContext {
            manifests: &BTreeMap::from([(".".into(), json!({}))]),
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

#[test]
fn changes_one_stale_catalog_pin_and_preserves_all_other_bytes() {
    let source = LOCK
        .replace("^1.0.0", "1.0.0")
        .replace("stable@2.0.2: {}", "\"stable@2.0.2\": {}  # unrelated")
        .replace('\n', "\r\n");
    let source = source.replace("        version: 1.0.1", "        version: 1.0.1  # pin");
    let expected = source.replace("        version: 1.0.1", "        version: 1.0.0");
    let output = run(&source, "1.0.0", None).unwrap();
    assert_eq!(output, expected);
    assert_eq!(run(&output, "1.0.0", None).unwrap(), output);
}

#[test]
fn removes_only_equal_package_and_snapshot_records() {
    let block = "  chosen@1.0.0:\n    resolution: {integrity: sha512-a}\n\n";
    let snapshot = "  chosen@1.0.0: {}\n\n";
    let source = LOCK
        .replace(block, &format!("{block}{block}"))
        .replace(snapshot, &format!("{snapshot}{snapshot}"));
    assert_eq!(run(&source, "^1.0.0", None).unwrap(), LOCK);
    let conflict = source.replacen(
        "resolution: {integrity: sha512-a}",
        "resolution: {integrity: sha512-conflicting}",
        1,
    );
    assert!(
        matches!(run(&conflict,"^1.0.0",None),Err(LockfileError::ResolutionRequired{path,..}) if path == ["packages","chosen@1.0.0"])
    );
    assert!(
        run(
            &source.replace(
                "resolution: {integrity: sha512-a}",
                "resolution: {integrity: x, integrity: y}"
            ),
            "^1.0.0",
            None
        )
        .is_err()
    );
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
fn rewrites_only_the_invalid_scalar_in_a_flow_mapping() {
    let input = LOCK.replace("^1.0.0", "1.0.0").replace(
        "      chosen:\n        specifier: 'catalog:'\n        version: 1.0.1",
        "      chosen: {specifier: 'catalog:', version: '1.0.1'}",
    );
    let output = run(&input, "1.0.0", None).unwrap();
    assert_eq!(
        Lockfile::parse(&output).unwrap().project().unwrap()["importers"]["."]["dependencies"]["chosen"]
            ["version"],
        "1.0.0"
    );
    assert!(output.contains("chosen: {specifier: 'catalog:', version:"));
    assert!(output.ends_with(input.split_once("packages:").unwrap().1));
}

#[test]
fn keeps_the_comma_and_comment_after_a_changed_flow_value() {
    let input = LOCK.replace("^1.0.0", "1.0.0").replace(
        "      chosen:\n        specifier: 'catalog:'\n        version: 1.0.1",
        "      chosen: {version: # pin\n        '1.0.1', # keep this pin\n        specifier: 'catalog:'} # tail",
    );
    let output = run(&input, "1.0.0", None).unwrap();
    assert!(output.contains("chosen: {version: # pin\n        "));
    assert!(output.contains(", # keep this pin\n        specifier: 'catalog:'} # tail"));
    let lock = Lockfile::parse(&output).unwrap();
    assert_eq!(
        lock.project().unwrap()["importers"]["."]["dependencies"]["chosen"]["version"],
        "1.0.0"
    );
}

#[test]
fn fills_an_implicit_flow_value_without_consuming_the_following_text() {
    let lock = LOCK.replace("^1.0.0", "1.0.0");
    let (before, after) = lock
        .split_once("      chosen:\n        specifier: 'catalog:'\n        version: 1.0.1")
        .unwrap();
    for (keys, suffix) in [
        ("{version:", " # pin\n        , specifier: 'catalog:'}"),
        ("{specifier: 'catalog:', version:", "  # pin\n        }"),
        ("{specifier: 'catalog:', version:", "}"),
    ] {
        let prefix = format!("{before}      chosen: {keys}");
        let suffix = format!("{suffix}{after}");
        let repaired = run(&format!("{prefix}{suffix}"), "1.0.0", None).unwrap();
        assert!(repaired.starts_with(&prefix));
        assert!(repaired.ends_with(&suffix));
        let lock = Lockfile::parse(&repaired).unwrap();
        assert_eq!(
            lock.project().unwrap()["importers"]["."]["dependencies"]["chosen"]["version"],
            "1.0.0"
        );
    }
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
fn frozen_settings_follow_the_package_manager_version_and_defaults() {
    let manifests = BTreeMap::from([(".".into(), json!({}))]);
    for (manager, setting, value, checked) in [
        ("9.15.9", "peersSuffixMaxLength", json!(32), true),
        ("9.15.9", "injectWorkspacePackages", json!(true), false),
        ("10.34.9", "injectWorkspacePackages", json!(true), true),
        ("11.28.12", "addMissingPeerTypes", json!(true), false),
        ("12.21.0", "addMissingPeerTypes", json!(true), true),
    ] {
        for (recorded, configured) in [(false, true), (true, false), (true, true)] {
            let settings = if configured {
                json!({setting: value})
            } else {
                json!({})
            };
            let configuration =
                WorkspaceConfig::from_pnpm_version(&settings, &manager.parse().unwrap()).unwrap();
            let mut lock = json!({"lockfileVersion":"9.0","importers":{".":{}}});
            if recorded {
                lock["settings"] = json!({setting: value});
            }
            let source = lock.to_string();
            let result = repair(
                &source,
                &RepairContext {
                    manifests: &manifests,
                    configuration: &configuration,
                    patches: &BTreeMap::new(),
                    parents: &[],
                    registry: None,
                    no_orphans: false,
                },
            );
            if checked && recorded != configured {
                assert!(
                    matches!(result, Err(LockfileError::ResolutionRequired { .. })),
                    "{manager} {setting}"
                );
            } else {
                assert_eq!(
                    result
                        .unwrap()
                        .to_yaml(locksmith::FormatOptions::default())
                        .unwrap(),
                    source
                );
            }
        }
    }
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
fn snapshot_witness_recovers_project_duplicates_with_importer_aliases() {
    use locksmith::RepairInput;

    let duplicates = "snapshots:\n  dep@1.0.0: {}\n  dep@1.0.0: {optional: true}\n";
    let project = "lockfileVersion: '9.0'\nx-root: &root {}\nimporters: {'.': *root}\n";
    let witness = Lockfile::parse(&format!("{project}snapshots: {{dep@1.0.0: {{}}}}\n")).unwrap();
    assert!(
        RepairInput::parse_with_snapshot_reference(&format!("{project}{duplicates}"), &witness)
            .is_ok()
    );

    let environment =
        "lockfileVersion: '9.0'\nx-root: &root {configDependencies: {}}\nimporters: {'.': *root}\n";
    let problem = format!("{environment}{duplicates}---\n{project}");
    assert!(matches!(
        RepairInput::parse_with_snapshot_reference(&problem, &witness),
        Err(LockfileError::ResolutionRequired { path, .. }) if path == ["snapshots", "dep@1.0.0"]
    ));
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
fn repair_apply_effective_rewrites_importer_when_pnpmfile_is_active() {
    use locksmith::RepairInput;

    let hook_checksum = "sha256-hcrgxuD4yzd6wArCpuECMwsXbpMreZHhRY4a0MX/XXA=";
    let lock = json!({
        "lockfileVersion": "9.0",
        "pnpmfileChecksum": hook_checksum,
        "importers": {
            ".": {
                "dependencies": {
                    "dep": {"specifier": "^1.0.0", "version": "1.0.0"}
                }
            }
        },
        "packages": {
            "dep@1.0.0": {"resolution": {"integrity": "sha512-dep1"}},
            "dep@2.0.0": {"resolution": {"integrity": "sha512-dep2"}}
        },
        "snapshots": {
            "dep@1.0.0": {},
            "dep@2.0.0": {}
        }
    })
    .to_string();
    let cfg = WorkspaceConfig::from_pnpm(&json!({"pnpmfileChecksum": hook_checksum})).unwrap();
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies": {"dep": "2.0.0"}}))]);
    let ctx = RepairContext {
        manifests: &manifests,
        configuration: &cfg,
        patches: &BTreeMap::new(),
        parents: &[],
        registry: None,
        no_orphans: false,
    };
    let input = RepairInput::parse(&lock).unwrap();

    // Default apply rejects rewriting an importer when a pnpmfile is active.
    assert!(matches!(
        input.apply(&ctx),
        Err(LockfileError::ResolutionRequired { path, .. }) if path == ["importers", "."]
    ));

    // apply_effective accepts caller-supplied post-hook declarations and updates the importer.
    let repaired = input.apply_effective(&ctx).unwrap();
    assert_eq!(
        repaired.project().unwrap()["importers"]["."]["dependencies"]["dep"],
        json!({"specifier": "2.0.0", "version": "2.0.0"})
    );
}

#[test]
fn repair_preserves_digit_leading_alias_dist_tag_and_parenthesized_tarball_catalog() {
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
fn parent_snapshots_require_the_recorded_hook_and_its_extension_order() {
    use md5::{Digest, Md5};
    let rule = |name: &str| json!({"dependencies":{(name):"1"}});
    let first = json!({"tool":rule("a"), "tool@1":rule("b")});
    let reversed = json!({"tool@1":rule("b"), "tool":rule("a")});
    let config = |rules| {
        WorkspaceConfig::from_pnpm(&json!({
            "pnpmfile":"policy.cjs", "pnpmfileChecksum":"active", "packageExtensions":rules
        }))
        .unwrap()
    };
    let target = config(&first);
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"tool":"1"}}))]);
    let mut doc = json!({"lockfileVersion":"9.0","pnpmfileChecksum":"active",
        "packageExtensionsChecksum":format!("{:x}", Md5::digest(first.to_string())),
        "importers":{".":{"dependencies":{"tool":{"specifier":"1","version":"1.0.0"}}}},
        "packages":{"tool@1.0.0":{"resolution":{}}},"snapshots":{"tool@1.0.0":{}}});
    let mut parent_doc = doc.clone();
    doc.as_object_mut().unwrap().remove("snapshots");
    for (rules, recorded, reusable) in [
        (&first, "active", true),
        (&reversed, "active", false),
        (&first, "stale", false),
    ] {
        parent_doc["pnpmfileChecksum"] = json!(recorded);
        let parent = Lockfile::parse(&parent_doc.to_string()).unwrap();
        let result = repair(
            &doc.to_string(),
            &RepairContext {
                manifests: &manifests,
                configuration: &target,
                parents: &[(&parent, &config(rules))],
                patches: &BTreeMap::new(),
                registry: None,
                no_orphans: false,
            },
        );
        assert_eq!(result.is_ok(), reusable, "{result:?}");
    }
}

#[test]
fn repair_does_not_reuse_parent_snapshots_when_pnpmfile_path_moved() {
    let script = "module.exports = {};\n";
    let hook_checksum = "sha256-giK4Fp7obyXNzNhNNANABgrj8M/1Xi6p00TXwzJzO3E=";
    let old_cfg = WorkspaceConfig::from_pnpm_version(
        &json!({"pnpmfileChecksum": {"hooks/old/pnpmfile.cjs": script}}),
        &"10.34.9".parse().unwrap(),
    )
    .unwrap();
    let new_script_cfg = WorkspaceConfig::from_pnpm_version(
        &json!({"pnpmfileChecksum": {"hooks/new/pnpmfile.cjs": script}}),
        &"10.34.9".parse().unwrap(),
    )
    .unwrap();
    // Caller context provides the new hook path alongside a checksum string.
    let new_checksum_cfg = WorkspaceConfig::from_pnpm_version(
        &json!({
            "pnpmfile": "hooks/new/pnpmfile.cjs",
            "pnpmfileChecksum": hook_checksum
        }),
        &"10.34.9".parse().unwrap(),
    )
    .unwrap();
    let parent_lock = Lockfile::parse(
        &json!({
            "lockfileVersion": "9.0",
            "pnpmfileChecksum": hook_checksum,
            "importers": {
                ".": {
                    "dependencies": {
                        "widget": {"specifier": "1.0.0", "version": "1.0.0"}
                    }
                }
            },
            "packages": {
                "widget@1.0.0": {"resolution": {"integrity": "sha512-widget"}},
                "child@1.0.0": {"resolution": {"integrity": "sha512-child"}}
            },
            "snapshots": {
                "widget@1.0.0": {"dependencies": {"child": "1.0.0"}},
                "child@1.0.0": {}
            }
        })
        .to_string(),
    )
    .unwrap();
    let current = json!({
        "lockfileVersion": "9.0",
        "pnpmfileChecksum": hook_checksum,
        "importers": {
            ".": {
                "dependencies": {
                    "widget": {"specifier": "1.0.0", "version": "1.0.0"}
                }
            }
        },
        "packages": {
            "widget@1.0.0": {"resolution": {"integrity": "sha512-widget"}}
        },
        "snapshots": {}
    })
    .to_string();
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies": {"widget": "1.0.0"}}))]);
    let checksum_config = |paths: serde_json::Value| {
        WorkspaceConfig::from_pnpm_version(
            &json!({"pnpmfile": paths, "pnpmfileChecksum": hook_checksum}),
            &"10.34.9".parse().unwrap(),
        )
        .unwrap()
    };
    let old_checksum_cfg = checksum_config(json!("hooks/old/pnpmfile.cjs"));
    let ordered = checksum_config(json!(["first.cjs", "second.cjs"]));
    let unspecified = WorkspaceConfig::from_pnpm_version(
        &json!({"pnpmfileChecksum":hook_checksum}),
        &"10.34.9".parse().unwrap(),
    )
    .unwrap();
    let reversed = checksum_config(json!(["second.cjs", "first.cjs"]));
    let disabled = |path| {
        WorkspaceConfig::from_pnpm_version(
            &json!({"ignorePnpmfile":true,"pnpmfile":path,"pnpmfileChecksum":hook_checksum}),
            &"10.34.9".parse().unwrap(),
        )
        .unwrap()
    };
    let disabled_old = disabled("hooks/old/pnpmfile.cjs");
    let disabled_new = disabled("hooks/new/pnpmfile.cjs");
    let mut disabled_doc: serde_json::Value = serde_json::from_str(&current).unwrap();
    disabled_doc
        .as_object_mut()
        .unwrap()
        .remove("pnpmfileChecksum");
    let mut disabled_parent = parent_lock.project().unwrap().clone();
    disabled_parent
        .as_object_mut()
        .unwrap()
        .remove("pnpmfileChecksum");
    let disabled_lock = Lockfile::parse(&disabled_parent.to_string()).unwrap();
    let patches = BTreeMap::new();
    let disabled_context = RepairContext {
        manifests: &manifests,
        configuration: &disabled_new,
        patches: &patches,
        parents: &[(&disabled_lock, &disabled_old)],
        registry: None,
        no_orphans: false,
    };
    assert!(repair(&disabled_doc.to_string(), &disabled_context).is_ok());
    assert!(
        repair(
            &disabled_doc.to_string(),
            &RepairContext {
                parents: &[(&parent_lock, &old_checksum_cfg)],
                ..disabled_context
            }
        )
        .is_err()
    );
    for (parent, target, reusable) in [
        (&old_cfg, &new_script_cfg, false),
        (&old_cfg, &new_checksum_cfg, false),
        (&old_checksum_cfg, &new_checksum_cfg, false),
        (&ordered, &reversed, false),
        (&ordered, &unspecified, false),
        (&unspecified, &ordered, false),
        (&old_checksum_cfg, &unspecified, false),
        (&unspecified, &old_checksum_cfg, false),
        (&unspecified, &unspecified, false),
        (&old_checksum_cfg, &old_checksum_cfg, true),
        (&ordered, &ordered, true),
    ] {
        let result = repair(
            &current,
            &RepairContext {
                manifests: &manifests,
                configuration: target,
                patches: &BTreeMap::new(),
                parents: &[(&parent_lock, parent)],
                registry: None,
                no_orphans: false,
            },
        );
        if reusable {
            assert_eq!(
                result.unwrap().project().unwrap()["snapshots"]["widget@1.0.0"]["dependencies"]["child"],
                "1.0.0"
            );
        } else {
            assert!(matches!(
                result,
                Err(LockfileError::ResolutionRequired { .. })
            ));
        }
    }
}

#[test]
fn identity_proof_only_accepts_valid_hook_syntax() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use sha2::{Digest, Sha256};
    for (fields, valid) in [
        ("{}", true),
        ("{,}", false),
        ("{readPackage: pkg => pkg,}", true),
        ("{readPackage: class => class}", false),
        ("{readPackage: (pkg)\n=> pkg}", false),
        ("{readPackage: (arguments) => arguments}", false),
    ] {
        let source = format!("export const hooks = {fields};");
        let cfg =
            WorkspaceConfig::from_pnpm(&json!({"pnpmfileChecksum":{"hook.mjs":source}})).unwrap();
        let digest = format!("sha256-{}", STANDARD.encode(Sha256::digest(&source)));
        assert_eq!(
            cfg.has_identity_pnpmfile(Some(&json!(digest))),
            valid,
            "{source}"
        );
    }
}

#[test]
fn global_pnpmfile_requires_a_string_when_enabled() {
    for invalid in [json!(["policy.cjs"]), json!(17), json!(null)] {
        assert!(
            matches!(WorkspaceConfig::from_pnpm(&json!({"globalPnpmfile":invalid})),Err(LockfileError::InvalidDocument(s)) if s.contains("globalPnpmfile"))
        );
        assert!(
            !WorkspaceConfig::from_pnpm(&json!({"globalPnpmfile":invalid,"ignorePnpmfile":true}))
                .unwrap()
                .resolution
                .has_pnpmfile()
        );
    }
    assert!(
        !WorkspaceConfig::from_pnpm(&json!({"globalPnpmfile":""}))
            .unwrap()
            .resolution
            .has_pnpmfile()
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

const INTEGRITY: &str = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";

fn publication(
    registry: &mut locksmith::RegistryMetadata,
    (name, version): (&str, &str),
    declarations: Value,
) {
    let mut raw = json!({"name":name,"version":version,"dist":{"integrity":INTEGRITY,"tarball":format!("https://registry.example/{name}/-/{name}-{version}.tgz")}});
    raw.as_object_mut()
        .unwrap()
        .extend(declarations.as_object().unwrap().clone());
    registry
        .insert(
            &locksmith::RegistryRequest::Manifest {
                name: name.into(),
                version: version.into(),
            },
            raw,
            "https://registry.example/",
            false,
        )
        .unwrap();
}

#[test]
fn a_global_hook_path_cannot_attest_a_parent_snapshot() {
    use locksmith::{RegistryMetadata, RepairInput};
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"globalPnpmfile":"policy.cjs"}),
        &"10.11.1".parse().unwrap(),
    )
    .unwrap();
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"tool":"1.0.0"}}))]);
    let package = json!({"resolution":{"integrity":INTEGRITY}});
    let mut doc = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"tool":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "packages":{"tool@1.0.0":package,"old@1.0.0":package,"new@1.0.0":package},
        "snapshots":{"tool@1.0.0":{"dependencies":{"old":"1.0.0"}},"old@1.0.0":{},"new@1.0.0":{}}});
    let parent = Lockfile::parse(&doc.to_string()).unwrap();
    let duplicates = format!(
        "lockfileVersion: '9.0'\nimporters: {}\npackages: {}\nsnapshots:\n  old@1.0.0: {{}}\n  new@1.0.0: {{}}\n  tool@1.0.0: {{dependencies: {{old: 1.0.0}}}}\n  tool@1.0.0: {{dependencies: {{new: 1.0.0}}}}\n",
        doc["importers"], doc["packages"]
    );
    for (cfg, reusable) in [(&WorkspaceConfig::default(), true), (&config, false)] {
        let merge = locksmith::MergeContext {
            target: locksmith::MergeTarget::Ours,
            manifests: &manifests,
            configurations: [cfg; 3],
            configuration: cfg,
            patches: &BTreeMap::new(),
            registry: None,
        };
        assert_eq!(
            RepairInput::parse_with_merge_witness(&duplicates, [&parent; 3], &merge).is_ok(),
            reusable
        );
    }
    doc["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("tool@1.0.0");
    let input = RepairInput::parse(&doc.to_string()).unwrap();
    let ctx = RepairContext {
        manifests: &manifests,
        configuration: &config,
        patches: &BTreeMap::new(),
        parents: &[(&parent, &config)],
        registry: None,
        no_orphans: false,
    };
    assert!(input.apply_effective(&ctx).is_err());
    let mut effective = RegistryMetadata::for_pnpmfile();
    publication(
        &mut effective,
        ("tool", "1.0.0"),
        json!({"dependencies":{"new":"1.0.0"}}),
    );
    for parents in [ctx.parents, &[]] {
        let result = input
            .apply_effective(&RepairContext {
                parents,
                registry: Some(&effective),
                ..ctx
            })
            .unwrap();
        assert_eq!(
            result.project().unwrap()["snapshots"]["tool@1.0.0"]["dependencies"],
            json!({"new":"1.0.0"})
        );
    }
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

#[test]
fn repair_no_orphans_emptying_block_sections_with_flow_entries_succeeds() {
    let orphan_yaml = "lockfileVersion: '9.0'\nimporters: {'.': {}}\npackages:\n  orphan@1.0.0: {resolution: {integrity: sha512-orphan}}\nsnapshots:\n  orphan@1.0.0: {}\n";
    let mut manifests = BTreeMap::new();
    manifests.insert(".".into(), json!({}));
    let config = WorkspaceConfig::default();
    let patches = BTreeMap::new();
    let repaired = locksmith::repair(
        orphan_yaml,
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
    let canonical = repaired
        .to_yaml(locksmith::FormatOptions {
            canonical: true,
            ..Default::default()
        })
        .unwrap();
    let parsed = Lockfile::parse(&canonical).unwrap();
    parsed
        .validate(locksmith::ValidateOptions {
            no_orphans: true,
            canonical: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(parsed.project().unwrap()["packages"], json!({}));
    assert_eq!(parsed.project().unwrap()["snapshots"], json!({}));
}
