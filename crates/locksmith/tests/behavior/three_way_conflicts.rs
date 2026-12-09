use super::{conflicts, dep, graph, lock};
use locksmith::{ConflictKind, DocumentKind, Lockfile, LockfileError, merge};
use serde_json::json;

#[test]
fn plain_merge_preserves_a_one_sided_change_in_override_precedence() {
    let rules = ["  'lib@^7': 5.0.0\n", "  'lib@7': 6.0.0\n"];
    // An unused override still applies to the next install. Reordering it is a
    // change even when no importer or snapshot changed on either branch.
    let make = |order: [usize; 2]| {
        Lockfile::parse(&format!(
            "lockfileVersion: '9.0'\noverrides:\n{}{}importers: {{.: {{}}}}\n",
            rules[order[0]], rules[order[1]]
        ))
        .unwrap()
    };
    let base = make([0, 1]);
    let edited = make([1, 0]);
    for (ours, theirs) in [(&base, &edited), (&edited, &base)] {
        let merged = merge(&base, ours, theirs, None).unwrap();
        let output =
            Lockfile::parse(&merged.to_yaml(locksmith::FormatOptions::default()).unwrap()).unwrap();
        let keys: Vec<_> = output.project().unwrap()["overrides"]
            .as_object()
            .unwrap()
            .keys()
            .collect();
        assert_eq!(keys, ["lib@7", "lib@^7"]);
    }
}

#[test]
fn both_merge_modes_make_shared_snapshots_required_along_a_new_required_path() {
    let make = |optional: bool, other: bool| {
        let mut importers = json!({".":{},"a":{},"b":{}});
        let group = if optional {
            "optionalDependencies"
        } else {
            "dependencies"
        };
        importers["a"][group]["lib"] = dep("1.0.0");
        if other {
            importers["b"]["dependencies"]["lib"] = dep("1.0.0");
        }
        let mut snapshots =
            json!({"lib@1.0.0":{"dependencies":{"child":"1.0.0"}}, "child@1.0.0":{}});
        if optional && !other {
            for record in snapshots.as_object_mut().unwrap().values_mut() {
                record["optional"] = json!(true);
            }
        }
        lock(graph(importers, snapshots))
    };
    let (base, optional, required) = (make(false, false), make(true, false), make(false, true));
    let config = locksmith::WorkspaceConfig::default();
    let manifests = std::collections::BTreeMap::from([
        (".".into(), json!({})),
        ("a".into(), json!({"optionalDependencies":{"lib":"1.0.0"}})),
        ("b".into(), json!({"dependencies":{"lib":"1.0.0"}})),
    ]);
    let context = locksmith::MergeContext {
        target: locksmith::MergeTarget::Ours,
        manifests: &manifests,
        configurations: [&config; 3],
        configuration: &config,
        patches: &Default::default(),
        registry: None,
    };
    let expected = make(true, true);
    for (ours, theirs) in [(&optional, &required), (&required, &optional)] {
        for ctx in [None, Some(&context)] {
            let merged = merge(&base, ours, theirs, ctx).unwrap();
            for section in ["importers", "snapshots"] {
                assert_eq!(
                    merged.project().unwrap()[section],
                    expected.project().unwrap()[section]
                );
            }
        }
    }
}

#[test]
fn plain_merge_combines_ordered_rule_insertions_and_reports_incompatible_reorders() {
    let rules = |keys: &[&str]| {
        let mut doc = json!({"lockfileVersion":"9.0","importers":{".":{}}});
        for key in keys {
            doc["overrides"][*key] = json!("1.0.0");
        }
        lock(doc)
    };
    let base = rules(&["lib@1", "lib@2", "lib@3"]);
    let ours = rules(&["lib@1", "first", "lib@2", "lib@3"]);
    let theirs = rules(&["lib@1", "lib@2", "second", "lib@3"]);
    let merged = merge(&base, &ours, &theirs, None).unwrap();
    let output =
        Lockfile::parse(&merged.to_yaml(locksmith::FormatOptions::default()).unwrap()).unwrap();
    let keys: Vec<_> = output.project().unwrap()["overrides"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys, ["lib@1", "first", "lib@2", "second", "lib@3"]);

    let reordered = rules(&["lib@2", "lib@1", "lib@3"]);
    let inserted = rules(&["prefix", "lib@1", "lib@2", "lib@3", "suffix"]);
    for (left, right) in [(&reordered, &inserted), (&inserted, &reordered)] {
        let merged = merge(&base, left, right, None).unwrap();
        let output =
            Lockfile::parse(&merged.to_yaml(locksmith::FormatOptions::default()).unwrap()).unwrap();
        let keys: Vec<_> = output.project().unwrap()["overrides"]
            .as_object()
            .unwrap()
            .keys()
            .collect();
        assert_eq!(keys, ["prefix", "lib@2", "lib@1", "lib@3", "suffix"]);
    }

    // This insertion needs lib@1 before lib@2. The reorder reverses its anchors.
    let between = rules(&["lib@1", "between", "lib@2", "lib@3"]);
    let issues = conflicts(merge(&base, &reordered, &between, None).unwrap_err());
    assert_eq!(issues[0].path, ["overrides"]);

    let ours = rules(&["lib@2", "lib@1", "lib@3"]);
    let theirs = rules(&["lib@1", "lib@3", "lib@2"]);
    let issues = conflicts(merge(&base, &ours, &theirs, None).unwrap_err());
    assert_eq!(issues[0].path, ["overrides"]);
}

#[test]
fn merging_a_catalog_upgrade_with_a_new_consumer_rejects_the_stale_pin() {
    // Each branch is valid on its own. A new consumer from the other branch
    // must not retain the old pin after the workspace catalog is upgraded.
    let make = |version: &str, include_new_consumer: bool| {
        let dependency = json!({"specifier":"catalog:","version":version});
        let mut importers = json!({"app":{"dependencies":{"runtime":dependency}}});
        if include_new_consumer {
            importers["new-app"] = json!({"dependencies":{"runtime":dependency}});
        }
        let mut value = graph(importers, json!({format!("runtime@{version}"): {}}));
        value["catalogs"] = json!({"default":{"runtime":{"specifier":version,"version":version}}});
        let result = lock(value);
        result
            .validate(locksmith::ValidateOptions::default())
            .unwrap();
        result
    };
    let base = make("1.0.0", false);
    let upgraded = make("2.0.0", false);
    let added_consumer = make("1.0.0", true);
    for (ours, theirs) in [(&upgraded, &added_consumer), (&added_consumer, &upgraded)] {
        let Err(LockfileError::InvalidGraph(issues)) = merge(&base, ours, theirs, None) else {
            panic!("a stale catalog pin must prevent a successful merge");
        };
        assert!(
            issues
                .iter()
                .any(|issue| { issue.path == ["importers", "new-app", "dependencies", "runtime"] })
        );
    }
}

#[test]
fn merging_an_override_upgrade_with_a_new_consumer_rejects_the_stale_specifier() {
    let make = |version: &str, include_new_consumer: bool| {
        let dependency = dep(version);
        let mut importers = json!({"app":{"dependencies":{"runtime":dependency}}});
        if include_new_consumer {
            importers["new-app"] = json!({"dependencies":{"runtime":dependency}});
        }
        let mut value = graph(importers, json!({format!("runtime@{version}"): {}}));
        value["overrides"] = json!({"runtime":version});
        let result = lock(value);
        result
            .validate(locksmith::ValidateOptions::default())
            .unwrap();
        result
    };
    let base = make("1.0.0", false);
    let upgraded = make("2.0.0", false);
    let added_consumer = make("1.0.0", true);
    for (ours, theirs) in [(&upgraded, &added_consumer), (&added_consumer, &upgraded)] {
        let Err(LockfileError::InvalidGraph(issues)) = merge(&base, ours, theirs, None) else {
            panic!("a stale override specifier must prevent a successful merge");
        };
        assert!(
            issues
                .iter()
                .any(|issue| { issue.path == ["importers", "new-app", "dependencies", "runtime"] })
        );
    }
}

#[test]
fn merge_combines_independent_dependencies_and_prunes_both_sides_orphans() {
    let base = lock(graph(json!({"app":{}}), json!({"unused@1.0.0":{}})));
    let ours = lock(graph(
        json!({"app":{"dependencies":{"a":dep("1.0.0")}}}),
        json!({"a@1.0.0":{}}),
    ));
    let theirs = lock(graph(
        json!({"app":{"dependencies":{"b":dep("2.0.0")}}}),
        json!({"b@2.0.0":{}}),
    ));
    let result = merge(&base, &ours, &theirs, None).unwrap();
    assert_eq!(
        result.project().unwrap()["importers"]["app"]["dependencies"],
        json!({"a":dep("1.0.0"),"b":dep("2.0.0")})
    );
    assert_eq!(
        result.project().unwrap()["snapshots"]
            .as_object()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        Lockfile::parse(&result.to_yaml(locksmith::FormatOptions::default()).unwrap())
            .unwrap()
            .project(),
        result.project()
    );
    assert_eq!(
        merge(&base, &theirs, &ours, None).unwrap().project(),
        result.project()
    );
}

#[test]
fn specifier_and_resolution_are_atomic_even_when_fields_change_independently() {
    let original = graph(
        json!({"app":{"dependencies":{"pkg":{"specifier":"^1.0.0","version":"1.0.0"}}}}),
        json!({"pkg@1.0.0":{},"pkg@1.1.0":{}}),
    );
    let mut ours = original.clone();
    ours["importers"]["app"]["dependencies"]["pkg"]["specifier"] = json!("~1.0.0");
    let mut theirs = original.clone();
    theirs["importers"]["app"]["dependencies"]["pkg"]["version"] = json!("1.1.0");
    let found = conflicts(merge(&lock(original), &lock(ours), &lock(theirs), None).unwrap_err());
    assert_eq!(found[0].path, ["importers", "app", "dependencies", "pkg"]);
}

#[test]
fn merging_deletions_omits_the_empty_importer_dependency_group() {
    for group in ["dependencies", "devDependencies", "optionalDependencies"] {
        let pins = |names: &[&str]| {
            let mut importer = json!({});
            for name in names {
                importer[group][*name] = dep("1.0.0");
            }
            lock(graph(
                json!({"app":importer}),
                json!({"a@1.0.0":{}, "b@1.0.0":{}}),
            ))
        };
        let base = pins(&["a", "b"]);
        for left in [pins(&[]), pins(&["b"])] {
            let right = pins(&["a"]);
            for (ours, theirs) in [(&left, &right), (&right, &left)] {
                let out = merge(&base, ours, theirs, None).unwrap();
                assert!(
                    out.project().unwrap()["importers"]["app"]
                        .get(group)
                        .is_none()
                );
            }
        }
    }
}

#[test]
fn explicit_empty_importer_groups_are_omitted_after_whole_record_shortcuts() {
    for group in ["dependencies", "devDependencies", "optionalDependencies"] {
        let doc = |importer| {
            lock(graph(
                json!({"app":importer,"other":{"dependencies":{"b":dep("1.0.0")}}}),
                json!({"a@1.0.0":{},"b@1.0.0":{}}),
            ))
        };
        let base = doc(json!({group:{"a":dep("1.0.0")}}));
        let empty = doc(json!({group:{}}));
        for (ours, theirs) in [(&empty, &empty), (&empty, &base), (&base, &empty)] {
            let merged = merge(&base, ours, theirs, None).unwrap();
            let result = merged.project().unwrap();
            assert_eq!(result["importers"]["app"], json!({}));
            assert_eq!(
                result["importers"]["other"]["dependencies"],
                json!({"b":dep("1.0.0")})
            );
            assert!(result["snapshots"].get("a@1.0.0").is_none());
            assert!(result["packages"].get("a@1.0.0").is_none());
        }
    }
}

#[test]
fn removing_the_last_pin_merges_with_a_sibling_edit_and_conflicts_with_an_edit_to_that_pin() {
    let doc = |importer| {
        lock(graph(
            json!({"app":importer}),
            json!({"a@1.0.0":{}, "a@2.0.0":{}, "b@1.0.0":{}}),
        ))
    };
    for group in ["dependencies", "devDependencies", "optionalDependencies"] {
        let base = doc(json!({group:{"a":dep("1.0.0")}}));
        let deleted = doc(json!({}));
        let added = doc(json!({group:{"a":dep("1.0.0"),"b":dep("1.0.0")}}));
        let changed = doc(json!({group:{"a":dep("2.0.0")}}));
        for (ours, theirs) in [(&deleted, &added), (&added, &deleted)] {
            let result = merge(&base, ours, theirs, None).unwrap();
            assert_eq!(
                result.project().unwrap()["importers"]["app"][group],
                json!({"b":dep("1.0.0")})
            );
        }
        for (ours, theirs) in [(&deleted, &changed), (&changed, &deleted)] {
            let found = conflicts(merge(&base, ours, theirs, None).unwrap_err());
            assert_eq!(found[0].path, ["importers", "app", group, "a"]);
            assert_eq!(found[0].kind, ConflictKind::DeleteModify);
        }
    }
}

#[test]
fn delete_modify_conflicts_and_identical_deletions_are_distinguished() {
    let value = graph(
        json!({"app":{"dependencies":{"pkg":dep("1.0.0")}}}),
        json!({"pkg@1.0.0":{},"pkg@2.0.0":{}}),
    );
    let base = lock(value.clone());
    let mut deleted = value.clone();
    deleted["importers"]["app"]["dependencies"]
        .as_object_mut()
        .unwrap()
        .remove("pkg");
    let mut changed = value;
    changed["importers"]["app"]["dependencies"]["pkg"] = dep("2.0.0");
    let deleted = lock(deleted);
    let found = conflicts(merge(&base, &deleted, &lock(changed), None).unwrap_err());
    assert_eq!(found[0].kind, ConflictKind::DeleteModify);
    let result = merge(&base, &deleted, &deleted, None).unwrap();
    assert!(
        result.project().unwrap()["snapshots"]
            .as_object()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn deleting_a_graph_record_does_not_break_a_new_reference_on_the_other_side() {
    let base = lock(graph(
        json!({"old":{"dependencies":{"pkg":dep("1.0.0")}}}),
        json!({"pkg@1.0.0":{}}),
    ));
    let ours = lock(graph(json!({"old":{}}), json!({})));
    let theirs = lock(graph(
        json!({"old":{"dependencies":{"pkg":dep("1.0.0")}},"new":{"dependencies":{"pkg":dep("1.0.0")}}}),
        json!({"pkg@1.0.0":{}}),
    ));
    let result = merge(&base, &ours, &theirs, None).unwrap();
    assert_eq!(result.project().unwrap()["importers"]["old"], json!({}));
    assert!(
        result.project().unwrap()["snapshots"]
            .get("pkg@1.0.0")
            .is_some()
    );
}

#[test]
fn unreachable_graph_conflicts_are_pruned_but_reachable_ones_are_reported() {
    let base_value = graph(json!({"app":{}}), json!({"pkg@1.0.0":{}}));
    let mut ours = base_value.clone();
    ours["snapshots"]["pkg@1.0.0"]["optional"] = json!(true);
    let mut theirs = base_value.clone();
    theirs["snapshots"]["pkg@1.0.0"]["optional"] = json!(false);
    let merged = merge(
        &lock(base_value.clone()),
        &lock(ours.clone()),
        &lock(theirs.clone()),
        None,
    )
    .unwrap();
    assert!(
        merged.project().unwrap()["snapshots"]
            .get("pkg@1.0.0")
            .is_none()
    );
    for value in [&mut ours, &mut theirs] {
        value["importers"]["app"] = json!({"dependencies":{"pkg":dep("1.0.0")}});
    }
    let found = conflicts(merge(&lock(base_value), &lock(ours), &lock(theirs), None).unwrap_err());
    assert_eq!(found[0].path, ["snapshots", "pkg@1.0.0"]);
}

#[test]
fn merge_handles_both_documents() {
    let env = "---\nlockfileVersion: '9.0'\nimporters:\n  .:\n    configDependencies: {}\n";
    let base = Lockfile::parse(&format!(
        "{env}---\nlockfileVersion: '9.0'\nimporters: {{app: {{}}}}\n"
    ))
    .unwrap();
    let ours = Lockfile::parse(&format!(
        "{env}---\nlockfileVersion: '9.0'\nimporters: {{app: {{publishDirectory: dist}}}}\n"
    ))
    .unwrap();
    let theirs = Lockfile::parse(&format!(
        "{}---\nlockfileVersion: '9.0'\nimporters: {{app: {{}}}}\n",
        env.replace(
            "configDependencies: {}",
            "configDependencies: {}\n    custom: yes"
        )
    ))
    .unwrap();
    let result = merge(&base, &ours, &theirs, None).unwrap();
    assert_eq!(result.environment(), theirs.environment());
    assert_eq!(
        result.project().unwrap()["importers"]["app"]["publishDirectory"],
        "dist"
    );
    assert_eq!(
        Lockfile::parse(&result.to_yaml(locksmith::FormatOptions::default()).unwrap())
            .unwrap()
            .document(DocumentKind::Environment),
        theirs.environment()
    );
}

#[test]
fn schema_version_spelling_does_not_create_a_conflict() {
    let base = Lockfile::parse("lockfileVersion: '9.0'\nimporters: {'.': {}}\n").unwrap();
    let ours = Lockfile::parse("lockfileVersion: 9.0\nimporters: {'.': {}}\n").unwrap();
    let theirs = Lockfile::parse("lockfileVersion: 9\nimporters: {'.': {}}\n").unwrap();
    assert_eq!(
        merge(&base, &ours, &theirs, None).unwrap().project(),
        base.project()
    );
}

#[test]
fn metadata_lists_are_atomic_and_null_is_distinct_from_deletion() {
    let base = lock(
        json!({"lockfileVersion":"9.0","importers":{},"extra":null,"ignoredOptionalDependencies":["a"]}),
    );
    let ours = lock(
        json!({"lockfileVersion":"9.0","importers":{},"ignoredOptionalDependencies":["a","b"]}),
    );
    let theirs = lock(
        json!({"lockfileVersion":"9.0","importers":{},"extra":true,"ignoredOptionalDependencies":["a","c"]}),
    );
    let found = conflicts(merge(&base, &ours, &theirs, None).unwrap_err());
    assert!(
        found
            .iter()
            .any(|c| c.path == ["extra"] && c.kind == ConflictKind::DeleteModify)
    );
    assert!(
        found
            .iter()
            .any(|c| c.path == ["ignoredOptionalDependencies"])
    );
}
