use super::{LOCK, run};
use locksmith::{Lockfile, LockfileError, RepairContext, WorkspaceConfig, repair};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn repairs_directive_documents_in_place_with_block_and_flow_roots() {
    let block = "%YAML 1.2\n---\nlockfileVersion: '9.0'\nimporters: {'.': {}}\nextra: !!str 42 # retained }\n";
    let flow =
        "%YAML 1.2\n--- {lockfileVersion: '9.0', extra: '42', importers: {'.': {}}} # retained }\n";
    let tagged = "%YAML 1.2\n--- {lockfileVersion: '9.0', importers: {'.': {}}, !!str extra: '42', note: ['雪 # }']} # retained }\n";
    let commented = "%YAML 1.2\n--- {lockfileVersion: '9.0', extra: '42', importers: {'.': {} # importer\n  }} # retained }\n";
    let anchored =
        "--- &project {lockfileVersion: '9.0', extra: '42', importers: {'.': {}}} # retained }\n";
    let terminated = "lockfileVersion: '9.0'\nextra: '42'\nimporters: {'.': {}}\n... # keep end\n";
    let multiline =
        "{lockfileVersion: '9.0', extra: '42', importers: {'.': {}}, note: [\n...\u{a0}\n]}\n";
    for original in [
        block, flow, tagged, commented, anchored, terminated, multiline,
    ] {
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
fn changes_one_stale_catalog_pin_and_preserves_all_other_bytes() {
    for eol in ["\r\n", "\r"] {
        let source = LOCK
            .replace("^1.0.0", "1.0.0")
            .replace("stable@2.0.2: {}", "\"stable@2.0.2\": {}  # unrelated")
            .replace('\n', eol);
        let source = source.replace("        version: 1.0.1", "        version: 1.0.1  # pin");
        let expected = source.replace("        version: 1.0.1", "        version: 1.0.0");
        let output = run(&source, "1.0.0", None).unwrap();
        assert_eq!(output, expected);
        assert_eq!(run(&output, "1.0.0", None).unwrap(), output);
    }
}

#[test]
fn inserts_a_member_into_lone_cr_document_without_changing_its_line_endings() {
    let source = "# header\r%YAML 1.1\r---\rlockfileVersion: '9.0'\rextra: on\rimporters:\r  .: {}\r... # keep end\r# trailing\r";
    let manifests = BTreeMap::from([(".".into(), json!({})), ("apps/new".into(), json!({}))]);
    let repaired = repair(
        source,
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
    assert_eq!(
        repaired,
        source.replace("  .: {}\r", "  .: {}\r\r  apps/new: {}\r")
    );
    assert_eq!(
        Lockfile::parse(&repaired).unwrap().project().unwrap()["extra"],
        true
    );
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
