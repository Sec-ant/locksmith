use super::*;
use serde_json::json;

#[test]
fn installed_scope_keeps_existing_reference_identity_when_restoring_other_orphans() {
    use std::borrow::Cow;
    let original = json!({"lockfileVersion":"9.0","importers":{".":{}},"packages":{
        "alias@child@1.0.0":{"resolution":{"integrity":"alias"}},
        "other@1.0.0":{"resolution":{"integrity":"other"}},
        "parent@1.0.0":{"resolution":{"integrity":"parent"}}},
        "snapshots":{"alias@child@1.0.0":{"dependencies":{"parent":"1.0.0"}},"other@1.0.0":{},
            "parent@1.0.0":{"dependencies":{"alias":"child@1.0.0"}}}});
    let candidate = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"alias":{"specifier":"npm:child@1.0.0","version":"child@1.0.0"},"local":{"specifier":"workspace:*","version":"link:local"}}},"local":{}},
        "packages":{"child@1.0.0":{"resolution":{"integrity":"child"}}},"snapshots":{"child@1.0.0":{}}});
    let checked = super::super::RawGraph::new(&original, DocumentKind::Project)
        .check(None)
        .unwrap();
    let mut result = Cow::Borrowed(&candidate);
    restore_baseline_orphans(&mut result, checked, None, |_| true).unwrap();
    assert_eq!(result["importers"], candidate["importers"]);
    assert_eq!(
        schema::snapshot_key("alias", "child@1.0.0", section(&result, "snapshots")),
        "child@1.0.0"
    );
    assert!(result["snapshots"].get("alias@child@1.0.0").is_none());
    assert!(result["snapshots"].get("parent@1.0.0").is_none());
    assert_eq!(result["snapshots"]["other@1.0.0"], json!({}));
    super::super::RawGraph::new(&result, DocumentKind::Project)
        .check(None)
        .unwrap();
}

#[test]
fn installed_scope_reuses_checked_reachability_and_does_not_clone_unchanged_records() {
    use std::borrow::Cow;
    let original = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"leaf":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "packages":{"leaf@1.0.0":{"resolution":{"integrity":"leaf"}}},"snapshots":{"leaf@1.0.0":{}}});
    let checked = super::super::RawGraph::new(&original, DocumentKind::Project)
        .check(None)
        .unwrap();
    let mut same = Cow::Borrowed(&original);
    restore_baseline_orphans(&mut same, checked, None, |_| true).unwrap();
    assert!(matches!(same, Cow::Borrowed(_)));
    let candidate =
        json!({"lockfileVersion":"9.0","importers":{".":{}},"packages":{},"snapshots":{}});
    let mut removed = Cow::Borrowed(&candidate);
    restore_baseline_orphans(&mut removed, checked, None, |_| true).unwrap();
    assert!(matches!(removed, Cow::Borrowed(_)));
}

#[test]
fn installed_scope_prunes_donor_only_orphans_even_without_restoration() {
    use std::borrow::Cow;
    let base = json!({"importers":{".":{"dependencies":{"leaf":{"specifier":"1","version":"1.0.0"}}}},
        "packages":{"leaf@1.0.0":{"resolution":{}},"retained@1.0.0":{"resolution":{}}},
        "snapshots":{"leaf@1.0.0":{},"retained@1.0.0":{}}});
    let checked = super::super::RawGraph::new(&base, DocumentKind::Project)
        .check(None)
        .unwrap();
    let mut donor = base.clone();
    donor["snapshots"]["donor-only@1.0.0"] = json!({});
    donor["packages"]["donor-only@1.0.0"] = json!({"resolution":{}});
    let mut result = Cow::Borrowed(&donor);
    restore_baseline_orphans(&mut result, checked, None, |_| true).unwrap();
    assert_eq!(result.as_ref(), &base);
    // A new live record is retained, while an old live record that is no
    // longer needed does not become a baseline orphan.
    donor["importers"]["."]["dependencies"] =
        json!({"donor-only":{"specifier":"1","version":"1.0.0"}});
    let mut result = Cow::Borrowed(&donor);
    restore_baseline_orphans(&mut result, checked, None, |_| true).unwrap();
    assert!(result["snapshots"].get("leaf@1.0.0").is_none());
    assert!(result["snapshots"].get("donor-only@1.0.0").is_some());
    assert!(result["snapshots"].get("retained@1.0.0").is_some());
}

#[test]
fn scoped_pruning_rejects_missing_or_invalid_preexisting_orphan_packages() {
    // Scoped pruning's contract preserves even package records that had
    // no importer or snapshot reference in the original graph.
    let baseline = json!({"lockfileVersion":"9.0","importers":{".":{}},"packages":{"orphan@1.0.0":{"resolution":{}}}});
    for (packages, path) in [
        (json!({}), vec!["packages", "orphan@1.0.0"]),
        (
            json!({"orphan@1.0.0":{}}),
            vec!["packages", "orphan@1.0.0", "resolution"],
        ),
    ] {
        let mut document = baseline.clone();
        document["packages"] = packages;
        let result = prune_scoped(&mut document, DocumentKind::Project, &baseline, None);
        assert!(
            matches!(result, Err(LockfileError::InvalidGraph(issues)) if issues.iter().any(|issue| issue.path == path))
        );
    }
}

#[test]
fn installed_scope_restores_only_orphans_compatible_with_final_patches_and_reference_identity() {
    use std::borrow::Cow;
    let original = json!({"lockfileVersion":"9.0","importers":{".":{},"local":{}},
        "patchedDependencies":{"patched@1.0.0":"old"},
        "packages":{
            "child@1.0.0":{"resolution":{"integrity":"child"}},
            "parent@1.0.0":{"resolution":{"integrity":"parent"}},
            "patched@1.0.0":{"resolution":{"integrity":"patched"}},
            "other@1.0.0":{"resolution":{"integrity":"other"}},
            "linkable@1.0.0":{"resolution":{"integrity":"linkable"}}},
        "snapshots":{
            "child@1.0.0":{},
            "parent@1.0.0":{"dependencies":{"alias":"child@1.0.0"}},
            "patched@1.0.0(patch_hash=old)":{},
            "other@1.0.0":{},
            "linkable@1.0.0":{"dependencies":{"local":"link:local"}}}});
    let candidate = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{
        "alias":{"specifier":"npm:child@1.0.0","version":"child@1.0.0"}}},"local":{}},
        "patchedDependencies":{"patched@1.0.0":"new"},
        "packages":{"alias@child@1.0.0":{"resolution":{"integrity":"alias"}}},
        "snapshots":{"alias@child@1.0.0":{}}});
    let checked = super::super::RawGraph::new(&original, DocumentKind::Project)
        .check(None)
        .unwrap();
    let mut result = Cow::Borrowed(&candidate);
    restore_baseline_orphans(&mut result, checked, None, |_| true).unwrap();
    assert!(result["snapshots"].get("parent@1.0.0").is_none());
    assert!(
        result["snapshots"]
            .get("patched@1.0.0(patch_hash=old)")
            .is_none()
    );
    assert_eq!(result["snapshots"]["other@1.0.0"], json!({}));
    assert_eq!(
        result["snapshots"]["linkable@1.0.0"]["dependencies"]["local"],
        "link:local"
    );
    super::super::RawGraph::new(&result, DocumentKind::Project)
        .check(None)
        .unwrap();
    let mut filtered = Cow::Borrowed(&candidate);
    restore_baseline_orphans(&mut filtered, checked, None, |key| key != "other@1.0.0").unwrap();
    assert!(filtered["snapshots"].get("other@1.0.0").is_none());
    assert_eq!(
        filtered["snapshots"]["linkable@1.0.0"]["dependencies"]["local"],
        "link:local"
    );
}

#[test]
fn discarded_candidate_orphans_do_not_change_restored_alias_identity() {
    use std::borrow::Cow;
    let original = json!({"lockfileVersion":"9.0","importers":{".":{}},
        "packages":{"alias@child@1.0.0":{"resolution":{}},"other@1.0.0":{"resolution":{}}},
        "snapshots":{"alias@child@1.0.0":{},"other@1.0.0":{}}});
    let candidate = json!({"lockfileVersion":"9.0","importers":{".":{}},
        "packages":{"child@1.0.0":{"resolution":{}},"unused@1.0.0":{"resolution":{}}},
        "snapshots":{"child@1.0.0":{},"unused@1.0.0":{"dependencies":{"alias":"child@1.0.0"}}}});
    let checked = super::super::RawGraph::new(&original, DocumentKind::Project)
        .check(None)
        .unwrap();
    let mut result = Cow::Borrowed(&candidate);
    restore_baseline_orphans(&mut result, checked, None, |_| true).unwrap();
    assert_eq!(result["snapshots"], original["snapshots"]);
    super::super::RawGraph::new(&result, DocumentKind::Project)
        .check(None)
        .unwrap();
}

#[test]
fn patched_orphan_uses_retained_package_record_without_borrowing_fields() {
    use std::borrow::Cow;
    let key = "p@file:vendor/p.tgz";
    let instance = format!("{key}(patch_hash=old)");
    let original = json!({"lockfileVersion":"9.0","importers":{".":{}},
        "patchedDependencies":{"p@1.0.0":"old"},
        "packages":{key:{"version":"1.0.0","resolution":{}}},
        "snapshots":{(&instance):{}}});
    let candidate = json!({"lockfileVersion":"9.0","importers":{".":{}},
        "patchedDependencies":{"p@1.0.0":"old"},
        "packages":{key:{"resolution":{}}}});
    let checked = super::super::RawGraph::new(&original, DocumentKind::Project)
        .check(None)
        .unwrap();
    let mut result = Cow::Borrowed(&candidate);
    restore_baseline_orphans(&mut result, checked, None, |_| true).unwrap();
    assert!(result["snapshots"].get(&instance).is_none());
    assert_eq!(result["packages"][key], candidate["packages"][key]);
    super::super::RawGraph::new(&result, DocumentKind::Project)
        .check(None)
        .unwrap();
}

#[test]
fn shared_orphan_uses_candidate_edges_before_propagating_restoration_conflicts() {
    use std::borrow::Cow;
    let original = json!({"lockfileVersion":"9.0","importers":{".":{}},
        "packages":{"alias@child@1.0.0":{"resolution":{}},"parent@1.0.0":{"resolution":{}},
            "ancestor@1.0.0":{"resolution":{}},"other@1.0.0":{"resolution":{}}},
        "snapshots":{"alias@child@1.0.0":{},"parent@1.0.0":{"dependencies":{"alias":"child@1.0.0"}},
            "ancestor@1.0.0":{"dependencies":{"parent":"1.0.0"}},"other@1.0.0":{}}});
    let candidate = json!({"lockfileVersion":"9.0","importers":{".":{}},
        "packages":{"child@1.0.0":{"resolution":{}},"parent@1.0.0":{"resolution":{}}},
        "snapshots":{"child@1.0.0":{},"parent@1.0.0":{"dependencies":{"alias":"child@1.0.0"}}}});
    let checked = super::super::RawGraph::new(&original, DocumentKind::Project)
        .check(None)
        .unwrap();
    let mut result = Cow::Borrowed(&candidate);
    restore_baseline_orphans(&mut result, checked, None, |_| true).unwrap();
    assert!(result["snapshots"].get("alias@child@1.0.0").is_none());
    assert!(result["snapshots"].get("ancestor@1.0.0").is_none());
    assert_eq!(
        result["snapshots"]["parent@1.0.0"],
        candidate["snapshots"]["parent@1.0.0"]
    );
    assert_eq!(result["snapshots"]["child@1.0.0"], json!({}));
    assert_eq!(result["snapshots"]["other@1.0.0"], json!({}));
    super::super::RawGraph::new(&result, DocumentKind::Project)
        .check(None)
        .unwrap();
}

#[test]
fn installed_scope_rebuilds_tentative_closures_after_live_reference_vetoes() {
    use std::borrow::Cow;
    let original = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"shared":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "packages":{"first@child@1.0.0":{"resolution":{}},"second@other@1.0.0":{"resolution":{}},"shared@1.0.0":{"resolution":{}}},
        "snapshots":{"first@child@1.0.0":{"dependencies":{"shared":"1.0.0"}},"second@other@1.0.0":{},"shared@1.0.0":{}}});
    let candidate = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"first":{"specifier":"npm:child@1.0.0","version":"child@1.0.0"}}}},
        "packages":{"child@1.0.0":{"resolution":{}},"shared@1.0.0":{"resolution":{}},"other@1.0.0":{"resolution":{}}},
        "snapshots":{"child@1.0.0":{},"shared@1.0.0":{"dependencies":{"second":"other@1.0.0"}},"other@1.0.0":{}}});
    let checked = super::super::RawGraph::new(&original, DocumentKind::Project)
        .check(None)
        .unwrap();
    let mut result = Cow::Borrowed(&candidate);
    restore_baseline_orphans(&mut result, checked, None, |_| true).unwrap();
    assert!(result["snapshots"].get("first@child@1.0.0").is_none());
    assert!(result["snapshots"].get("shared@1.0.0").is_none());
    assert_eq!(result["snapshots"]["second@other@1.0.0"], json!({}));
    super::super::RawGraph::new(&result, DocumentKind::Project)
        .check(None)
        .unwrap();
}

#[test]
fn only_surviving_candidate_closure_can_veto_baseline_references() {
    use std::borrow::Cow;
    let original = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"shared":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "packages":{"parent@1.0.0":{"resolution":{}},"child@1.0.0":{"resolution":{}},"first@extra@1.0.0":{"resolution":{}},"shared@1.0.0":{"resolution":{}},"second@other@1.0.0":{"resolution":{}}},
        "snapshots":{"parent@1.0.0":{"dependencies":{"alias":"child@1.0.0"}},"child@1.0.0":{},"first@extra@1.0.0":{"dependencies":{"shared":"1.0.0"}},"shared@1.0.0":{},"second@other@1.0.0":{}}});
    let candidate = json!({"lockfileVersion":"9.0","importers":{".":{}},
        "packages":{"shared@1.0.0":{"resolution":{}},"alias@child@1.0.0":{"resolution":{}},"extra@1.0.0":{"resolution":{}},"other@1.0.0":{"resolution":{}}},
        "snapshots":{"shared@1.0.0":{"dependencies":{"alias":"child@1.0.0","first":"extra@1.0.0","second":"other@1.0.0"}},"alias@child@1.0.0":{},"extra@1.0.0":{},"other@1.0.0":{}}});
    let checked = super::super::RawGraph::new(&original, DocumentKind::Project)
        .check(None)
        .unwrap();
    let mut result = Cow::Borrowed(&candidate);
    restore_baseline_orphans(&mut result, checked, None, |_| true).unwrap();
    assert!(result["snapshots"].get("first@extra@1.0.0").is_none());
    assert!(result["snapshots"].get("shared@1.0.0").is_none());
    assert_eq!(result["snapshots"]["second@other@1.0.0"], json!({}));
    assert!(result["snapshots"].get("alias@child@1.0.0").is_none());
    assert_eq!(
        result["snapshots"]["parent@1.0.0"],
        original["snapshots"]["parent@1.0.0"]
    );
    super::super::RawGraph::new(&result, DocumentKind::Project)
        .check(None)
        .unwrap();
}

#[test]
fn package_only_orphans_need_matching_final_policy() {
    use std::borrow::Cow;
    let original = json!({"lockfileVersion":"9.0","importers":{".":{}},"packages":{
        "host@1.0.0":{"resolution":{},"peerDependencies":{"leaf":"^1"}},
        "other@1.0.0":{"resolution":{}}},"snapshots":{}});
    let checked = super::super::RawGraph::new(&original, DocumentKind::Project)
        .check(None)
        .unwrap();
    for candidate in [
        json!({"lockfileVersion":"9.0","importers":{".":{}},"packages":{},"snapshots":{}}),
        json!({"lockfileVersion":"9.0","importers":{".":{}},"packages":{}}),
    ] {
        let mut result = Cow::Borrowed(&candidate);
        restore_baseline_orphans(&mut result, checked, None, |key| key != "host@1.0.0").unwrap();
        assert!(result["packages"].get("host@1.0.0").is_none());
        assert_eq!(
            result["packages"]["other@1.0.0"],
            original["packages"]["other@1.0.0"]
        );
    }
}

#[test]
fn baseline_reference_conflicts_with_live_names_do_not_veto_independent_roots() {
    use std::borrow::Cow;
    let original = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"shared":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "packages":{"parent@1.0.0":{"resolution":{}},"child@1.0.0":{"resolution":{}},"other@1.0.0":{"resolution":{}},"anchor@1.0.0":{"resolution":{}},"shared@1.0.0":{"resolution":{}}},
        "snapshots":{"parent@1.0.0":{"dependencies":{"alias":"child@1.0.0"}},"child@1.0.0":{},"other@1.0.0":{"dependencies":{"alias":"anchor@1.0.0","shared":"1.0.0"}},"anchor@1.0.0":{},"shared@1.0.0":{}}});
    let candidate = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"alias":{"specifier":"npm:anchor@1.0.0","version":"anchor@1.0.0"}}}},
        "packages":{"shared@1.0.0":{"resolution":{}},"alias@child@1.0.0":{"resolution":{}},"alias@anchor@1.0.0":{"resolution":{}}},
        "snapshots":{"shared@1.0.0":{"dependencies":{"alias":"child@1.0.0"}},"alias@child@1.0.0":{},"alias@anchor@1.0.0":{}}});
    let checked = super::super::RawGraph::new(&original, DocumentKind::Project)
        .check(None)
        .unwrap();
    let mut result = Cow::Borrowed(&candidate);
    restore_baseline_orphans(&mut result, checked, None, |_| true).unwrap();
    assert!(result["snapshots"].get("other@1.0.0").is_none());
    assert!(result["snapshots"].get("shared@1.0.0").is_none());
    assert_eq!(
        result["snapshots"]["parent@1.0.0"],
        original["snapshots"]["parent@1.0.0"]
    );
    assert_eq!(result["snapshots"]["alias@anchor@1.0.0"], json!({}));
    super::super::RawGraph::new(&result, DocumentKind::Project)
        .check(None)
        .unwrap();
}

proptest::proptest! {
    #[test]
    fn maximal_restoration_agrees_with_full_closure_oracle(
        edges in proptest::collection::vec((0usize..8,0usize..8),0..30),
        conflicts in proptest::collection::vec((0usize..8,0usize..8),0..15),
        root_ids in proptest::collection::btree_set(0usize..8,1..9),
        invalid_ids in proptest::collection::btree_set(0usize..8,0..5),
        candidate_ids in proptest::collection::btree_set(0usize..8,0..9),
    ) {
        let keys = ["a","b","c","d","e","f","g","h"];
        let mut closure = RestorationClosure::default();
        closure.snapshots.extend(keys);
        let mut children: HashMap<&str,Vec<&str>> = HashMap::new();
        for (a,b) in edges {
            children.entry(keys[a]).or_default().push(keys[b]);
            closure.parents.entry(keys[b]).or_default().push(keys[a]);
        }
        let mut incompatible: HashMap<&str,Vec<&str>> = HashMap::new();
        for (a,b) in conflicts {
            incompatible.entry(keys[a]).or_default().push(keys[b]);
            incompatible.entry(keys[b]).or_default().push(keys[a]);
        }
        let intrinsic: BTreeSet<_> = invalid_ids.iter().map(|&id|keys[id]).collect();
        let roots: BTreeSet<_> = root_ids.iter().map(|&id|keys[id].to_owned()).collect();
        let candidate = json!({"snapshots": candidate_ids.iter().map(|&id|(keys[id].to_owned(),json!({}))).collect::<serde_json::Map<_,_>>()});
        let mut accepted = HashSet::new();
        let expand = |root: &str, selected: &HashSet<&'static str>| {
            let mut out = selected.clone();
            let mut pending = vec![*keys.iter().find(|&&key|key==root).unwrap()];
            while let Some(node) = pending.pop() {
                if out.insert(node) { pending.extend(children.get(node).into_iter().flatten().copied()); }
            }
            out
        };
        let compatible = |nodes:&HashSet<&str>| !nodes.iter().any(|node| intrinsic.contains(node) || incompatible.get(node).into_iter().flatten().any(|other|nodes.contains(other)));
        let mut expected = BTreeSet::new();
        for root in roots.iter().filter(|key|candidate["snapshots"].get(*key).is_some()).chain(roots.iter().filter(|key|candidate["snapshots"].get(*key).is_none())) {
            let trial = expand(root,&accepted);
            if compatible(&trial) { accepted=trial; expected.insert(root.clone()); }
        }
        let actual = closure.select_with_conflicts(&candidate,&roots,&HashSet::new(),intrinsic.clone(),incompatible.clone());
        proptest::prop_assert_eq!(&actual,&expected);
        for root in roots.difference(&actual) { proptest::prop_assert!(!compatible(&expand(root,&accepted))); }
    }
}

#[test]
fn common_ancestor_reuse_preserves_independent_roots_across_conflicts() {
    let mut closure = RestorationClosure::default();
    closure.parents.insert(
        "shared",
        vec!["left", "right", "third", "fourth", "independent"],
    );
    for (root, endpoint) in [
        ("left", "a"),
        ("right", "b"),
        ("third", "c"),
        ("fourth", "d"),
    ] {
        closure.parents.insert(endpoint, vec![root]);
    }
    let mut blocked = BTreeSet::new();
    let mut cache = Vec::new();
    for (root, endpoint) in [
        ("left", "a"),
        ("right", "b"),
        ("third", "c"),
        ("fourth", "d"),
    ] {
        closure.block_common_ancestors(&mut blocked, ["shared", endpoint], &mut cache);
        assert!(blocked.contains(root));
        assert!(!blocked.contains("independent"));
        assert!(cache.len() <= 4);
    }
    assert_eq!(
        blocked,
        BTreeSet::from(["left", "right", "third", "fourth"])
    );
}
