//! Fixtures were produced by pnpm 9.15.9, 10.34.9, 11.28.12, and 12.21.0.
//! Base depends on is-number@7.0.0 and is-odd@3.0.1. Ours adds is-even@1.0.0;
//! theirs adds is-buffer@2.0.5. The assertions follow these manifest changes.
use locksmith::{Lockfile, merge};

#[test]
fn concurrent_additions_retain_both_manifest_changes() {
    let base_text = include_str!("fixtures/concurrent-additions/base.yaml");
    let base = Lockfile::parse(base_text).unwrap();
    let ours = Lockfile::parse(include_str!("fixtures/concurrent-additions/ours.yaml")).unwrap();
    let theirs =
        Lockfile::parse(include_str!("fixtures/concurrent-additions/theirs.yaml")).unwrap();
    for lockfile in [&base, &ours, &theirs] {
        lockfile
            .validate(locksmith::ValidateOptions::default())
            .unwrap();
    }
    assert_eq!(
        base.to_yaml(locksmith::FormatOptions::default()).unwrap(),
        base_text
    );
    let merged = merge(&base, &ours, &theirs, None).unwrap();
    let project = merged.project().unwrap();
    let deps = project["importers"]["."]["dependencies"]
        .as_object()
        .unwrap();
    assert_eq!(deps.len(), 4);
    for (name, version) in [
        ("is-number", "7.0.0"),
        ("is-odd", "3.0.1"),
        ("is-even", "1.0.0"),
        ("is-buffer", "2.0.5"),
    ] {
        assert_eq!(deps[name]["version"], version);
        assert!(
            project["snapshots"]
                .get(format!("{name}@{version}"))
                .is_some()
        );
    }
    let rendered = merged.to_yaml(locksmith::FormatOptions::default()).unwrap();
    let roundtrip = Lockfile::parse(&rendered).unwrap();
    roundtrip
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    assert_eq!(roundtrip.project(), merged.project());
}

#[test]
fn parses_and_retains_comments_on_yaml_document_markers() {
    for space in ["  ", "\t"] {
        let text = format!(
            "---{space}# bootstrap\nlockfileVersion: '9.0'\nimporters: {{'.': {{packageManagerDependencies: {{}}}}}}\n\
             ---{space}# project\nlockfileVersion: '9.0'\nimporters: {{app: {{}}}}\n"
        );
        let lockfile = Lockfile::parse(&text).unwrap();
        lockfile
            .validate(locksmith::ValidateOptions::default())
            .unwrap();
        assert!(lockfile.environment().is_some());
        assert!(
            lockfile.project().unwrap()["importers"]
                .get("app")
                .is_some()
        );
        assert_eq!(
            lockfile
                .to_yaml(locksmith::FormatOptions::default())
                .unwrap(),
            text
        );
    }
}

#[test]
fn reads_both_lockfile_documents_with_inline_flow_mappings() {
    let text = "--- {lockfileVersion: '9.0', importers: {'.': {packageManagerDependencies: {}}}}\n--- {lockfileVersion: '9.0', importers: {app: {}}}\n";
    let lock = Lockfile::parse(text).unwrap();
    assert!(lock.environment().is_some());
    assert!(lock.project().unwrap()["importers"]["app"].is_object());
    assert_eq!(lock.to_yaml(Default::default()).unwrap(), text);
}

#[test]
fn reads_a_root_anchor_or_byte_order_mark_on_the_second_document() {
    let environment =
        "lockfileVersion: '9.0'\nimporters: {'.': {packageManagerDependencies: {}}}\n...\n";
    let project = "lockfileVersion: '9.0'\nimporters: {app: {}}\n";
    for marker in [
        "--- &project\n",
        "\u{feff}%YAML 1.2\n---\n",
        "\u{feff}# project\n%YAML 1.2\n---\n",
        "\u{feff}# project\r\n%YAML 1.2\r\n---\r\n",
    ] {
        let text = format!("{environment}{marker}{project}");
        let lock = Lockfile::parse(&text).unwrap();
        assert!(lock.environment().is_some());
        assert!(lock.project().unwrap()["importers"]["app"].is_object());
        assert_eq!(lock.to_yaml(Default::default()).unwrap(), text);
        let changed = format!("{text}extra: true\n");
        let changed = Lockfile::parse(&changed).unwrap();
        let merged = merge(&lock, &changed, &lock, None).unwrap();
        let output = merged.to_yaml(Default::default()).unwrap();
        assert_eq!(
            Lockfile::parse(&output).unwrap().project(),
            changed.project()
        );
    }
}

#[test]
fn rejects_a_block_mapping_on_the_document_marker_line() {
    assert!(Lockfile::parse("--- lockfileVersion: '9.0'\nimporters: {}\n").is_err());
}

#[test]
fn preserves_version_directives_and_rejects_unsupported_tag_scopes() {
    let environment =
        "lockfileVersion: '9.0'\nimporters: {'.': {packageManagerDependencies: {}}}\n";
    let project = "lockfileVersion: '9.0'\nimporters: {app: {}}\n";
    for env_directives in ["", "%YAML 1.2\n"] {
        for project_directives in ["", "%YAML 1.2\n"] {
            let text = format!(
                "{env_directives}---\n{environment}...\n{project_directives}---\n{project}"
            );
            let lock = Lockfile::parse(&text).unwrap();
            assert!(lock.environment().is_some());
            assert!(lock.project().unwrap()["importers"]["app"].is_object());
            assert_eq!(lock.to_yaml(Default::default()).unwrap(), text);
        }
    }
    let tagged = format!("%YAML 1.2\n---\n{project}extra: !!str 42\n");
    let base = Lockfile::parse(&tagged).unwrap();
    assert_eq!(base.project().unwrap()["extra"], "42");
    let ours = Lockfile::parse(&format!("{tagged}left: true\n")).unwrap();
    let theirs = Lockfile::parse(&format!("{tagged}right: true\n")).unwrap();
    let merged = merge(&base, &ours, &theirs, None).unwrap();
    let rendered = merged.to_yaml(Default::default()).unwrap();
    let reparsed = Lockfile::parse(&rendered).unwrap();
    assert_eq!(reparsed.project(), merged.project());
    assert_eq!(reparsed.project().unwrap()["extra"], "42");
    let commented_tag = format!(
        "# directive preamble\n%TAG !typed! tag:yaml.org,2002:\n---\n{project}extra: !typed!str 42\n"
    );
    assert!(Lockfile::parse(&commented_tag).is_err());
    let tag = "%TAG !typed! tag:yaml.org,2002:\n---\n";
    assert!(Lockfile::parse(&format!("{tag}{project}extra: !typed!str 42\n")).is_err());
    let leaked = format!("{tag}{environment}...\n---\n{project}extra: !typed!str 42\n");
    assert!(Lockfile::parse(&leaked).is_err());
    assert!(Lockfile::parse(&format!("%YAML invalid\n---\n{project}")).is_err());
    let unknown = format!("%YAML 1.2\n---\n{project}extra: !<tag:example.org,2026:rate> 42\n");
    assert!(Lockfile::parse(&unknown).is_err());
}

#[test]
fn explicit_yaml_11_uses_legacy_booleans_without_changing_other_documents() {
    let body = "lockfileVersion: '9.0'\nsettings: {autoInstallPeers: on}\nimporters: {'.': {}}\nextra: on\nquoted: 'on'\n";
    for prefix in [
        "%YAML 1.1\n---\n",
        "%YAML 01.01\n---\n",
        "\u{feff}# preamble\n%YAML 1.1 # explicit version\n---\n",
        "# header\r%YAML 1.1\n---\n",
    ] {
        let text = format!("{prefix}{body}");
        let lock = Lockfile::parse(&text).unwrap();
        let project = lock.project().unwrap();
        assert_eq!(project["settings"]["autoInstallPeers"], true);
        assert_eq!(project["extra"], true);
        assert_eq!(project["quoted"], "on");
        lock.validate(Default::default()).unwrap();
        assert_eq!(lock.to_yaml(Default::default()).unwrap(), text);
        let canonical = lock
            .to_yaml(locksmith::FormatOptions {
                canonical: true,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(
            Lockfile::parse(&canonical).unwrap().project(),
            Some(project)
        );
    }
    for prefix in ["", "%YAML 1.2\n---\n", "%YAML 01.02\n---\n"] {
        let lock = Lockfile::parse(&format!("{prefix}{body}")).unwrap();
        assert_eq!(lock.project().unwrap()["extra"], "on");
        assert_eq!(
            lock.project().unwrap()["settings"]["autoInstallPeers"],
            "on"
        );
    }

    // A composed output retains the original directive for the unchanged
    // environment document, while the following project uses pnpm's 1.2 schema.
    let environment = "%YAML 1.1\n---\nlockfileVersion: '9.0'\nimporters: {'.': {configDependencies: {}}}\nextra: on\n...\n";
    let source = |members: &str| {
        format!(
            "{environment}---\nlockfileVersion: '9.0'\nextra: on\nimporters:\n  .: {{}}\n{members}"
        )
    };
    let [base, ours, theirs] = ["", "  apps/a: {}\n", "  apps/b: {}\n"].map(source);
    let merged = merge(base.as_str(), ours.as_str(), theirs.as_str(), None).unwrap();
    let output = merged.to_yaml(Default::default()).unwrap();
    assert!(output.starts_with(environment), "{output}");
    let reparsed = Lockfile::parse(&output).unwrap();
    assert_eq!(reparsed.environment().unwrap()["extra"], true);
    assert_eq!(reparsed.project().unwrap()["extra"], "on");
    assert_eq!(reparsed.project(), merged.project());
    assert_eq!(reparsed.environment(), merged.environment());
}

#[test]
fn lone_cr_document_boundaries_keep_per_document_schema_and_original_bytes() {
    let environment = "# header\r%YAML 1.1\r---\rlockfileVersion: '9.0'\rimporters: {'.': {packageManagerDependencies: {pnpm: {specifier: 12.21.0, version: 12.21.0}}}}\rextra: on\r...\r";
    let project = "---\r\nlockfileVersion: '9.0'\rimporters: {'.': {}}\rextra: on\r";
    let original = format!("{environment}{project}");
    let lock = Lockfile::parse(&original).unwrap();
    assert_eq!(lock.environment().unwrap()["extra"], true);
    assert_eq!(lock.project().unwrap()["extra"], "on");
    assert_eq!(
        locksmith::RepairInput::recorded_pnpm_version(&original)
            .unwrap()
            .to_string(),
        "12.21.0"
    );
    assert_eq!(lock.to_yaml(Default::default()).unwrap(), original);
}

#[test]
fn invalid_plain_indicators_and_interior_bom_are_not_lockfile_fields() {
    for body in [
        "extra: value:\n",
        "\u{feff}extra: value\n",
        "extra: { - foo: bar }\n",
    ] {
        assert!(Lockfile::parse(&format!("lockfileVersion: '9.0'\n{body}")).is_err());
    }
    let parsed =
        Lockfile::parse("\u{feff}lockfileVersion: '9.0'\nextra: 'value:'\nother: value:part\n")
            .unwrap();
    assert_eq!(parsed.project().unwrap()["extra"], "value:");
    assert_eq!(parsed.project().unwrap()["other"], "value:part");
}

#[test]
fn composing_environment_fields_keeps_the_document_end_outside_reused_blocks() {
    let source = |members: &str| {
        format!(
            "lockfileVersion: '9.0'\nimporters:\n  .: {{configDependencies: {{}}}}\n{members}settings:\n  autoInstallPeers: true\n... # end of environment\n--- &project # keep\nlockfileVersion: '9.0'\nimporters: {{}}\n"
        )
    };
    let [base, ours, theirs] = ["", "  apps/a: {}\n", "  apps/b: {}\n"].map(source);
    let merged = merge(base.as_str(), ours.as_str(), theirs.as_str(), None).unwrap();
    let text = merged.to_yaml(Default::default()).unwrap();
    let lock = Lockfile::parse(&text).unwrap();
    assert_eq!(lock.environment(), merged.environment());
    assert_eq!(lock.project(), merged.project());
    assert!(text.contains("... # end of environment\n--- &project # keep\n"));
    for member in ["apps/a", "apps/b"] {
        assert!(lock.environment().unwrap()["importers"][member].is_object());
    }
}

#[test]
fn composing_project_changes_retains_an_unchanged_anchored_environment() {
    let environment = "--- &bootstrap # keep this comment\nlockfileVersion: '9.0'\nimporters: {'.': {configDependencies: {}}}\n";
    let source = |members: &str| {
        format!("{environment}---\nlockfileVersion: '9.0'\nimporters:\n  .: {{}}\n{members}")
    };
    let [base, ours, theirs] = ["", "  apps/a: {}\n", "  apps/b: {}\n"].map(source);
    let merged = merge(base.as_str(), ours.as_str(), theirs.as_str(), None).unwrap();
    let text = merged.to_yaml(Default::default()).unwrap();
    assert!(text.starts_with(environment), "{text}");
    let lock = Lockfile::parse(&text).unwrap();
    assert_eq!(lock.environment(), merged.environment());
    assert_eq!(lock.project(), merged.project());
    let canonical = merged
        .to_yaml(locksmith::FormatOptions {
            canonical: true,
            ..Default::default()
        })
        .unwrap();
    assert!(!canonical.contains("&bootstrap"));
    let normalized = Lockfile::parse(&canonical).unwrap();
    assert_eq!(normalized.environment(), lock.environment());
    assert_eq!(normalized.project(), lock.project());
}

#[test]
fn a_bom_separates_environment_comments_from_project_directives() {
    let env = "lockfileVersion: '9.0'\nimporters: {'.': {configDependencies: {}}}\n...\n# environment tail\n";
    for preamble in ["%YAML 1.2\n", "# project comment\n%YAML 1.2\n"] {
        let source = |members: &str| {
            format!(
                "{env}\u{feff}{preamble}---\nlockfileVersion: '9.0'\nimporters:\n  .: {{}}\n{members}"
            )
        };
        let [base, ours, theirs] = ["", "  apps/a: {}\n", "  apps/b: {}\n"].map(source);
        let merged = merge(base.as_str(), ours.as_str(), theirs.as_str(), None).unwrap();
        let output = merged.to_yaml(Default::default()).unwrap();
        assert!(output.contains("...\n# environment tail\n---\n"));
        let lock = Lockfile::parse(&output).unwrap();
        for member in ["apps/a", "apps/b"] {
            assert!(lock.project().unwrap()["importers"][member].is_object());
        }
        assert_eq!(lock.environment(), merged.environment());
        assert_eq!(lock.project(), merged.project());
        assert!(Lockfile::parse(&base.replace("...\n", "")).is_err());
    }
}
