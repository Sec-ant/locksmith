use locksmith::{
    ConvergeOptions, FormatOptions, Lockfile, LockfileError, ManifestChange, ValidateOptions,
    WorkspaceConfig, converge, merge,
};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn canonical_roundtrips_ambiguous_strings_controls_and_composite_values() {
    let strings = [
        "0_1",
        "2001-12-14 21:59:43.123",
        "2001-12-14T21:59:43",
        "2001-12-14 21:59:43 -5:30",
        "2001-12-14T21:59:43+5",
        "2001-12-14x21:59:43",
        "2001-12-14T21:59:43foo",
        "2001-12-14T21:59",
        "\u{1}\u{7}\u{8}\u{b}\u{c}\u{1b}\"\\",
    ];
    let long_key = "extension-".repeat(115);
    let expected = json!({
        "lockfileVersion": "9.0",
        "time": {"a@1.0.0": "2025-01-01T00:00:00Z"},
        "importers": {".": {}},
        "extra": {
            "strings": strings,
            "os": [true, 1, null, ["one", "two"], {"name": "value"}],
            "nested": [[1, 2], [{"key": "value"}, {}]],
            long_key.clone(): ["one", "two"]
        }
    });
    let yaml = format!(
        "lockfileVersion: '9.0'\ntime: {}\nimporters: {{'.': {{}}}}\nextra:\n  strings: {}\n  os: {}\n  nested: {}\n  ? {long_key}\n  : [one, two]\n",
        expected["time"],
        expected["extra"]["strings"],
        expected["extra"]["os"],
        expected["extra"]["nested"]
    );
    let canonical = Lockfile::parse(&yaml)
        .unwrap()
        .to_yaml(FormatOptions {
            canonical: true,
            ..Default::default()
        })
        .unwrap();
    let reparsed = Lockfile::parse(&canonical).unwrap();
    assert_eq!(reparsed.project(), Some(&expected));
    reparsed
        .validate(ValidateOptions {
            canonical: true,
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
  extension: preserved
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
    assert!(canonical.contains(
        "  autoInstallPeers: true\n  extension: preserved\n  excludeLinksFromLockfile: false\n"
    ));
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

#[test]
fn canonical_bootstrap_separator_matches_pnpm_and_accepts_the_previous_output() {
    // pnpm 11.0.0 and 12.29.0 produce identical bytes for this config dependency.
    let native = include_str!("../fixtures/config-dependency.yaml");
    let legacy = native.replacen("\n\n---\n", "\n---\n", 1);
    for major in [11, 12] {
        let format = FormatOptions {
            canonical: true,
            pnpm_major: Some(major),
        };
        let check = ValidateOptions {
            canonical: true,
            pnpm_major: Some(major),
            ..Default::default()
        };
        for input in [native, legacy.as_str()] {
            let lock = Lockfile::parse(input).unwrap();
            assert_eq!(lock.to_yaml(Default::default()).unwrap(), input);
            assert_eq!(lock.to_yaml(format).unwrap(), native);
            lock.validate(check).unwrap();
        }
        for bad in [
            native.replacen("\n\n---\n", "\n\n\n---\n", 1),
            legacy.replacen("snapshots:\n\n", "snapshots:\n\n\n", 1),
            legacy.replace('\n', "\r\n"),
        ] {
            assert!(matches!(
                Lockfile::parse(&bad).unwrap().validate(check),
                Err(LockfileError::InvalidGraph(_))
            ));
        }
    }
}

#[test]
fn canonical_bootstrap_separator_preserves_a_final_keep_scalar() {
    let yaml = "---\nlockfileVersion: '9.0'\nimporters: {'.': {configDependencies: {}}}\nzzNote: |+\n  hello\n\n---\nlockfileVersion: '9.0'\nimporters: {'.': {}}\n";
    let canonical = Lockfile::parse(yaml)
        .unwrap()
        .to_yaml(FormatOptions {
            canonical: true,
            ..Default::default()
        })
        .unwrap();
    let reparsed = Lockfile::parse(&canonical).unwrap();
    assert_eq!(reparsed.environment().unwrap()["zzNote"], "hello\n\n");
    reparsed
        .validate(ValidateOptions {
            canonical: true,
            ..Default::default()
        })
        .unwrap();
}
