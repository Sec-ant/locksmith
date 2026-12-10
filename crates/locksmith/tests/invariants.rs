use std::collections::{BTreeMap, BTreeSet};

use locksmith::{
    ConvergeOptions, FormatOptions, Lockfile, ManifestChange, RepairContext, ValidateOptions,
    WorkspaceConfig, converge, merge, package_key, repair, same_snapshot,
};
use serde_json::json;

#[test]
fn yaml_canonical_roundtrip_and_idempotence_for_adversarial_scalars() {
    let tricky_strings = [
        "",
        " ",
        "  ",
        "\n",
        "\n\n",
        " \n",
        "  \n",
        "\n ",
        "\n  \na",
        "\n a\nb",
        " a\nb",
        "a\n\n",
        "a\n   ",
        "\r\n",
        "\r",
        "\t",
        "\0",
        "\u{0085}",
        "\u{00a0}",
        "\u{2028}",
        "\u{2029}",
        "\u{feff}",
        "---",
        "...",
        "<<",
        "~",
        "null",
        "Null",
        "NULL",
        "true",
        "false",
        "True",
        "False",
        "TRUE",
        "FALSE",
        "yes",
        "no",
        "on",
        "off",
        "y",
        "n",
        "Yes",
        "No",
        "On",
        "Off",
        "YES",
        "NO",
        "ON",
        "OFF",
        "0",
        "00",
        "010",
        "0o10",
        "0O10",
        "0x10",
        "0X10",
        "0b10",
        "0B10",
        "0x_10",
        "1_000",
        "10_",
        "_10",
        ".inf",
        "+.inf",
        "-.inf",
        ".Inf",
        ".INF",
        ".nan",
        ".NaN",
        ".NAN",
        "+.nan",
        "-.nan",
        "+.NaN",
        "-.NaN",
        "+.NAN",
        "-.NAN",
        "1.0",
        "-0.0",
        "1e10",
        "1E+10",
        ".5",
        "5.",
        "2020-01-01",
        "2020-01-01T00:00:00Z",
        "a: b",
        "a:b",
        ":a",
        "a:",
        "a # b",
        "a#b",
        "#a",
        "&anchor",
        "*alias",
        "!tag",
        "%YAML",
        "@scope/pkg",
        "'quoted'",
        "\"double\"",
        "{a: 1}",
        "[1, 2]",
        "a, b",
        "- item",
        "? key",
        "a\n---\nb",
        "a\n...\nb",
        "a\n  b\n    c",
        "😀\u{1F600}",
        "\u{E000}",
        "\u{FFFD}",
        "0xdeadbeef",
        "0XDEADBEEF",
        "0o777",
        "0O777",
        "0b1010",
        "0B1010",
        "   \na\n",
        "\n   \na\n",
        "a\n   \n",
        "  \n  a\n",
        " \n  a",
    ];

    for s in tricky_strings {
        let doc = json!({
            "lockfileVersion": "9.0",
            "extra": {
                "val": s,
                "flow_val": [s],
                "nested": { s: s },
            },
            "importers": { ".": {} },
        });
        let raw = serde_json::to_string(&doc).unwrap();
        let lock = Lockfile::parse(&raw).unwrap_or_else(|e| panic!("parse JSON {s:?}: {e}"));
        let yaml = lock
            .to_yaml(FormatOptions {
                canonical: true,
                ..Default::default()
            })
            .unwrap_or_else(|e| panic!("canonical render {s:?}: {e}"));
        // The downstream decoder is independent of the writer / fast reader's
        // scalar classifier. Use the same strict boolean schema for this
        // small, unversioned fixture.
        let decoded: serde_json::Value = serde_saphyr::from_str_with_options(
            &yaml,
            serde_saphyr::options! { strict_booleans: true },
        )
        .unwrap_or_else(|e| panic!("decode canonical {s:?}: {e}\nyaml={yaml:?}"));
        assert_eq!(decoded, doc, "independent roundtrip {s:?}");
        let reparsed = Lockfile::parse(&yaml)
            .unwrap_or_else(|e| panic!("reparse canonical {s:?}: {e}\nyaml={yaml:?}"));
        assert_eq!(reparsed.project(), lock.project(), "roundtrip {s:?}");
        let yaml2 = reparsed
            .to_yaml(FormatOptions {
                canonical: true,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(yaml2, yaml, "canonical idempotence {s:?}");
        reparsed
            .validate(ValidateOptions {
                canonical: true,
                ..Default::default()
            })
            .unwrap_or_else(|e| panic!("validate canonical {s:?}: {e}\nyaml={yaml:?}"));
    }

    // YAML 1.2 plain scalars yes/no/on/off/y/n must parse as strings, not booleans.
    let pnpm_plain_words = "\
lockfileVersion: '9.0'
importers:
  .:
    dependencies:
      on:
        specifier: yes
        version: 1.0.0
      no:
        specifier: off
        version: 1.0.0
packages:
  on@1.0.0:
    resolution: {integrity: sha512-on}
  no@1.0.0:
    resolution: {integrity: sha512-no}
snapshots:
  on@1.0.0: {}
  no@1.0.0: {}
";
    let lock = Lockfile::parse(pnpm_plain_words).unwrap();
    lock.validate(ValidateOptions::default()).unwrap();
    assert_eq!(
        lock.project().unwrap()["importers"]["."]["dependencies"]["on"]["specifier"],
        json!("yes")
    );
    assert_eq!(
        lock.project().unwrap()["importers"]["."]["dependencies"]["no"]["specifier"],
        json!("off")
    );
    let canonical = lock
        .to_yaml(FormatOptions {
            canonical: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        Lockfile::parse(&canonical).unwrap().project(),
        lock.project()
    );
}

#[test]
fn yaml_long_keys_flow_edits_and_numbers_preserve_invariants() {
    for key in [
        "a".repeat(1025),
        "😀".repeat(513),
        format!("'{} '", "a".repeat(1024)),
    ] {
        let raw_yaml = format!(
            "lockfileVersion: '9.0'\nextra:\n  ? {key}\n  : sub: val\nimporters:\n  .: {{}}\n"
        );
        let lock = Lockfile::parse(&raw_yaml).unwrap();
        let yaml = lock
            .to_yaml(FormatOptions {
                canonical: true,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(Lockfile::parse(&yaml).unwrap().project(), lock.project());
    }

    for ch_str in ["\u{2028}", "\u{2029}", "\u{0085}"] {
        let source = "{lockfileVersion: '9.0', extra: {a: 'old'}, importers: {'.': {}}}\n";
        let manifests = BTreeMap::from([
            (".".into(), json!({})),
            (format!("apps/p{ch_str}x"), json!({})),
        ]);
        let ctx = RepairContext {
            manifests: &manifests,
            configuration: &WorkspaceConfig::default(),
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: false,
        };
        let repaired = repair(source, &ctx).unwrap();
        let out = repaired.to_yaml(FormatOptions::default()).unwrap();
        assert_eq!(Lockfile::parse(&out).unwrap().project(), repaired.project());
    }

    for (version, scalar, expected) in [
        ("'9.0'", "-0.0", json!(-0.0)),
        ("'9.0'", "0.0", json!(0.0)),
        ("'9.0'", "1e20", json!(1e20)),
        ("'9.0'", "1e-20", json!(1e-20)),
        ("'9.0'", "9223372036854775807", json!(i64::MAX)),
        ("'9.0'", "-9223372036854775808", json!(i64::MIN)),
        ("'9.0'", "18446744073709551615", json!(u64::MAX)),
        ("9", "0", json!(0)),
        ("9.0", "0", json!(0)),
    ] {
        let num_yaml =
            format!("lockfileVersion: {version}\nextra: {scalar}\nimporters:\n  .: {{}}\n");
        let lock = Lockfile::parse(&num_yaml).unwrap();
        let project = lock.project().unwrap();
        assert_eq!(project["extra"], expected, "{scalar}");
        assert_eq!(project["lockfileVersion"], "9.0");
        let yaml = lock
            .to_yaml(FormatOptions {
                canonical: true,
                ..Default::default()
            })
            .unwrap();
        let reparsed = Lockfile::parse(&yaml).unwrap();
        assert_eq!(reparsed.project(), lock.project(), "{scalar}");
        reparsed
            .validate(ValidateOptions {
                canonical: true,
                ..Default::default()
            })
            .unwrap();
    }

    for src in [
        "\u{feff}lockfileVersion: '9.0'\r\nimporters:\r\n  .: {}\r\n",
        "# header\nlockfileVersion: 9.0\nimporters: {.: {}}\n# footer\n",
        "---\nlockfileVersion: '9.0'\nimporters:\n  .:\n    configDependencies:\n      a: 1.0.0\n...\n---\nlockfileVersion: '9.0'\nimporters:\n  .: {}\n",
    ] {
        let lock = Lockfile::parse(src).unwrap();
        assert_eq!(lock.to_yaml(FormatOptions::default()).unwrap(), src);
    }
}

#[test]
fn override_selector_handles_multi_level_and_spaced_combinators() {
    // Multi-level override selector a>b>c resolves catalog for leaf package `c`.
    let multi = json!({
        "lockfileVersion": "9.0",
        "overrides": { "a>b>c": "2.0.0" },
        "importers": { ".": {} },
        "packages": {
            "a@1.0.0": { "resolution": { "integrity": "sha512-a" } },
            "b@1.0.0": { "resolution": { "integrity": "sha512-b" } },
            "c@2.0.0": { "resolution": { "integrity": "sha512-c" } }
        },
        "snapshots": {
            "a@1.0.0": { "dependencies": { "b": "1.0.0" } },
            "b@1.0.0": { "dependencies": { "c": "2.0.0" } },
            "c@2.0.0": {}
        }
    });
    let lock = Lockfile::parse(&multi.to_string()).unwrap();
    let cfg = WorkspaceConfig::from_pnpm(&json!({
        "overrides": { "a>b>c": "catalog:" },
        "catalog": { "c": "2.0.0" }
    }))
    .unwrap();
    let manifests = BTreeMap::from([(".".into(), json!({}))]);
    lock.validate_workspace(
        &manifests,
        &BTreeSet::new(),
        &cfg,
        &BTreeMap::new(),
        Default::default(),
        |_| Ok(None),
    )
    .unwrap();

    // Spaced override selector "a > b" must not be treated as an unconditional rule for "a > b".
    let spaced = json!({
        "lockfileVersion": "9.0",
        "overrides": { "a > b": "2.0.0" },
        "importers": { ".": { "dependencies": { "a > b": { "specifier": "^1.0.0", "version": "1.0.0" } } } },
        "packages": { "a > b@1.0.0": { "resolution": { "integrity": "sha512-x" } } },
        "snapshots": { "a > b@1.0.0": {} }
    });
    Lockfile::parse(&spaced.to_string())
        .unwrap()
        .validate(Default::default())
        .unwrap();

    // Semver comparators with `>` remain range qualifiers, not parent combinators.
    let semver_gt = json!({
        "lockfileVersion": "9.0",
        "overrides": { "foo@<2.0.0 >1.0.0": "1.5.0" },
        "importers": { ".": { "dependencies": { "foo": { "specifier": "1.5.0", "version": "1.5.0" } } } },
        "packages": { "foo@1.5.0": { "resolution": { "integrity": "sha512-foo" } } },
        "snapshots": { "foo@1.5.0": {} }
    });
    let config = WorkspaceConfig::from_pnpm(&json!({
        "overrides": { "foo@<2.0.0 >1.0.0": "1.5.0" }
    }))
    .unwrap();
    Lockfile::parse(&semver_gt.to_string())
        .unwrap()
        .validate_workspace(
            &BTreeMap::from([(".".into(), json!({"dependencies":{"foo":"1.2.0"}}))]),
            &BTreeSet::new(),
            &config,
            &BTreeMap::new(),
            Default::default(),
            |_| Ok(None),
        )
        .unwrap();
}

#[test]
fn unused_overrides_resolve_the_catalog_by_the_target_package() {
    // pnpm writes the catalog pin even when the selector doesn't match any
    // dependency. A fragment of its range must never become the catalog key.
    for (rule, resolves) in [
        ("foo@<2 >", true),
        ("foo@* || > dist-tag", true),
        ("foo@* > =next", true),
        (">foo", false),
    ] {
        let config = WorkspaceConfig::from_pnpm(&json!({
            "catalog": {"foo": "1.5.0"},
            "overrides": {rule: "catalog:"}
        }))
        .unwrap();
        let lock = Lockfile::parse(
            &json!({
                "lockfileVersion": "9.0",
                "overrides": {rule: "1.5.0"},
                "importers": {".": {}}
            })
            .to_string(),
        )
        .unwrap();
        let result = lock.validate_workspace(
            &BTreeMap::from([(".".into(), json!({}))]),
            &BTreeSet::new(),
            &config,
            &BTreeMap::new(),
            Default::default(),
            |_| Ok(None),
        );
        assert_eq!(result.is_ok(), resolves, "{rule}: {result:?}");
    }
}

#[test]
fn semver_comparators_after_a_parent_selector_remain_part_of_the_range() {
    for range in [
        ">=1.0.0\t>1.1.0",
        ">=1.0.0\n>1.1.0",
        ">=1.0.0\u{00a0}>1.1.0",
        ">=1.0.0\u{feff}>1.1.0",
        ">1.1.0",
        " >1.1.0",
        "<1.0.0 || >1.1.0",
        "~>1",
        "~> 1",
        "~ >1",
    ] {
        let overrides = json!({format!("app>foo@{range}"): "1.5.0"});
        let lock = Lockfile::parse(&json!({
            "lockfileVersion": "9.0",
            "overrides": overrides,
            "importers": {".": {"dependencies": {"foo": {"specifier": "1.5.0", "version": "1.5.0"}}}},
            "packages": {"foo@1.5.0": {"resolution": {"integrity": "sha512-foo"}}},
            "snapshots": {"foo@1.5.0": {}}
        }).to_string()).unwrap();
        let config = WorkspaceConfig::from_pnpm(&json!({"overrides": overrides})).unwrap();
        lock.validate_workspace(
            &BTreeMap::from([(
                ".".into(),
                json!({"name":"app","dependencies":{"foo":"1.2.0"}}),
            )]),
            &BTreeSet::new(),
            &config,
            &BTreeMap::new(),
            Default::default(),
            |_| Ok(None),
        )
        .unwrap_or_else(|e| panic!("range {range:?}: {e}"));
    }
}

#[test]
fn same_snapshot_is_an_equivalence_relation_only_over_boolean_optional() {
    let a = json!({"dependencies": {"x": "1.0.0"}});
    let b = json!({"dependencies": {"x": "1.0.0"}, "optional": true});
    let c = json!({"dependencies": {"x": "1.0.0"}, "optional": false});
    let bogus = json!({"dependencies": {"x": "1.0.0"}, "optional": "bogus"});

    assert!(same_snapshot(&a, &b));
    assert!(same_snapshot(&b, &c));
    assert!(same_snapshot(&a, &c));
    assert!(!same_snapshot(&a, &bogus));
    assert!(!same_snapshot(&b, &bogus));
    assert!(same_snapshot(&bogus, &bogus));
}

#[test]
fn converge_and_merge_algebraic_invariants_and_known_boundaries() {
    // Converge idempotence: converge(c1, cand, noop) == c1 and converge(base, c1, chg) == c1.
    let base = Lockfile::parse(
        "\
lockfileVersion: '9.0'
importers:
  .:
    dependencies:
      a:
        specifier: ^1.0.0
        version: 1.0.0
packages:
  a@1.0.0:
    resolution: {integrity: sha512-a1}
snapshots:
  a@1.0.0: {}
",
    )
    .unwrap();
    let cand = Lockfile::parse(
        "\
lockfileVersion: '9.0'
importers:
  .:
    dependencies:
      a:
        specifier: ^1.0.0
        version: 1.1.0
      b:
        specifier: ^2.0.0
        version: 2.0.0
packages:
  a@1.1.0:
    resolution: {integrity: sha512-a11}
  b@2.0.0:
    resolution: {integrity: sha512-b2}
snapshots:
  a@1.1.0: {}
  b@2.0.0: {}
",
    )
    .unwrap();
    let before = json!({"dependencies": {"a": "^1.0.0"}});
    let after = json!({"dependencies": {"a": "^1.0.0", "b": "^2.0.0"}});
    let c1 = converge(
        &base,
        &cand,
        &[ManifestChange {
            importer: ".",
            before: Some(&before),
            after: Some(&after),
        }],
        ConvergeOptions::default(),
    )
    .unwrap();
    let c2 = converge(
        &c1,
        &cand,
        &[ManifestChange {
            importer: ".",
            before: Some(&after),
            after: Some(&after),
        }],
        ConvergeOptions::default(),
    )
    .unwrap();
    assert_eq!(c1.project(), c2.project());
    let c3 = converge(
        &base,
        &c1,
        &[ManifestChange {
            importer: ".",
            before: Some(&before),
            after: Some(&after),
        }],
        ConvergeOptions::default(),
    )
    .unwrap();
    assert_eq!(c1.project(), c3.project());

    // Plain three-way merge breaks unconstrained override
    // insertion ties in parent (ours-first) order, so concurrent additions targeting the same
    // package are intentionally non-commutative unless contextual resolution orders them.
    let base_ov =
        Lockfile::parse("lockfileVersion: '9.0'\noverrides:\n  base: 1.0.0\nimporters: {.: {}}\n")
            .unwrap();
    let ours_ov = Lockfile::parse(
        "lockfileVersion: '9.0'\noverrides:\n  base: 1.0.0\n  'foo@^1.0.0': 1.5.0\nimporters: {.: {}}\n",
    )
    .unwrap();
    let theirs_ov = Lockfile::parse(
        "lockfileVersion: '9.0'\noverrides:\n  base: 1.0.0\n  'foo@>=1.0.0': 1.9.0\nimporters: {.: {}}\n",
    )
    .unwrap();
    let m1 = merge(&base_ov, &ours_ov, &theirs_ov, None).unwrap();
    let m2 = merge(&base_ov, &theirs_ov, &ours_ov, None).unwrap();
    let k1: Vec<_> = m1.project().unwrap()["overrides"]
        .as_object()
        .unwrap()
        .keys()
        .collect();
    let k2: Vec<_> = m2.project().unwrap()["overrides"]
        .as_object()
        .unwrap()
        .keys()
        .collect();
    assert_eq!(k1, ["base", "foo@^1.0.0", "foo@>=1.0.0"]);
    assert_eq!(k2, ["base", "foo@>=1.0.0", "foo@^1.0.0"]);
}

#[test]
fn package_keys_strip_trailing_groups_after_a_nonempty_locator() {
    assert_eq!(
        package_key("foo@file:packages/lib(v1)"),
        "foo@file:packages/lib"
    );
    assert_eq!(package_key("(peer@1.0.0)"), "(peer@1.0.0)");
    assert_eq!(package_key("foo@file:lib(v1))"), "foo@file:lib(v1))");
}

#[test]
fn external_importer_relative_link_cannot_corrupt_path() {
    use std::collections::BTreeMap;

    // External workspace member `../ext` linking to internal member `packages/lib` cannot
    // compute a relative POSIX path without knowing the root directory's basename.
    // Previously relative_path("../ext", "packages/lib") silently returned "../../packages/lib",
    // which resolves via linked_importer("../ext", "../../packages/lib") to "../../packages/lib"
    // instead of "packages/lib".
    let lock = Lockfile::parse(
        "\
lockfileVersion: '9.0'
importers:
  .: {}
  ../ext: {}
  packages/lib: {}
",
    )
    .unwrap();
    let config = WorkspaceConfig::default();
    let manifests = BTreeMap::from([
        (".".into(), json!({"name": "root"})),
        (
            "../ext".into(),
            json!({"name": "ext", "version": "1.0.0", "dependencies": {"lib": "workspace:*"}}),
        ),
        (
            "packages/lib".into(),
            json!({"name": "lib", "version": "1.0.0"}),
        ),
    ]);
    let ctx = locksmith::MergeContext {
        target: locksmith::MergeTarget::Ours,
        manifests: &manifests,
        configurations: [&config, &config, &config],
        configuration: &config,
        patches: &BTreeMap::new(),
        registry: None,
    };
    let err = merge(&lock, &lock, &lock, Some(&ctx))
        .expect_err("external-to-internal workspace link without root basename must fail cleanly");
    assert!(matches!(
        err,
        locksmith::LockfileError::ResolutionRequired { .. }
    ));

    // Symmetric valid case (lead_dots(from) <= lead_dots(to)): internal -> external succeeds!
    let lock_in = Lockfile::parse(
        "\
lockfileVersion: '9.0'
importers:
  .: {}
  ../ext: {}
  packages/app:
    dependencies:
      ext:
        specifier: workspace:*
        version: link:../../../ext
",
    )
    .unwrap();
    let manifests_in = BTreeMap::from([
        (".".into(), json!({"name": "root"})),
        ("../ext".into(), json!({"name": "ext", "version": "1.0.0"})),
        (
            "packages/app".into(),
            json!({"name": "app", "version": "1.0.0", "dependencies": {"ext": "workspace:*"}}),
        ),
    ]);
    let ctx_in = locksmith::MergeContext {
        target: locksmith::MergeTarget::Ours,
        manifests: &manifests_in,
        configurations: [&config, &config, &config],
        configuration: &config,
        patches: &BTreeMap::new(),
        registry: None,
    };
    let merged = merge(&lock_in, &lock_in, &lock_in, Some(&ctx_in)).unwrap();
    assert_eq!(
        merged.project().unwrap()["importers"]["packages/app"]["dependencies"]["ext"]["version"],
        "link:../../../ext"
    );
}

#[test]
fn override_selector_handles_v_prefix_and_digit_packages() {
    // A `v`-prefixed semver comparator (`>v1.0.0`) must NOT split as parent>child.
    // A spaced parent selector targeting digit-prefixed npm packages
    // (`app > 3d-view`, `app@1.0.0 > 7zip-bin@^5.0.0`) MUST split at the parent-child `>`.
    // A compound `>=` + `>` range (`bar@>=1.0.0 >1.1.0`)
    // must NOT split at the second `>`.
    let lock = Lockfile::parse(
        "\
lockfileVersion: '9.0'
overrides:
  'foo@<2.0.0 >v1.0.0': 1.5.0
  'bar@>=1.0.0 >1.1.0': 1.8.0
  'app > 3d-view': 2.0.0
  'app@1.0.0 > 7zip-bin@^5.0.0': 5.2.0
importers:
  .:
    dependencies:
      foo:
        specifier: 1.5.0
        version: 1.5.0
      bar:
        specifier: 1.8.0
        version: 1.8.0
      3d-view:
        specifier: 2.0.0
        version: 2.0.0
      7zip-bin:
        specifier: 5.2.0
        version: 5.2.0
packages:
  foo@1.5.0:
    resolution: {integrity: sha512-foo}
  bar@1.8.0:
    resolution: {integrity: sha512-bar}
  3d-view@2.0.0:
    resolution: {integrity: sha512-3d}
  7zip-bin@5.2.0:
    resolution: {integrity: sha512-7z}
snapshots:
  foo@1.5.0: {}
  bar@1.8.0: {}
  3d-view@2.0.0: {}
  7zip-bin@5.2.0: {}
",
    )
    .unwrap();
    let config = WorkspaceConfig::from_pnpm(&json!({
        "overrides": {
            "foo@<2.0.0 >v1.0.0": "1.5.0",
            "bar@>=1.0.0 >1.1.0": "1.8.0",
            "app > 3d-view": "2.0.0",
            "app@1.0.0 > 7zip-bin@^5.0.0": "5.2.0"
        }
    }))
    .unwrap();
    let root = json!({
        "name": "app",
        "version": "1.0.0",
        "dependencies": {
            "foo": "1.2.0",
            "bar": "1.5.0",
            "3d-view": "^1.0.0",
            "7zip-bin": "5.1.0"
        }
    });
    let manifests = std::collections::BTreeMap::from([(".".into(), root)]);
    lock.validate_workspace(
        &manifests,
        &std::collections::BTreeSet::new(),
        &config,
        &std::collections::BTreeMap::new(),
        ValidateOptions::default(),
        |_| Ok(None),
    )
    .expect("override_selector must handle >v1.0.0 comparators and digit-prefixed target packages");
}
