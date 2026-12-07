use super::*;
use serde_json::json;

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
