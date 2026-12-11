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
            "other@1.0.0":{"resolution":{}}},
        "snapshots":{"alias@child@1.0.0":{},"parent@1.0.0":{"dependencies":{"alias":"child@1.0.0"}},
            "other@1.0.0":{}}});
    let candidate = json!({"lockfileVersion":"9.0","importers":{".":{}},
        "packages":{"child@1.0.0":{"resolution":{}},"parent@1.0.0":{"resolution":{}}},
        "snapshots":{"child@1.0.0":{},"parent@1.0.0":{"dependencies":{"alias":"child@1.0.0"}}}});
    let checked = super::super::RawGraph::new(&original, DocumentKind::Project)
        .check(None)
        .unwrap();
    let mut result = Cow::Borrowed(&candidate);
    restore_baseline_orphans(&mut result, checked, None, |_| true).unwrap();
    assert!(result["snapshots"].get("alias@child@1.0.0").is_none());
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
        "packages":{"parent@1.0.0":{"resolution":{}},"child@1.0.0":{"resolution":{}},"first@extra@1.0.0":{"resolution":{}},"shared@1.0.0":{"resolution":{}}},
        "snapshots":{"parent@1.0.0":{"dependencies":{"alias":"child@1.0.0"}},"child@1.0.0":{},"first@extra@1.0.0":{"dependencies":{"shared":"1.0.0"}},"shared@1.0.0":{}}});
    let candidate = json!({"lockfileVersion":"9.0","importers":{".":{}},
        "packages":{"shared@1.0.0":{"resolution":{}},"alias@child@1.0.0":{"resolution":{}},"extra@1.0.0":{"resolution":{}}},
        "snapshots":{"shared@1.0.0":{"dependencies":{"alias":"child@1.0.0","first":"extra@1.0.0"}},"alias@child@1.0.0":{},"extra@1.0.0":{}}});
    let checked = super::super::RawGraph::new(&original, DocumentKind::Project)
        .check(None)
        .unwrap();
    let mut result = Cow::Borrowed(&candidate);
    restore_baseline_orphans(&mut result, checked, None, |_| true).unwrap();
    assert!(result["snapshots"].get("first@extra@1.0.0").is_none());
    assert!(result["snapshots"].get("shared@1.0.0").is_none());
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
    let candidate =
        json!({"lockfileVersion":"9.0","importers":{".":{}},"packages":{},"snapshots":{}});
    let checked = super::super::RawGraph::new(&original, DocumentKind::Project)
        .check(None)
        .unwrap();
    let mut result = Cow::Borrowed(&candidate);
    restore_baseline_orphans(&mut result, checked, None, |key| key != "host@1.0.0").unwrap();
    assert!(result["packages"].get("host@1.0.0").is_none());
    assert_eq!(
        result["packages"]["other@1.0.0"],
        original["packages"]["other@1.0.0"]
    );
}
