use std::collections::BTreeMap;

use locksmith::{Lockfile, LockfileError, RepairContext, WorkspaceConfig, repair};
use proptest::{
    collection::btree_map, prelude::ProptestConfig, prop_assert, prop_assert_eq, proptest,
    test_runner::FileFailurePersistence,
};
use serde_json::{Value, json};

fn lock(dependencies: &[(u8, u8)]) -> Lockfile {
    let mut importer = serde_json::Map::new();
    let mut packages = serde_json::Map::new();
    let mut snapshots = serde_json::Map::new();
    for &(id, version) in dependencies {
        let name = format!("pkg-{id}");
        let version = format!("{version}.0.0");
        importer.insert(name.clone(), json!({"specifier":version,"version":version}));
        packages.insert(
            format!("{name}@{version}"),
            json!({"resolution":{"integrity":"sha512-test"}}),
        );
        snapshots.insert(format!("{name}@{version}"), json!({}));
    }
    let document = json!({
        "lockfileVersion": "9.0",
        "importers": {".": {"dependencies": importer}},
        "packages": packages,
        "snapshots": snapshots,
    });
    Lockfile::parse(&document.to_string()).unwrap()
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 256,
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("regressions"))),
        ..ProptestConfig::default()
    })]

    #[test]
    fn independent_additions_are_symmetric_and_lossless(
        left in btree_map(0u8..32, 1u8..5, 0..24),
        right in btree_map(32u8..64, 1u8..5, 0..24),
    ) {
        let left: Vec<_> = left.into_iter().collect();
        let right: Vec<_> = right.into_iter().collect();
        let base = lock(&[]);
        let ours = lock(&left);
        let theirs = lock(&right);
        let merged = locksmith::merge(&base, &ours, &theirs, None).unwrap();
        let reversed = locksmith::merge(&base, &theirs, &ours, None).unwrap();
        prop_assert_eq!(merged.project(), reversed.project());
        let expected = lock(&left.into_iter().chain(right).collect::<Vec<_>>());
        prop_assert_eq!(merged.project(), expected.project());
        let parsed = Lockfile::parse(&merged.to_yaml(locksmith::FormatOptions::default()).unwrap()).unwrap();
        prop_assert_eq!(parsed.project(), merged.project());
    }

    #[test]
    fn malformed_input_never_panics(text in ".{0,4096}") {
        if let Ok(lockfile) = Lockfile::parse(&text) {
            let _ = lockfile.validate(locksmith::ValidateOptions::default());
            prop_assert!(lockfile.to_yaml(locksmith::FormatOptions::default()).is_ok());
        }
    }

    #[test]
    fn opaque_metadata_survives_without_interpretation(
        key in "[a-z]{1,20}",
        value in ".{0,128}",
    ) {
        let document = json!({
            "lockfileVersion": "9.0",
            "importers": {".": {}},
            "extension": {key: value},
        });
        let base = Lockfile::parse(&serde_saphyr::to_string(&document).unwrap()).unwrap();
        let donor = Lockfile::parse(
            "lockfileVersion: '9.0'\nimporters: {'.': {publishDirectory: dist}}\n"
        ).unwrap();
        let result = locksmith::merge(&lock(&[]), &base, &donor, None).unwrap();
        let parsed = Lockfile::parse(&result.to_yaml(locksmith::FormatOptions::default()).unwrap()).unwrap();
        prop_assert_eq!(&parsed.project().unwrap()["extension"], &document["extension"]);
    }
}

#[test]
fn adding_a_workspace_member_preserves_the_remaining_yaml() {
    let manifests = BTreeMap::from([(".".into(), json!({})), ("apps/new".into(), json!({}))]);
    let context = RepairContext {
        manifests: &manifests,
        configuration: &WorkspaceConfig::default(),
        patches: &BTreeMap::new(),
        parents: &[],
        registry: None,
        no_orphans: false,
    };
    let repair_and_reparse = |source: &str| -> Result<_, LockfileError> {
        let output = repair(source, &context)?.to_yaml(Default::default())?;
        let lock = Lockfile::parse(&output)?;
        lock.validate(Default::default())?;
        Ok((output, lock))
    };
    let project = json!({
        "lockfileVersion": "9.0", "extra": "keep7", "importers": {".": {}, "apps/new": {}}
    });
    let environment = json!({
        "lockfileVersion": "9.0", "importers": {".": {"configDependencies": {}}}
    });
    let environment_yaml =
        "---\nlockfileVersion: '9.0'\nimporters: {'.': {configDependencies: {}}}\n...\n";

    for (preamble, expected_env) in [("", None), (environment_yaml, Some(&environment))] {
        for start in ["---", "--- &project"] {
            for comment in ["", " # keep: 雪 }"] {
                let block = format!(
                    "{preamble}{start}\nlockfileVersion: '9.0'\nextra: 'keep7'{comment}\nimporters: "
                );
                let flow = format!(
                    "{preamble}{start} {{lockfileVersion: '9.0', extra: 'keep7', importers: "
                );
                for (prefix, suffix) in [(block, "\n".to_owned()), (flow, format!("}}{comment}\n"))]
                {
                    let source = format!("{prefix}{{'.': {{}}}}{suffix}");
                    let (output, reparsed) =
                        repair_and_reparse(&source).unwrap_or_else(|e| panic!("{source:?}: {e}"));
                    assert_eq!(reparsed.project(), Some(&project), "{source:?}");
                    assert_eq!(reparsed.environment(), expected_env, "{source:?}");
                    assert!(
                        output.starts_with(&prefix) && output.ends_with(&suffix),
                        "surrounding YAML changed when repairing {source:?}: {output:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn exhaustive_single_dependency_three_way_contract() {
    // Domain states are absent, or a concrete major version. Enumerate every
    // add/delete/update combination rather than sampling implementation branches.
    for base in 0..4 {
        for ours in 0..4 {
            for theirs in 0..4 {
                let input = |state| lock(&if state == 0 { vec![] } else { vec![(1, state)] });
                let result = locksmith::merge(&input(base), &input(ours), &input(theirs), None);
                let expected = if ours == theirs {
                    Some(ours)
                } else if ours == base {
                    Some(theirs)
                } else if theirs == base {
                    Some(ours)
                } else {
                    None
                };
                match expected {
                    Some(expected) => {
                        let expected_lock = input(expected);
                        let mut expected_doc = expected_lock.project().unwrap().clone();
                        // An existing last pin deleted by both/either branch
                        // leaves an omitted group; unchanged empty groups retain
                        // their source shape.
                        if base != 0 && expected == 0 {
                            expected_doc["importers"]["."] = json!({});
                        }
                        assert_eq!(result.unwrap().project(), Some(&expected_doc));
                    }
                    None => assert!(
                        matches!(result, Err(LockfileError::Conflicts(_))),
                        "base={base} ours={ours} theirs={theirs}"
                    ),
                }
            }
        }
    }
}

#[test]
fn malformed_catalog_aliases_do_not_panic() {
    for alias in ["", "😀", "@", "@scope/包"] {
        let mut value: Value = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"pkg":{"specifier":"catalog:","version":"1.0.0"}}}},"packages":{},"snapshots":{}});
        value["catalogs"] =
            json!({"default":{"pkg":{"specifier":format!("npm:{alias}"),"version":"1.0.0"}}});
        let _ = Lockfile::parse(&value.to_string())
            .unwrap()
            .validate(locksmith::ValidateOptions::default());
    }
}
