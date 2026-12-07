use locksmith::{
    ConvergeOptions, DocumentKind, FormatOptions, Lockfile, LockfileError, ManifestChange,
    RepairContext, ValidateOptions, WorkspaceConfig, converge, repair,
};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn validate_no_orphans_detects_unreachable_project_and_environment_records() {
    let yaml = "\
lockfileVersion: '9.0'

importers:

  .:
    dependencies:
      live:
        specifier: 1.0.0
        version: 1.0.0

packages:

  live@1.0.0:
    resolution: {integrity: sha512-live}

  orphan@1.0.0:
    resolution: {integrity: sha512-orphan}

snapshots:

  live@1.0.0: {}

  orphan@1.0.0: {}
";
    let lock = Lockfile::parse(yaml).unwrap();
    lock.validate(ValidateOptions::default()).unwrap();
    let Err(LockfileError::InvalidGraph(issues)) = lock.validate(ValidateOptions {
        no_orphans: true,
        canonical: false,
        ..Default::default()
    }) else {
        panic!("expected orphan validation error");
    };
    assert!(
        issues
            .iter()
            .any(|i| i.document == DocumentKind::Project && i.path == ["packages", "orphan@1.0.0"])
    );
    assert!(
        issues
            .iter()
            .any(|i| i.document == DocumentKind::Project && i.path == ["snapshots", "orphan@1.0.0"])
    );

    let multi = "\
---
lockfileVersion: '9.0'

importers:

  .:
    configDependencies:
      cfg:
        specifier: 1.0.0
        version: 1.0.0

packages:

  cfg@1.0.0:
    resolution: {integrity: sha512-cfg}

  env-orphan@1.0.0:
    resolution: {integrity: sha512-env-orphan}

snapshots:

  cfg@1.0.0: {}

  env-orphan@1.0.0: {}
---
lockfileVersion: '9.0'

importers:

  .: {}
";
    let multi_lock = Lockfile::parse(multi).unwrap();
    multi_lock.validate(ValidateOptions::default()).unwrap();
    let Err(LockfileError::InvalidGraph(issues)) = multi_lock.validate(ValidateOptions {
        no_orphans: true,
        canonical: false,
        ..Default::default()
    }) else {
        panic!("expected environment orphan validation error");
    };
    assert!(issues.iter().any(|i| {
        i.document == DocumentKind::Environment && i.path == ["packages", "env-orphan@1.0.0"]
    }));
    assert!(issues.iter().any(|i| {
        i.document == DocumentKind::Environment && i.path == ["snapshots", "env-orphan@1.0.0"]
    }));
}

#[test]
fn repair_no_orphans_cleans_broken_unreachable_orphans_so_validate_passes() {
    let broken_orphan = "\
lockfileVersion: '9.0'

importers:

  .:
    dependencies:
      live:
        specifier: 1.0.0
        version: 1.0.0

packages:

  live@1.0.0:
    resolution: {integrity: sha512-live}

  orphan@1.0.0:
    resolution: {integrity: sha512-orphan}

snapshots:

  live@1.0.0: {}

  orphan@1.0.0:
    dependencies:
      missing-dep: 9.9.9
";
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies": {"live": "1.0.0"}}))]);
    let config = WorkspaceConfig::default();

    // Default repair preserves unreachable orphans (including broken ones).
    let default_repaired = repair(
        broken_orphan,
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
        default_repaired.to_yaml(FormatOptions::default()).unwrap(),
        broken_orphan
    );
    assert!(
        default_repaired
            .validate(ValidateOptions::default())
            .is_err()
    );

    // repair --no-orphans prunes the unreachable broken orphan so validation passes.
    let pruned = repair(
        broken_orphan,
        &RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: true,
        },
    )
    .unwrap();
    let project = pruned.project().unwrap();
    assert!(project["snapshots"].get("orphan@1.0.0").is_none());
    assert!(project["packages"].get("orphan@1.0.0").is_none());
    assert!(project["snapshots"].get("live@1.0.0").is_some());
    pruned
        .validate(ValidateOptions {
            no_orphans: true,
            canonical: false,
            ..Default::default()
        })
        .unwrap();
    let canonical = pruned
        .to_yaml(FormatOptions {
            canonical: true,
            ..Default::default()
        })
        .unwrap();
    Lockfile::parse(&canonical)
        .unwrap()
        .validate(ValidateOptions {
            no_orphans: true,
            canonical: true,
            ..Default::default()
        })
        .unwrap();
}

#[test]
fn converge_no_orphans_prunes_preexisting_orphans_even_without_manifest_edits() {
    let baseline_yaml = "\
lockfileVersion: '9.0'

importers:

  .:
    dependencies:
      live:
        specifier: 1.0.0
        version: 1.0.0

packages:

  live@1.0.0:
    resolution: {integrity: sha512-live}

  old-orphan@1.0.0:
    resolution: {integrity: sha512-orphan}

snapshots:

  live@1.0.0: {}

  old-orphan@1.0.0: {}
";
    let baseline = Lockfile::parse(baseline_yaml).unwrap();
    let manifest = json!({"dependencies": {"live": "1.0.0"}});
    let changes = [ManifestChange {
        importer: ".",
        before: Some(&manifest),
        after: Some(&manifest),
    }];

    // Default converge leaves pre-existing orphans untouched.
    let kept = converge(&baseline, &baseline, &changes, ConvergeOptions::default()).unwrap();
    assert!(
        kept.project().unwrap()["snapshots"]
            .get("old-orphan@1.0.0")
            .is_some()
    );

    // converge --no-orphans prunes pre-existing orphans even on the no-change path.
    let pruned = converge(
        &baseline,
        &baseline,
        &changes,
        ConvergeOptions {
            no_orphans: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        pruned.project().unwrap()["snapshots"]
            .get("old-orphan@1.0.0")
            .is_none()
    );
    assert!(
        pruned.project().unwrap()["packages"]
            .get("old-orphan@1.0.0")
            .is_none()
    );
    pruned
        .validate(ValidateOptions {
            no_orphans: true,
            canonical: false,
            ..Default::default()
        })
        .unwrap();
}

#[test]
fn pruning_an_early_orphan_preserves_canonical_record_order() {
    let baseline = Lockfile::parse(
        "\
lockfileVersion: '9.0'

importers:

  .:
    dependencies:
      b:
        specifier: 1.0.0
        version: 1.0.0
      c:
        specifier: 1.0.0
        version: 1.0.0

packages:

  a@1.0.0:
    resolution: {integrity: sha512-a}

  b@1.0.0:
    resolution: {integrity: sha512-b}

  c@1.0.0:
    resolution: {integrity: sha512-c}

snapshots:

  a@1.0.0: {}

  b@1.0.0: {}

  c@1.0.0: {}
",
    )
    .unwrap();
    baseline
        .validate(ValidateOptions {
            canonical: true,
            ..Default::default()
        })
        .unwrap();
    let result = converge(
        &baseline,
        &baseline,
        &[],
        ConvergeOptions {
            no_orphans: true,
            ..Default::default()
        },
    )
    .unwrap();
    for section in ["packages", "snapshots"] {
        let keys = result.project().unwrap()[section]
            .as_object()
            .unwrap()
            .keys();
        assert!(keys.map(String::as_str).eq(["b@1.0.0", "c@1.0.0"]));
    }
    result
        .validate(ValidateOptions {
            no_orphans: true,
            canonical: true,
            ..Default::default()
        })
        .unwrap();
}

#[test]
fn pruning_orphans_refreshes_required_and_optional_cycle_flags() {
    for optional_root in [false, true] {
        let mut doc = json!({
            "lockfileVersion": "9.0",
            "importers": {".": {}},
            "packages": {
                "a@1.0.0": {"resolution": {}},
                "b@1.0.0": {"resolution": {}},
                "orphan@1.0.0": {"resolution": {}}
            },
            "snapshots": {
                "a@1.0.0": {"dependencies": {"b":"1.0.0"}, "optional": true},
                "b@1.0.0": {"dependencies": {"a":"1.0.0"}},
                "orphan@1.0.0": {}
            }
        });
        let group = if optional_root {
            "optionalDependencies"
        } else {
            "dependencies"
        };
        doc["importers"]["."][group] = json!({"a":{"specifier":"1.0.0","version":"1.0.0"}});
        let baseline = Lockfile::parse(&doc.to_string()).unwrap();
        let output = converge(
            &baseline,
            &baseline,
            &[],
            ConvergeOptions {
                no_orphans: true,
                ..Default::default()
            },
        )
        .unwrap();
        let project = output.project().unwrap();
        for key in ["a@1.0.0", "b@1.0.0"] {
            assert_eq!(
                project["snapshots"][key].get("optional"),
                optional_root.then_some(&json!(true))
            );
        }
        output
            .validate(ValidateOptions {
                no_orphans: true,
                ..Default::default()
            })
            .unwrap();
    }
}

#[test]
fn converge_migration_no_orphans_prunes_environment_orphans() {
    let make = |pnpm_version: &str, with_orphan: bool| {
        let mut env = json!({
            "lockfileVersion": "9.0",
            "importers": {
                ".": {
                    "packageManagerDependencies": {
                        "pnpm": {"specifier": pnpm_version, "version": pnpm_version}
                    }
                }
            },
            "packages": {
                format!("pnpm@{pnpm_version}"): {"resolution": {"integrity": "sha512-pnpm"}}
            },
            "snapshots": {
                format!("pnpm@{pnpm_version}"): {}
            }
        });
        if with_orphan {
            env["packages"]["env-orphan@1.0.0"] =
                json!({"resolution": {"integrity": "sha512-orphan"}});
            env["snapshots"]["env-orphan@1.0.0"] = json!({});
        }
        let project = json!({
            "lockfileVersion": "9.0",
            "importers": {".": {}}
        });
        Lockfile::parse(&format!("---\n{env}\n---\n{project}\n")).unwrap()
    };

    let baseline = make("12.19.0", false);
    let candidate = make("12.20.0", true);
    let before_manifest = json!({"packageManager": "pnpm@12.19.0"});
    let after_manifest = json!({"packageManager": "pnpm@12.20.0"});
    let before_cfg =
        WorkspaceConfig::from_pnpm_version(&json!({}), &"12.19.0".parse().unwrap()).unwrap();
    let after_cfg =
        WorkspaceConfig::from_pnpm_version(&json!({}), &"12.20.0".parse().unwrap()).unwrap();
    let changes = [ManifestChange {
        importer: ".",
        before: Some(&before_manifest),
        after: Some(&after_manifest),
    }];

    // Without no_orphans, the installed bootstrap orphan is preserved.
    let kept = converge(
        &baseline,
        &candidate,
        &changes,
        ConvergeOptions {
            baseline_configuration: Some(&before_cfg),
            configuration: Some(&after_cfg),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        kept.environment().unwrap()["snapshots"]
            .get("env-orphan@1.0.0")
            .is_some()
    );

    // With no_orphans, the migration result prunes unreachable environment orphans.
    let pruned = converge(
        &baseline,
        &candidate,
        &changes,
        ConvergeOptions {
            baseline_configuration: Some(&before_cfg),
            configuration: Some(&after_cfg),
            no_orphans: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        pruned.environment().unwrap()["snapshots"]
            .get("env-orphan@1.0.0")
            .is_none()
    );
    assert!(
        pruned.environment().unwrap()["packages"]
            .get("env-orphan@1.0.0")
            .is_none()
    );
    pruned
        .validate(ValidateOptions {
            no_orphans: true,
            canonical: false,
            ..Default::default()
        })
        .unwrap();
}

#[test]
fn repair_no_orphans_prunes_broken_environment_orphans() {
    let broken_env = "\
---
lockfileVersion: '9.0'

importers:

  .:
    configDependencies:
      cfg:
        specifier: 1.0.0
        version: 1.0.0

packages:

  cfg@1.0.0:
    resolution: {integrity: sha512-cfg}

  env-orphan@1.0.0:
    resolution: {integrity: sha512-orphan}

snapshots:

  cfg@1.0.0: {}

  env-orphan@1.0.0:
    dependencies:
      missing-env-dep: 9.9.9
---
lockfileVersion: '9.0'

importers:

  .: {}
";
    let manifests = BTreeMap::from([(".".into(), json!({}))]);
    let config =
        WorkspaceConfig::from_pnpm(&json!({"configDependencies": {"cfg": "1.0.0"}})).unwrap();

    // Without no_orphans, the broken environment orphan fails bootstrap validation.
    assert!(
        repair(
            broken_env,
            &RepairContext {
                manifests: &manifests,
                configuration: &config,
                patches: &BTreeMap::new(),
                parents: &[],
                registry: None,
                no_orphans: false,
            },
        )
        .is_err()
    );

    // With no_orphans, the broken unreachable environment orphan is pruned before validation.
    let repaired = repair(
        broken_env,
        &RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: true,
        },
    )
    .unwrap();
    let env = repaired.environment().unwrap();
    assert!(env["snapshots"].get("env-orphan@1.0.0").is_none());
    assert!(env["packages"].get("env-orphan@1.0.0").is_none());
    assert!(env["snapshots"].get("cfg@1.0.0").is_some());
    repaired
        .validate(ValidateOptions {
            no_orphans: true,
            canonical: false,
            ..Default::default()
        })
        .unwrap();
}
