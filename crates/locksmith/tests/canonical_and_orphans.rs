use std::collections::BTreeMap;

use locksmith::{
    ConvergeOptions, DocumentKind, FormatOptions, Lockfile, LockfileError, ManifestChange,
    RepairContext, ValidateOptions, WorkspaceConfig, converge, merge, repair,
};
use serde_json::json;

#[test]
fn pnpm_9_to_12_fixtures_are_canonical_and_orphan_free() {
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    for version in ["pnpm9", "pnpm10", "pnpm11", "pnpm12"] {
        for name in ["base.yaml", "ours.yaml", "theirs.yaml"] {
            let path = manifest_dir.join("tests/fixtures").join(version).join(name);
            let text = std::fs::read_to_string(&path).unwrap();
            let lock = Lockfile::parse(&text).unwrap();
            lock.validate(ValidateOptions {
                no_orphans: true,
                canonical: true,
                ..Default::default()
            })
            .unwrap_or_else(|err| panic!("{version}/{name} failed canonical validation: {err}"));
            assert_eq!(
                lock.to_yaml(FormatOptions {
                    canonical: true,
                    ..Default::default()
                })
                .unwrap(),
                text,
                "{version}/{name} canonical rendering mismatch"
            );
        }
    }
}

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
fn canonical_validates_key_order_formatting_and_preserves_overrides_order() {
    // Valid canonical lockfile with deliberately non-alphabetical overrides.
    let valid = "\
lockfileVersion: '9.0'

settings:
  autoInstallPeers: true
  excludeLinksFromLockfile: false

catalogs:
  default:
    alpha:
      specifier: 1.0.0
      version: 1.0.0
    beta:
      specifier: 2.0.0
      version: 2.0.0

overrides:
  zeta: 1.0.0
  gamma: 2.0.0

importers:

  .:
    dependencies:
      alpha:
        specifier: 'catalog:'
        version: 1.0.0

packages:

  alpha@1.0.0:
    resolution: {integrity: sha512-alpha}
    engines: {node: '>=18'}

snapshots:

  alpha@1.0.0: {}
";
    let lock = Lockfile::parse(valid).unwrap();
    lock.validate(ValidateOptions {
        no_orphans: true,
        canonical: true,
        ..Default::default()
    })
    .unwrap();
    assert_eq!(
        lock.to_yaml(FormatOptions {
            canonical: true,
            ..Default::default()
        })
        .unwrap(),
        valid
    );

    // Out-of-order top-level keys (packages before importers).
    let bad_root = "\
lockfileVersion: '9.0'

packages:

  alpha@1.0.0:
    resolution: {integrity: sha512-alpha}

importers:

  .: {}

snapshots:

  alpha@1.0.0: {}
";
    let Err(LockfileError::InvalidGraph(issues)) =
        Lockfile::parse(bad_root)
            .unwrap()
            .validate(ValidateOptions {
                no_orphans: false,
                canonical: true,
                ..Default::default()
            })
    else {
        panic!("expected canonical order error for top-level keys");
    };
    assert!(issues.iter().any(|i| i.path.is_empty()));

    // Out-of-order fields inside a packages entry (engines before resolution).
    let bad_record = "\
lockfileVersion: '9.0'

importers:

  .: {}

packages:

  alpha@1.0.0:
    engines: {node: '>=18'}
    resolution: {integrity: sha512-alpha}

snapshots:

  alpha@1.0.0: {}
";
    let Err(LockfileError::InvalidGraph(issues)) =
        Lockfile::parse(bad_record)
            .unwrap()
            .validate(ValidateOptions {
                no_orphans: false,
                canonical: true,
                ..Default::default()
            })
    else {
        panic!("expected canonical order error for package fields");
    };
    assert!(issues.iter().any(|i| i.path == ["packages", "alpha@1.0.0"]));

    // Non-canonical CRLF line endings.
    let crlf = valid.replace('\n', "\r\n");
    let Err(LockfileError::InvalidGraph(issues)) =
        Lockfile::parse(&crlf).unwrap().validate(ValidateOptions {
            no_orphans: false,
            canonical: true,
            ..Default::default()
        })
    else {
        panic!("expected canonical error for CRLF");
    };
    assert!(issues.iter().any(|i| i.message.contains("LF")));

    // Non-canonical formatting (double quotes / flow importers / comment) fails validate --canonical,
    // and canonical rendering fixes it while preserving overrides order.
    let messy = "\
# comment
lockfileVersion: \"9.0\"
overrides:
  zeta: 1.0.0
  alpha: 2.0.0
importers: {.: {}}
";
    let messy_lock = Lockfile::parse(messy).unwrap();
    assert!(
        messy_lock
            .validate(ValidateOptions {
                no_orphans: false,
                canonical: true,
                ..Default::default()
            })
            .is_err()
    );
    // Default to_yaml still returns exact input bytes.
    assert_eq!(messy_lock.to_yaml(FormatOptions::default()).unwrap(), messy);

    // Canonical merge output preserves overrides order and passes validate --canonical.
    let merged = merge(&messy_lock, &messy_lock, &messy_lock, None).unwrap();
    let canonical_out = merged
        .to_yaml(FormatOptions {
            canonical: true,
            ..Default::default()
        })
        .unwrap();
    let reparsed = Lockfile::parse(&canonical_out).unwrap();
    reparsed
        .validate(ValidateOptions {
            no_orphans: true,
            canonical: true,
            ..Default::default()
        })
        .unwrap();
    let override_keys: Vec<_> = reparsed.project().unwrap()["overrides"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(override_keys, ["zeta", "alpha"]);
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

#[test]
fn validate_canonical_checks_edited_in_memory_lockfiles() {
    let baseline_yaml = "\
# leading comment
lockfileVersion: '9.0'

importers:

  .:
    dependencies:
      live:
        specifier: ^1.0.0
        version: 1.0.0

packages:

  live@1.0.0:
    resolution: {integrity: sha512-live}

snapshots:

  live@1.0.0: {}
";
    let candidate_yaml = baseline_yaml.replace("^1.0.0", "'^1.0.0 || ^2.0.0'");
    let baseline = Lockfile::parse(baseline_yaml).unwrap();
    let candidate = Lockfile::parse(&candidate_yaml).unwrap();
    let before = json!({"dependencies": {"live": "^1.0.0"}});
    let after = json!({"dependencies": {"live": "^1.0.0 || ^2.0.0"}});

    // Specifier-only convergence mutates the Project Arc while default rendering
    // still reuses the leading comment prefix.
    let edited = converge(
        &baseline,
        &candidate,
        &[ManifestChange {
            importer: ".",
            before: Some(&before),
            after: Some(&after),
        }],
        ConvergeOptions::default(),
    )
    .unwrap();
    assert!(
        edited
            .validate(ValidateOptions {
                no_orphans: false,
                canonical: true,
                ..Default::default()
            })
            .is_err()
    );

    // Re-rendering with canonical: true produces a canonical lockfile.
    let canonical = edited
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
fn canonical_matches_javascript_array_index_key_order() {
    // Per ECMA-262 / V8 Object.keys (used by pnpm), array-index keys ("2", "10")
    // enumerate numerically before non-index keys ("." and "apps/web").
    let canonical_numeric = "\
lockfileVersion: '9.0'

importers:

  '2': {}

  '10': {}

  .: {}

  apps/web: {}
";
    let lock = Lockfile::parse(canonical_numeric).unwrap();
    lock.validate(ValidateOptions {
        no_orphans: true,
        canonical: true,
        ..Default::default()
    })
    .unwrap();
    assert_eq!(
        lock.to_yaml(FormatOptions {
            canonical: true,
            ..Default::default()
        })
        .unwrap(),
        canonical_numeric
    );

    // Swapping "10" before "2" must fail canonical validation and canonicalize back.
    let unsorted_numeric = "\
lockfileVersion: '9.0'

importers:

  '10': {}

  '2': {}

  .: {}

  apps/web: {}
";
    let unsorted = Lockfile::parse(unsorted_numeric).unwrap();
    assert!(
        unsorted
            .validate(ValidateOptions {
                no_orphans: false,
                canonical: true,
                ..Default::default()
            })
            .is_err()
    );
    assert_eq!(
        unsorted
            .to_yaml(FormatOptions {
                canonical: true,
                ..Default::default()
            })
            .unwrap(),
        canonical_numeric
    );
}

#[test]
fn canonical_preserves_pnpm_settings_field_order() {
    // pnpm emits `peersSuffixMaxLength` before `injectWorkspacePackages`
    // rather than sorting `settings` alphabetically.
    let pnpm_settings = "\
lockfileVersion: '9.0'

settings:
  autoInstallPeers: true
  excludeLinksFromLockfile: false
  peersSuffixMaxLength: 500
  injectWorkspacePackages: true

importers:

  .: {}
";
    let lock = Lockfile::parse(pnpm_settings).unwrap();
    lock.validate(ValidateOptions {
        no_orphans: true,
        canonical: true,
        ..Default::default()
    })
    .unwrap();
    assert_eq!(
        lock.to_yaml(FormatOptions {
            canonical: true,
            ..Default::default()
        })
        .unwrap(),
        pnpm_settings
    );
}

#[test]
fn non_string_transitive_peer_dependencies_rejected_without_panicking() {
    let invalid = "\
lockfileVersion: '9.0'

importers:

  .:
    dependencies:
      a:
        specifier: 1.0.0
        version: 1.0.0

packages:

  a@1.0.0:
    resolution: {integrity: sha512-a}

snapshots:

  a@1.0.0:
    transitivePeerDependencies:
      - 123
";
    let err = Lockfile::parse(invalid).unwrap_err();
    assert_eq!(err.code(), "INVALID_GRAPH");
}

#[test]
fn duplicate_snapshot_recovery_validates_peer_declarations_without_panicking() {
    let duplicate_with_bad_peers = "\
lockfileVersion: '9.0'
importers:
  .:
    dependencies:
      a:
        specifier: 1.0.0
        version: 1.0.0
packages:
  a@1.0.0:
    resolution: {integrity: sha512-a}
    peerDependencies:
      host: 123
snapshots:
  a@1.0.0: {}
  a@1.0.0:
    optional: true
";
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies": {"a": "1.0.0"}}))]);
    let cfg = WorkspaceConfig::default();
    let err = merge(
        duplicate_with_bad_peers,
        duplicate_with_bad_peers,
        duplicate_with_bad_peers,
        Some(&locksmith::MergeContext {
            target: locksmith::MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&cfg, &cfg, &cfg],
            configuration: &cfg,
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap_err();
    assert_eq!(err.code(), "INVALID_GRAPH");
}

#[test]
fn converge_validates_baseline_even_with_baseline_configuration() {
    let broken_baseline = Lockfile::parse(
        "\
lockfileVersion: '9.0'
importers:
  .:
    dependencies:
      a:
        specifier: 1.0.0
        version: 1.0.0
packages: {}
snapshots: {}
",
    )
    .unwrap();
    let valid_candidate = Lockfile::parse(
        "\
lockfileVersion: '9.0'
importers:
  .:
    dependencies:
      a:
        specifier: 1.0.0
        version: 1.0.0
packages:
  a@1.0.0:
    resolution: {integrity: sha512-a}
snapshots:
  a@1.0.0: {}
",
    )
    .unwrap();
    let cfg = WorkspaceConfig::default();
    let manifest = json!({"dependencies": {"a": "1.0.0"}});
    let err = converge(
        &broken_baseline,
        &valid_candidate,
        &[ManifestChange {
            importer: ".",
            before: Some(&manifest),
            after: Some(&manifest),
        }],
        ConvergeOptions {
            baseline_configuration: Some(&cfg),
            configuration: Some(&cfg),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert_eq!(err.code(), "INVALID_GRAPH");
}

#[test]
fn canonical_uses_pnpm9_importer_order_when_version_is_known_and_defaults_to_pnpm10() {
    let pnpm9_lock = "\
lockfileVersion: '9.0'

importers:

  .:
    dependencies:
      a:
        specifier: 1.0.0
        version: 1.0.0
    optionalDependencies:
      opt:
        specifier: 1.0.0
        version: 1.0.0
    devDependencies:
      dev:
        specifier: 1.0.0
        version: 1.0.0
    dependenciesMeta:
      a:
        injected: true

packages:

  a@1.0.0:
    resolution: {integrity: sha512-a}

  dev@1.0.0:
    resolution: {integrity: sha512-dev}

  opt@1.0.0:
    resolution: {integrity: sha512-opt}

snapshots:

  a@1.0.0: {}

  dev@1.0.0: {}

  opt@1.0.0:
    optional: true
";
    let lock = Lockfile::parse(pnpm9_lock).unwrap();
    // Known pnpm 9: dependencies, optionalDependencies, devDependencies, dependenciesMeta.
    assert_eq!(
        lock.to_yaml(FormatOptions {
            canonical: true,
            pnpm_major: Some(9),
        })
        .unwrap(),
        pnpm9_lock
    );
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({
            "packageManager": "pnpm@9.15.9",
            "dependencies": {"a": "1.0.0"},
            "optionalDependencies": {"opt": "1.0.0"},
            "devDependencies": {"dev": "1.0.0"},
            "dependenciesMeta": {"a": {"injected": true}}
        }),
    )]);
    let pnpm9_cfg =
        WorkspaceConfig::from_pnpm_version(&json!({}), &"9.15.9".parse().unwrap()).unwrap();
    lock.validate_workspace(
        &manifests,
        &Default::default(),
        &pnpm9_cfg,
        &BTreeMap::new(),
        ValidateOptions {
            no_orphans: true,
            canonical: true,
            ..Default::default()
        },
        |_| Ok(None),
    )
    .unwrap();

    // Unknown version or pnpm 10–12 defaults to lexicographic order:
    // dependencies, dependenciesMeta, devDependencies, optionalDependencies.
    let pnpm10_rendered = lock
        .to_yaml(FormatOptions {
            canonical: true,
            pnpm_major: None,
        })
        .unwrap();
    assert!(
        pnpm10_rendered.find("dependenciesMeta:").unwrap()
            < pnpm10_rendered.find("devDependencies:").unwrap()
    );
    assert!(
        pnpm10_rendered.find("devDependencies:").unwrap()
            < pnpm10_rendered.find("optionalDependencies:").unwrap()
    );
    assert!(
        lock.validate(ValidateOptions {
            no_orphans: true,
            canonical: true,
            ..Default::default()
        })
        .is_err()
    );
    lock.validate(ValidateOptions {
        no_orphans: true,
        canonical: true,
        pnpm_major: Some(9),
    })
    .unwrap();
    Lockfile::parse(&pnpm10_rendered)
        .unwrap()
        .validate(ValidateOptions {
            no_orphans: true,
            canonical: true,
            ..Default::default()
        })
        .unwrap();
}

#[test]
fn canonical_enforces_known_settings_order_while_default_preserves_input() {
    let swapped = "\
lockfileVersion: '9.0'

settings:
  excludeLinksFromLockfile: false
  autoInstallPeers: true

importers:

  .: {}
";
    let lock = Lockfile::parse(swapped).unwrap();
    // Default rendering preserves the original settings order untouched.
    assert_eq!(lock.to_yaml(FormatOptions::default()).unwrap(), swapped);
    // Canonical validation rejects reversed known settings keys.
    let Err(LockfileError::InvalidGraph(issues)) = lock.validate(ValidateOptions {
        no_orphans: true,
        canonical: true,
        ..Default::default()
    }) else {
        panic!("expected settings order validation error");
    };
    assert!(issues.iter().any(|i| i.path == ["settings"]));
    // Canonical rendering reorders known settings keys and passes canonical validation.
    let canonical = lock
        .to_yaml(FormatOptions {
            canonical: true,
            ..Default::default()
        })
        .unwrap();
    assert!(
        canonical.find("autoInstallPeers:").unwrap()
            < canonical.find("excludeLinksFromLockfile:").unwrap()
    );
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
fn canonical_preserves_trailing_newlines_in_keep_block_scalars() {
    // At EOF: `zzNote: "hello\n\n"` renders as `|+` and must round-trip without OutputMismatch.
    let at_eof =
        Lockfile::parse("lockfileVersion: '9.0'\nimporters: {'.': {}}\nzzNote: \"hello\\n\\n\"\n")
            .unwrap();
    let eof_canonical = at_eof
        .to_yaml(FormatOptions {
            canonical: true,
            ..Default::default()
        })
        .unwrap();
    let eof_reparsed = Lockfile::parse(&eof_canonical).unwrap();
    assert_eq!(
        eof_reparsed.project().unwrap()["zzNote"],
        json!("hello\n\n")
    );
    eof_reparsed
        .validate(ValidateOptions {
            no_orphans: true,
            canonical: true,
            ..Default::default()
        })
        .unwrap();

    // Before another top-level entry: `zzNote` followed by `zzOther`.
    let before_entry = Lockfile::parse(
        "lockfileVersion: '9.0'\nimporters: {'.': {}}\nzzNote: \"hello\\n\\n\"\nzzOther: 1\n",
    )
    .unwrap();
    let mid_canonical = before_entry
        .to_yaml(FormatOptions {
            canonical: true,
            ..Default::default()
        })
        .unwrap();
    let mid_reparsed = Lockfile::parse(&mid_canonical).unwrap();
    assert_eq!(
        mid_reparsed.project().unwrap()["zzNote"],
        json!("hello\n\n")
    );
    assert_eq!(mid_reparsed.project().unwrap()["zzOther"], json!(1));
    mid_reparsed
        .validate(ValidateOptions {
            no_orphans: true,
            canonical: true,
            ..Default::default()
        })
        .unwrap();
}
