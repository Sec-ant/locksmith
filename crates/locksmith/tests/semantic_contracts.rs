//! Cross-operation contracts for the same workspace declarations and lock evidence.
//! Each row is an externally defined compatibility interpretation, not a copy
//! of the internal selector implementation.
use locksmith::{
    ConvergeOptions, Lockfile, MergeContext, MergeTarget, RepairContext, WorkspaceConfig, converge,
    merge, repair,
};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn catalog_registry_identity_agrees_across_all_operations() {
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"tool":"catalog:"}}))]);
    let patches = BTreeMap::new();
    for (runner, package, qualified, old, new) in [
        (None, "1", true, "2.0.1", "2.0.2"),
        (None, "tool", false, "1.0.1", "1.0.2"),
        (Some("9.15.9"), "1", true, "2.0.1", "2.0.2"),
        (Some("10.34.9"), "1", true, "2.0.1", "2.0.2"),
        (Some("11.1.0"), "tool", false, "1.0.1", "1.0.2"),
        (Some("12.21.0"), "tool", false, "1.0.1", "1.0.2"),
    ] {
        let raw = json!({"catalog":{"tool":"npm:1"}});
        let config = match runner {
            Some(runner) => WorkspaceConfig::from_pnpm_version(&raw, &runner.parse().unwrap()),
            None => WorkspaceConfig::from_pnpm(&raw),
        }
        .unwrap();
        let make = |release: &str| {
            let key = format!("{package}@{release}");
            let reference = if qualified { key.as_str() } else { release };
            Lockfile::parse(&json!({
                "lockfileVersion":"9.0",
                "catalogs":{"default":{"tool":{"specifier":"npm:1","version":release}}},
                "importers":{".":{"dependencies":{"tool":{"specifier":"catalog:","version":reference}}}},
                "packages":{&key:{"resolution":{}}},
                "snapshots":{&key:{}}
            }).to_string()).unwrap()
        };
        let validate = |lock: &Lockfile| {
            let checked = lock.validate_workspace(
                &manifests,
                &Default::default(),
                &config,
                &patches,
                Default::default(),
                |_| Ok(None),
            );
            assert!(checked.is_ok(), "{runner:?} {package}: {checked:?}");
        };
        let baseline = make(old);
        let installed = make(new);
        for input in [&baseline, &installed] {
            validate(input);
            let repaired = repair(
                &input.to_yaml(Default::default()).unwrap(),
                &RepairContext {
                    manifests: &manifests,
                    configuration: &config,
                    patches: &patches,
                    parents: &[],
                    registry: None,
                    no_orphans: false,
                },
            )
            .unwrap();
            assert_eq!(repaired.project(), input.project(), "{runner:?} repair");
        }
        let converged = converge(
            &baseline,
            &installed,
            &[],
            ConvergeOptions {
                configuration: Some(&config),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            converged.project(),
            baseline.project(),
            "{runner:?} converge"
        );
        let merged = merge(
            &baseline,
            &baseline,
            &installed,
            Some(&MergeContext {
                target: MergeTarget::Ours,
                manifests: &manifests,
                configurations: [&config; 3],
                configuration: &config,
                patches: &patches,
                registry: None,
            }),
        )
        .unwrap();
        for output in [&converged, &merged] {
            validate(output);
            let doc = output.project().unwrap();
            let pin = doc["importers"]["."]["dependencies"]["tool"]["version"]
                .as_str()
                .unwrap();
            let selected = doc["catalogs"]["default"]["tool"]["version"]
                .as_str()
                .unwrap();
            assert!([old, new].contains(&selected), "{runner:?} catalog");
            let expected = if qualified {
                format!("{package}@{selected}")
            } else {
                selected.to_owned()
            };
            assert_eq!(pin, expected, "{runner:?} importer identity");
            assert!(
                doc["packages"]
                    .get(format!("{package}@{selected}"))
                    .is_some()
            );
        }
    }
}

#[test]
fn known_runner_policy_rejects_the_other_numeric_catalog_interpretation() {
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"tool":"catalog:"}}))]);
    let patches = BTreeMap::new();
    let raw = json!({"catalog":{"tool":"npm:1"}});
    for (runner, package, reference, release) in [
        ("10.34.9", "tool", "1.2.0", "1.2.0"),
        ("12.21.0", "1", "1@2.0.0", "2.0.0"),
    ] {
        let config = WorkspaceConfig::from_pnpm_version(&raw, &runner.parse().unwrap()).unwrap();
        let key = format!("{package}@{release}");
        let doc = json!({"lockfileVersion":"9.0",
            "catalogs":{"default":{"tool":{"specifier":"npm:1","version":release}}},
            "importers":{".":{"dependencies":{"tool":{"specifier":"catalog:","version":reference}}}},
            "packages":{&key:{"resolution":{}}},"snapshots":{&key:{}}});
        let input = Lockfile::parse(&doc.to_string()).unwrap();
        assert!(
            input
                .validate_workspace(
                    &manifests,
                    &Default::default(),
                    &config,
                    &patches,
                    Default::default(),
                    |_| Ok(None)
                )
                .is_err()
        );
        assert!(
            repair(
                &doc.to_string(),
                &RepairContext {
                    manifests: &manifests,
                    configuration: &config,
                    patches: &patches,
                    parents: &[],
                    registry: None,
                    no_orphans: false,
                }
            )
            .is_err()
        );
        assert!(
            converge(
                &input,
                &input,
                &[],
                ConvergeOptions {
                    configuration: Some(&config),
                    ..Default::default()
                }
            )
            .is_err()
        );
        assert!(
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
                    registry: None,
                })
            )
            .is_err()
        );
    }
}

#[test]
fn conflicting_unknown_runner_catalog_evidence_requires_configuration() {
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"tool":"catalog:"}}))]);
    let raw = json!({"catalog":{"tool":"npm:1"}});
    let config = WorkspaceConfig::from_pnpm(&raw).unwrap();
    let make = |package: &str, version: &str, pin: &str| {
        let key = format!("{package}@{version}");
        Lockfile::parse(
            &json!({"lockfileVersion":"9.0",
            "catalogs":{"default":{"tool":{"specifier":"npm:1","version":version}}},
            "importers":{".":{"dependencies":{"tool":{"specifier":"catalog:","version":pin}}}},
            "packages":{&key:{"resolution":{}}},"snapshots":{&key:{}}})
            .to_string(),
        )
        .unwrap()
    };
    let legacy = make("1", "2.0.0", "1@2.0.0");
    let shorthand = make("tool", "1.2.0", "1.2.0");
    let result = merge(
        &legacy,
        &legacy,
        &shorthand,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&config; 3],
            configuration: &config,
            patches: &BTreeMap::new(),
            registry: None,
        }),
    );
    assert!(
        matches!(result, Err(locksmith::LockfileError::ResolutionRequired { path, .. }) if path == ["catalogs","default","tool"])
    );
}

#[test]
fn a_shared_catalog_cannot_attest_two_incompatible_registry_identities() {
    let doc = json!({"lockfileVersion":"9.0",
        "catalogs":{"default":{"tool":{"specifier":"npm:1","version":"1.2.0"}}},
        "importers":{
            ".":{"dependencies":{"tool":{"specifier":"catalog:","version":"1@1.2.0"}}},
            "app":{"dependencies":{"tool":{"specifier":"catalog:","version":"1.2.0"}}}
        },
        "packages":{"1@1.2.0":{"resolution":{}},"tool@1.2.0":{"resolution":{}}},
        "snapshots":{"1@1.2.0":{},"tool@1.2.0":{}}
    });
    let lock = Lockfile::parse(&doc.to_string()).unwrap();
    let config = WorkspaceConfig::from_pnpm(&json!({"catalog":{"tool":"npm:1"}})).unwrap();
    let manifests = BTreeMap::from([
        (".".into(), json!({"dependencies":{"tool":"catalog:"}})),
        ("app".into(), json!({"dependencies":{"tool":"catalog:"}})),
    ]);
    let patches = BTreeMap::new();
    assert!(lock.validate(Default::default()).is_err());
    assert!(
        lock.validate_workspace(
            &manifests,
            &Default::default(),
            &config,
            &patches,
            Default::default(),
            |_| Ok(None)
        )
        .is_err()
    );
    assert!(
        repair(
            &doc.to_string(),
            &RepairContext {
                manifests: &manifests,
                configuration: &config,
                patches: &patches,
                parents: &[],
                registry: None,
                no_orphans: false,
            }
        )
        .is_err()
    );
    assert!(
        converge(
            &lock,
            &lock,
            &[],
            ConvergeOptions {
                configuration: Some(&config),
                ..Default::default()
            }
        )
        .is_err()
    );
    assert!(
        merge(
            &lock,
            &lock,
            &lock,
            Some(&MergeContext {
                target: MergeTarget::Ours,
                manifests: &manifests,
                configurations: [&config; 3],
                configuration: &config,
                patches: &patches,
                registry: None,
            })
        )
        .is_err()
    );
}

#[test]
fn stale_unused_catalog_header_requires_its_own_workspace_declaration() {
    let old = WorkspaceConfig::default();
    let new = WorkspaceConfig::from_pnpm(&json!({"catalog":{"tool":"1.2.0"}})).unwrap();
    let base = Lockfile::parse(
        &json!({"lockfileVersion":"9.0","importers":{".":{}},
            "catalogs":{"default":{"tool":{"specifier":"1.2.0","version":"1.2.0"}}}
        })
        .to_string(),
    )
    .unwrap();
    let installed = Lockfile::parse(
        &json!({"lockfileVersion":"9.0","importers":{".":{}},
            "catalogs":{"default":{"tool":{"specifier":"1.2.0","version":"1.2.0"}}}
        })
        .to_string(),
    )
    .unwrap();
    let result = converge(
        &base,
        &installed,
        &[],
        ConvergeOptions {
            baseline_configuration: Some(&old),
            configuration: Some(&new),
            ..Default::default()
        },
    );
    assert!(result.is_err());
}

#[test]
fn an_explicit_final_catalog_replaces_ambiguous_historical_evidence() {
    let before = WorkspaceConfig::from_pnpm(&json!({"catalog":{"tool":"npm:1"}})).unwrap();
    let after = WorkspaceConfig::from_pnpm(&json!({"catalog":{"tool":"npm:1@^2"}})).unwrap();
    let old = Lockfile::parse(
        &json!({"lockfileVersion":"9.0",
            "catalogs":{"default":{"tool":{"specifier":"npm:1","version":"1.2.0"}}},
            "importers":{
                ".":{"dependencies":{"tool":{"specifier":"catalog:","version":"1@1.2.0"}}},
                "app":{"dependencies":{"tool":{"specifier":"catalog:","version":"1.2.0"}}}
            },
            "packages":{"1@1.2.0":{"resolution":{}},"tool@1.2.0":{"resolution":{}}},
            "snapshots":{"1@1.2.0":{},"tool@1.2.0":{}}
        })
        .to_string(),
    )
    .unwrap();
    let installed = Lockfile::parse(
        &json!({"lockfileVersion":"9.0",
            "catalogs":{"default":{"tool":{"specifier":"npm:1@^2","version":"2.0.0"}}},
            "importers":{
                ".":{"dependencies":{"tool":{"specifier":"catalog:","version":"1@2.0.0"}}},
                "app":{"dependencies":{"tool":{"specifier":"catalog:","version":"1@2.0.0"}}}
            },
            "packages":{"1@2.0.0":{"resolution":{}}},"snapshots":{"1@2.0.0":{}}
        })
        .to_string(),
    )
    .unwrap();
    let manifests = BTreeMap::from([
        (".".into(), json!({"dependencies":{"tool":"catalog:"}})),
        ("app".into(), json!({"dependencies":{"tool":"catalog:"}})),
    ]);
    let result = merge(
        &old,
        &old,
        &installed,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&before, &before, &after],
            configuration: &after,
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap();
    assert_eq!(
        result.project().unwrap()["catalogs"],
        installed.project().unwrap()["catalogs"]
    );
    assert_eq!(
        result.project().unwrap()["importers"],
        installed.project().unwrap()["importers"]
    );
}
