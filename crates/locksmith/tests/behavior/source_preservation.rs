use super::{graph, lock};
use locksmith::{Lockfile, LockfileError, merge};
use serde_json::json;

#[test]
fn rejects_duplicate_keys_within_a_mapping_but_allows_same_package_in_both_sections() {
    let valid = "lockfileVersion: '9.0'\npackages:\n  ws@8.22.2:\n    resolution: {integrity: sha512-test}\nsnapshots:\n  ws@8.22.2: {}\n";
    Lockfile::parse(valid)
        .unwrap()
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    let broken = valid.replace("snapshots:", "  ws@8.22.2: {}\nsnapshots:");
    assert!(matches!(
        Lockfile::parse(&broken),
        Err(LockfileError::Parse(_))
    ));
    assert!(matches!(
        Lockfile::parse("lockfileVersion: '9.0'\nsettings: {a: 1, a: 2}"),
        Err(LockfileError::Parse(_))
    ));
}

#[test]
fn rejects_invalid_yaml_and_experimental_or_legacy_formats() {
    for text in [
        "",
        "null",
        "[]",
        "lockfileVersion: [",
        "importers: {}",
        "lockfileVersion: '9.0'\nimporters: null",
        "lockfileVersion: '9.0'\n...\nlockfileVersion: '9.0'\n",
        "lockfileVersion: '9.0'\nextra: a\u{1}b\n",
        "lockfileVersion: '9.0'\nextra: \"a\u{1}b\"\n",
        "lockfileVersion: '9.0'\npackages:\n  @scope/pkg@1.0.0: {}\n",
        "lockfileVersion: '9.0'\nmetadata #comment: value\n",
        "lockfileVersion: '9.0'\nplatforms: [linux #comment]\n",
    ] {
        assert!(Lockfile::parse(text).is_err(), "accepted {text:?}");
    }
    for version in ["6.0", "9.1", "10.0", "12.0", "13.0"] {
        assert!(matches!(
            Lockfile::parse(&format!("lockfileVersion: '{version}'")),
            Err(LockfileError::UnsupportedVersion { .. })
        ));
    }
    Lockfile::parse("lockfileVersion: 9.0\nimporters: {}").unwrap();
}

#[test]
fn yaml_preserves_literal_backslashes_and_unseparated_hashes() {
    let yaml = r#"lockfileVersion: '9.0'
importers:
  app:
    publishDirectory: 'dist\new'
metadata:
  escaped: "dist\\new"
  revisions: [pkg#release, pkg#main]
"#;
    let lock = Lockfile::parse(yaml).unwrap();
    let project = lock.project().unwrap();
    assert_eq!(project["importers"]["app"]["publishDirectory"], r"dist\new");
    assert_eq!(project["metadata"]["escaped"], r"dist\new");
    assert_eq!(
        project["metadata"]["revisions"],
        json!(["pkg#release", "pkg#main"])
    );
}

#[test]
fn source_rendering_preserves_unusual_unchanged_values() {
    let source = "lockfileVersion: '9.0'\nmarker:\n  hello\nextra: ['name': value]\nos:\n- linux # supported platform\n- 'win#32'\n- darwin  \nimporters:\n  app: {}\n";
    let base = Lockfile::parse(source).unwrap();
    let current = Lockfile::parse(&source.replace("marker:", "current: true\nmarker:")).unwrap();
    let donor =
        Lockfile::parse(&source.replace("app: {}", "app:\n    publishDirectory: dist")).unwrap();
    let result = merge(&base, &current, &donor, None).unwrap();
    let output = result.to_yaml(locksmith::FormatOptions::default()).unwrap();
    assert!(output.contains("marker:\n  hello\n"));
    assert!(output.contains("extra: ['name': value]\n"));
    assert!(output.contains("os:\n- linux # supported platform\n- 'win#32'\n- darwin  \n"));
    let parsed = Lockfile::parse(&output).unwrap();
    let project = parsed.project().unwrap();
    assert_eq!(project["marker"], "hello");
    assert_eq!(project["extra"], json!([{"name": "value"}]));
    assert_eq!(project["os"], json!(["linux", "win#32", "darwin"]));
    assert_eq!(project["current"], true);
    assert_eq!(project["importers"]["app"]["publishDirectory"], "dist");
}

#[test]
fn source_rendering_reuses_fallback_entries_and_multiline_flow_values() {
    let common = "lockfileVersion: '9.0'\nextra: [hello\nworld]\nimporters:\n  app: {} # plain\n  'quoted-app': {} # quoted\n  \"escaped\\u002dapp\": {} # escaped\n";
    let base = Lockfile::parse(common).unwrap();
    let current = Lockfile::parse(&format!("{common}  current: {{}} # current\n")).unwrap();
    let donor = Lockfile::parse(&format!("{common}  donor: {{}} # donor\n")).unwrap();
    let result = merge(&base, &current, &donor, None).unwrap();
    let output = result.to_yaml(locksmith::FormatOptions::default()).unwrap();
    for block in [
        "extra: [hello\nworld]",
        "  app: {} # plain",
        "  'quoted-app': {} # quoted",
        "  \"escaped\\u002dapp\": {} # escaped",
        "  current: {} # current",
        "  donor: {} # donor",
    ] {
        assert!(output.contains(block), "missing {block:?} in {output:?}");
    }
    let parsed = Lockfile::parse(&output).unwrap();
    assert_eq!(parsed.project(), result.project());
    let project = parsed.project().unwrap();
    assert_eq!(project["extra"], json!(["hello world"]));
    assert_eq!(
        project["importers"],
        json!({"app": {}, "quoted-app": {}, "escaped-app": {}, "current": {}, "donor": {}})
    );
}

#[test]
fn source_rendering_reuses_an_unindented_multiline_flow_value() {
    let source = "lockfileVersion: '9.0'\nimporters:\n  app: {}\nextra: [hello\nworld]\n";
    let base = Lockfile::parse(source).unwrap();
    let current =
        Lockfile::parse(&source.replace("  app: {}\n", "  app: {}\n  current: {}\n")).unwrap();
    let donor =
        Lockfile::parse(&source.replace("  app: {}\n", "  app: {}\n  donor: {}\n")).unwrap();
    let merged = merge(&base, &current, &donor, None).unwrap();
    let output = merged.to_yaml(locksmith::FormatOptions::default()).unwrap();
    assert!(output.contains("extra: [hello\nworld]"));
    let parsed = Lockfile::parse(&output).unwrap();
    assert_eq!(parsed.project().unwrap()["extra"], json!(["hello world"]));
    assert_eq!(
        parsed.project().unwrap()["importers"],
        json!({"app": {}, "current": {}, "donor": {}})
    );
}

#[test]
fn unchanged_bytes_include_comments_bom_and_crlf() {
    let text = "\u{feff}# generated\r\nlockfileVersion: '9.0'\r\n\r\nimporters:\r\n  .: {}\r\n";
    let parsed = Lockfile::parse(text).unwrap();
    assert_eq!(
        parsed.to_yaml(locksmith::FormatOptions::default()).unwrap(),
        text
    );
    assert_eq!(
        merge(&parsed, &parsed, &parsed, None)
            .unwrap()
            .to_yaml(locksmith::FormatOptions::default())
            .unwrap(),
        text
    );
}

#[test]
fn source_blocks_with_quotes_comments_and_explicit_long_keys_are_preserved() {
    let base = "# baseline\nlockfileVersion: '9.0'\n\nsettings:\n  autoInstallPeers: true # keep\n\nimporters:\n\n  'other': {}\n";
    let key = format!("pkg@1.0.0(peer@{})", "x".repeat(1100));
    let donor = format!(
        "lockfileVersion: '9.0'\nimporters:\n  app:\n    dependencies:\n      pkg:\n        specifier: 1.0.0\n        version: '{}'\npackages:\n  pkg@1.0.0:\n    resolution: {{integrity: sha512-test}}\nsnapshots:\n  ? '{key}'\n  : {{}}\n",
        key.strip_prefix("pkg@").unwrap()
    );
    let result = merge(
        &Lockfile::parse("lockfileVersion: '9.0'\nimporters: {}\n").unwrap(),
        &Lockfile::parse(base).unwrap(),
        &Lockfile::parse(&donor).unwrap(),
        None,
    )
    .unwrap();
    let output = result.to_yaml(locksmith::FormatOptions::default()).unwrap();
    assert!(output.contains("settings:\n  autoInstallPeers: true # keep\n\n"));
    assert!(output.contains("  'other': {}"));
    assert!(output.contains(&format!("  ? '{key}'\n  : {{}}")));
}

#[test]
fn large_lockfiles_are_not_limited_to_a_small_configuration_node_budget() {
    let mut text = String::from("lockfileVersion: '9.0'\nimporters:\n");
    for index in 0..130_000 {
        text.push_str(&format!("  workspace-{index}: {{}}\n"));
    }
    let lockfile = Lockfile::parse(&text).unwrap();
    assert_eq!(
        lockfile.project().unwrap()["importers"]
            .as_object()
            .unwrap()
            .len(),
        130_000
    );
    assert_eq!(
        lockfile
            .to_yaml(locksmith::FormatOptions::default())
            .unwrap(),
        text
    );
}

#[test]
fn depth_limits_are_retained_when_the_input_budget_grows() {
    let text = format!(
        "lockfileVersion: '9.0'\nextra: {}null{}\n",
        "[".repeat(1000),
        "]".repeat(1000)
    );
    assert!(Lockfile::parse(&text).is_err());
}

#[test]
fn rendering_preserves_nested_unknown_values_and_scalar_types() {
    let metadata = json!({"null":null,"bool":false,"integer":-42,"unsigned":u64::MAX,"fraction":1.25,"text":"9.0","nested":[{"键":"line\nbreak"},[],{},true]});
    let mut base = graph(json!({"app":{}}), json!({}));
    base["extension"] = metadata.clone();
    let donor = lock(graph(json!({"app":{"publishDirectory":"dist"}}), json!({})));
    let result = merge(
        &lock(graph(json!({"app":{}}), json!({}))),
        &lock(base),
        &donor,
        None,
    )
    .unwrap();
    let parsed =
        Lockfile::parse(&result.to_yaml(locksmith::FormatOptions::default()).unwrap()).unwrap();
    assert_eq!(parsed.project().unwrap()["extension"], metadata);
    assert_eq!(
        parsed.project().unwrap()["importers"]["app"]["publishDirectory"],
        "dist"
    );
}

#[test]
fn contextual_output_renders_unsorted_importers_and_expanded_resolutions_in_pnpm_format() {
    let yaml = "lockfileVersion: '9.0'\n\nsettings:\n  autoInstallPeers: true\n  excludeLinksFromLockfile: false\n\nimporters:\n\n  .:\n    dependencies:\n      z:\n        specifier: 1.0.0\n        version: 1.0.0\n      a:\n        specifier: 1.0.0\n        version: 1.0.0\n\npackages:\n\n  a@1.0.0:\n    resolution: {integrity: sha512-a}\n\n  z@1.0.0:\n    resolution:\n      integrity: sha512-z\n\nsnapshots:\n\n  a@1.0.0: {}\n\n  z@1.0.0: {}\n";
    let lock = locksmith::Lockfile::parse(yaml).unwrap();
    assert_eq!(
        lock.to_yaml(locksmith::FormatOptions::default()).unwrap(),
        yaml
    );
    let manifests = std::collections::BTreeMap::from([(
        ".".into(),
        serde_json::json!({"dependencies":{"z":"1.0.0","a":"1.0.0"}}),
    )]);
    let cfg = locksmith::WorkspaceConfig::default();
    let out = locksmith::merge(
        &lock,
        &lock,
        &lock,
        Some(&locksmith::MergeContext {
            target: locksmith::MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&cfg; 3],
            configuration: &cfg,
            patches: &std::collections::BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap()
    .to_yaml(locksmith::FormatOptions::default())
    .unwrap();
    assert!(out.contains("    resolution: {integrity: sha512-z}\n"));
    assert!(out.find("      a:\n").unwrap() < out.find("      z:\n").unwrap());
}

#[test]
fn flow_scalars_with_colon_indicators_and_signed_leading_dot_floats_roundtrip() {
    let base = lock(json!({"lockfileVersion":"9.0","importers":{".":{}}}));
    let ours = lock(json!({
        "lockfileVersion": "9.0",
        "importers": {
            ".": {
                "dependencies": {
                    "pkg": {"specifier": "1.0.0", "version": "1.0.0"}
                }
            }
        },
        "packages": {
            "pkg@1.0.0": {
                "resolution": {"integrity": "sha512-pkg"},
                "engines": {"node": "a:,b"},
                "cpu": ["a:[b]", "x:]y", "m:{n}", "p:}q"]
            }
        },
        "snapshots": {"pkg@1.0.0": {}},
        "extra": ["+.5", "-.5", "+.1e2", "-.1e-2"]
    }));
    let merged = merge(&base, &ours, &base, None).unwrap();
    let yaml = merged.to_yaml(locksmith::FormatOptions::default()).unwrap();
    let reparsed = Lockfile::parse(&yaml).unwrap();
    assert_eq!(reparsed.project(), ours.project());
}
