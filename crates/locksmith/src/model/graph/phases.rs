//! Borrowed graph phases. A parsed document may still need graph recovery;
//! successful validation is a capability tied to its immutable source and
//! runner/configuration policy, not a new serialized representation.
use std::collections::BTreeSet;

use crate::{DocumentKind, LockfileError, ValidationIssue, Value, WorkspaceConfig, model::patch};

use super::{
    DependencyClosure, closure, for_each_checked_reference, orphan_issues, orphan_issues_checked,
    validate_with_unresolved_snapshots,
};

/// Parsed or assembled graph; references may be absent or inconsistent.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RawGraph<'doc> {
    document: &'doc Value,
    kind: DocumentKind,
    patch_policy: patch::RangePolicy,
}

impl<'doc> RawGraph<'doc> {
    pub(crate) fn new(document: &'doc Value, kind: DocumentKind) -> Self {
        Self {
            document,
            kind,
            patch_policy: patch::RangePolicy::Unspecified,
        }
    }

    pub(crate) fn with_patch_policy(mut self, policy: patch::RangePolicy) -> Self {
        self.patch_policy = policy;
        self
    }

    fn policy(self, workspace: Option<&WorkspaceConfig>) -> super::Policy<'_> {
        super::Policy {
            workspace,
            patches: self.patch_policy.with_config(workspace),
        }
    }

    pub(crate) fn document(self) -> &'doc Value {
        self.document
    }

    pub(crate) fn kind(self) -> DocumentKind {
        self.kind
    }

    /// Verify only the selected reachable closure. Unrelated stale records can
    /// remain in a candidate used for a scoped repair or convergence.
    pub(crate) fn closure(
        self,
        roots: &BTreeSet<String>,
    ) -> Result<DependencyClosure, LockfileError> {
        self.check_scope(roots, None).map(ScopedGraph::into_closure)
    }

    pub(crate) fn check_scope(
        self,
        roots: &BTreeSet<String>,
        config: Option<&WorkspaceConfig>,
    ) -> Result<ScopedGraph<'doc>, LockfileError> {
        let closure = closure(
            self.document,
            self.kind,
            roots,
            self.patch_policy.with_config(config),
        )?;
        Ok(ScopedGraph { raw: self, closure })
    }

    pub(crate) fn orphan_issues(self) -> Vec<ValidationIssue> {
        orphan_issues(self.document, self.kind)
    }

    /// Validate all records and reference edges under this policy. It does not
    /// assert manifest parity, peer satisfaction or absence of orphan records.
    pub(crate) fn check<'cfg>(
        self,
        config: Option<&'cfg WorkspaceConfig>,
    ) -> Result<CheckedGraph<'doc, 'cfg>, Vec<ValidationIssue>> {
        let issues =
            validate_with_unresolved_snapshots(self.document, self.kind, self.policy(config), &[]);
        if !issues.is_empty() {
            return Err(issues);
        }
        Ok(CheckedGraph { raw: self, config })
    }

    /// Validate a candidate whose listed snapshot bodies still need recovery.
    /// Reference/body checks for those explicit records are deferred; their
    /// package identity, patch and peer declaration checks remain mandatory.
    pub(crate) fn check_repairable<'cfg, 'deferred>(
        self,
        config: Option<&'cfg WorkspaceConfig>,
        unresolved: &'deferred [String],
    ) -> Result<RepairableGraph<'doc, 'cfg, 'deferred>, Vec<ValidationIssue>> {
        let issues = validate_with_unresolved_snapshots(
            self.document,
            self.kind,
            self.policy(config),
            unresolved,
        );
        if !issues.is_empty() {
            return Err(issues);
        }
        Ok(RepairableGraph {
            raw: self,
            config,
            unresolved,
        })
    }
}

/// A verified reachable subgraph of a raw document. The proof is tied to
/// that immutable document and the exact selected closure; unrelated records
/// can still be stale or missing. It does not attest catalog/configuration rules.
#[derive(Debug)]
pub(crate) struct ScopedGraph<'doc> {
    raw: RawGraph<'doc>,
    closure: DependencyClosure,
}

impl<'doc> ScopedGraph<'doc> {
    pub(crate) fn document(&self) -> &'doc Value {
        self.raw.document()
    }

    pub(crate) fn closure(&self) -> &DependencyClosure {
        &self.closure
    }

    pub(crate) fn into_closure(self) -> DependencyClosure {
        self.closure
    }
}

/// A recovery candidate with explicitly deferred snapshot bodies. If any
/// records were deferred, recovery must be followed by a fresh whole-graph
/// check; an empty deferred set already establishes CheckedGraph's invariants.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RepairableGraph<'doc, 'cfg, 'deferred> {
    raw: RawGraph<'doc>,
    config: Option<&'cfg WorkspaceConfig>,
    unresolved: &'deferred [String],
}

impl<'doc, 'cfg, 'deferred> RepairableGraph<'doc, 'cfg, 'deferred> {
    pub(crate) fn document(self) -> &'doc Value {
        self.raw.document()
    }

    pub(crate) fn unresolved(self) -> &'deferred [String] {
        self.unresolved
    }

    /// No records were deferred, so this scan already established the same
    /// invariants as RawGraph::check. Reuse the proof without rescanning.
    pub(crate) fn into_checked_if_complete(self) -> Option<CheckedGraph<'doc, 'cfg>> {
        self.unresolved().is_empty().then_some(CheckedGraph {
            raw: self.raw,
            config: self.config,
        })
    }
}

/// Globally checked references, record shapes and recorded catalog/settings
/// rules under the borrowed configuration. No public constructor can bypass
/// validation, and the immutable borrow prevents stale proofs after a mutation.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CheckedGraph<'doc, 'cfg> {
    raw: RawGraph<'doc>,
    config: Option<&'cfg WorkspaceConfig>,
}

impl<'doc, 'cfg> CheckedGraph<'doc, 'cfg> {
    pub(crate) fn document(self) -> &'doc Value {
        self.raw.document()
    }

    pub(crate) fn kind(self) -> DocumentKind {
        self.raw.kind()
    }

    pub(crate) fn configuration(self) -> Option<&'cfg WorkspaceConfig> {
        self.config
    }

    pub(crate) fn orphan_issues(self) -> Vec<ValidationIssue> {
        orphan_issues_checked(self.document(), self.kind())
    }

    /// Visit references of a record in this immutable checked graph. Callers
    /// cannot provide arbitrary raw records under a checked proof.
    pub(crate) fn for_each_reference(
        self,
        section: &str,
        key: &str,
        include_dev: bool,
        visit: impl FnMut(&'static str, &'doc str, &'doc str),
    ) {
        let record = self.document()[section]
            .get(key)
            .expect("checked graph record");
        for_each_checked_reference(record, section, include_dev, visit);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn graph() -> Value {
        json!({
            "lockfileVersion":"9.0",
            "importers":{
                ".":{"dependencies":{
                    "alias":{"specifier":"npm:pkg@1.0.0","version":"pkg@1.0.0(host@2.0.0)"},
                    "local":{"specifier":"workspace:*","version":"link:app"}
                }},
                "app":{"dependencies":{"host":{"specifier":"2.0.0","version":"2.0.0"}},
                    "devDependencies":{"tool":{"specifier":"1.0.0","version":"1.0.0"}}}
            },
            "snapshots":{
                "pkg@1.0.0(host@2.0.0)":{"dependencies":{"host":"2.0.0"}},
                "host@2.0.0":{},"tool@1.0.0":{},"retained@1.0.0":{}
            },
            "packages":{
                "pkg@1.0.0":{"resolution":{},"peerDependencies":{"host":"*"}},
                "host@2.0.0":{"resolution":{}},"tool@1.0.0":{"resolution":{}},
                "retained@1.0.0":{"resolution":{}}
            }
        })
    }

    #[test]
    fn raw_scoped_and_deferred_candidates_have_distinct_guarantees() {
        let mut doc = graph();
        doc["snapshots"]["retained@1.0.0"]["dependencies"] = json!({"missing":"1.0.0"});
        let raw = RawGraph::new(&doc, DocumentKind::Project);
        let config = WorkspaceConfig::default();
        let roots = BTreeSet::from([".".to_owned()]);
        let scoped = raw.check_scope(&roots, Some(&config)).unwrap();
        assert!(std::ptr::eq(scoped.document(), &doc));
        assert_eq!(
            scoped.closure().importers,
            BTreeSet::from([".".to_owned(), "app".to_owned()])
        );
        assert_eq!(
            scoped.closure().snapshots,
            BTreeSet::from(["pkg@1.0.0(host@2.0.0)".to_owned(), "host@2.0.0".to_owned()])
        );
        assert_eq!(
            scoped.closure().packages,
            BTreeSet::from(["pkg@1.0.0".to_owned(), "host@2.0.0".to_owned()])
        );
        assert_eq!(raw.closure(&roots).unwrap(), scoped.into_closure());
        assert!(raw.check(Some(&config)).is_err());
        let deferred = ["retained@1.0.0".to_owned()];
        let repairable = raw.check_repairable(Some(&config), &deferred).unwrap();
        assert!(std::ptr::eq(repairable.document(), &doc));
        assert_eq!(repairable.unresolved(), &deferred);
        assert!(repairable.into_checked_if_complete().is_none());
        assert!(raw.check_repairable(Some(&config), &[]).is_err());

        // A deferred snapshot does not exempt its package metadata or an
        // unrelated importer edge from validation.
        let mut invalid = doc.clone();
        invalid["packages"]["retained@1.0.0"]["resolution"] = Value::Null;
        invalid["importers"]["app"]["dependencies"]["missing"] =
            json!({"specifier":"1.0.0","version":"1.0.0"});
        let errors = RawGraph::new(&invalid, DocumentKind::Project)
            .check_repairable(Some(&config), &deferred)
            .unwrap_err();
        assert!(
            errors
                .iter()
                .all(|issue| issue.missing_project_child().is_none())
        );
        assert!(
            errors
                .iter()
                .any(|issue| issue.path == ["packages", "retained@1.0.0", "resolution"])
        );
        assert!(
            errors
                .iter()
                .any(|issue| issue.path == ["importers", "app", "missing"])
        );
        assert!(
            !errors
                .iter()
                .any(|issue| issue.path == ["snapshots", "retained@1.0.0", "missing"])
        );
    }

    #[test]
    fn only_missing_project_children_are_recoverable_regardless_of_wording() {
        let mut doc = graph();
        // A malformed group and a dangling dependency can have the same diagnostic path.
        doc["snapshots"]["retained@1.0.0"] = json!({
            "dependencies":{"optionalDependencies":"1.0.0"},
            "optionalDependencies":false
        });
        let mut issues = RawGraph::new(&doc, DocumentKind::Project)
            .check(None)
            .unwrap_err();
        assert_eq!(issues.len(), 2);
        assert_eq!(issues[0].path, issues[1].path);
        for issue in &mut issues {
            issue.message.clear();
        }
        assert_eq!(
            issues
                .iter()
                .filter_map(ValidationIssue::missing_project_child)
                .collect::<Vec<_>>(),
            [("retained@1.0.0", "optionalDependencies")]
        );
        let environment = RawGraph::new(&doc, DocumentKind::Environment)
            .check(None)
            .unwrap_err();
        assert!(
            environment
                .iter()
                .all(|issue| issue.missing_project_child().is_none())
        );
    }

    #[test]
    fn direct_snapshot_roots_are_exact_record_keys_not_dependency_locators() {
        let doc = json!({
            "importers":{},
            "snapshots":{"link:legacy":{},"@link:legacy":{"dependencies":{"unused":"1.0.0"}}},
            "packages":{"link:legacy":{"resolution":{}},"@link:legacy":{"resolution":{}}}
        });
        let (instances, packages) = super::super::closure_refs_from_edges(
            &doc,
            &doc["importers"],
            None,
            &BTreeSet::from(["link:legacy".to_owned()]),
            None,
        )
        .unwrap();
        assert!(instances.contains("link:legacy"));
        assert!(packages.contains("link:legacy"));
        assert_eq!(instances.len(), 1);
        assert_eq!(packages.len(), 1);
        // A direct identity must not resolve to a similarly spelled locator.
        let mut missing = doc.clone();
        missing["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove("link:legacy");
        let error = super::super::closure_refs_from_edges(
            &missing,
            &missing["importers"],
            None,
            &BTreeSet::from(["link:legacy".to_owned()]),
            None,
        )
        .unwrap_err();
        assert!(matches!(error, LockfileError::InvalidGraph(issues)
            if issues.iter().any(|issue| issue.path == ["snapshots","link:legacy",""]
                && issue.message == "missing snapshot @link:legacy"
                && issue.missing_project_child().is_none())));
    }

    #[test]
    fn a_non_mapping_raw_document_cannot_attest_graph_structure() {
        for doc in [Value::Null, json!([]), json!("not a document")] {
            let raw = RawGraph::new(&doc, DocumentKind::Project);
            let issues = raw.check(None).unwrap_err();
            assert_eq!(issues.len(), 1);
            assert!(issues[0].path.is_empty());
            assert!(issues[0].missing_project_child().is_none());
            assert_eq!(issues[0].message, "expected a mapping");
        }
    }

    #[test]
    fn a_checked_graph_attests_the_configured_catalog_policy() {
        let mut doc = graph();
        doc["importers"]["app"]["dependencies"]["host"]["specifier"] = "catalog:".into();
        doc["catalogs"] = json!({"default":{"host":{"specifier":"^2.0.0","version":"2.0.0"}}});
        let raw = RawGraph::new(&doc, DocumentKind::Project);
        let matching = WorkspaceConfig::from_pnpm(&json!({"catalog":{"host":"^2.0.0"}})).unwrap();
        let incompatible =
            WorkspaceConfig::from_pnpm(&json!({"catalog":{"host":"^1.0.0"}})).unwrap();
        let proof = raw.check(Some(&matching)).unwrap();
        assert!(std::ptr::eq(proof.configuration().unwrap(), &matching));
        assert!(raw.check(None).is_ok());
        let errors = raw.check(Some(&incompatible)).unwrap_err();
        assert!(
            errors
                .iter()
                .any(|issue| issue.path == ["importers", "app", "dependencies", "host"])
        );
    }

    #[test]
    fn checked_orphan_traversal_reuses_the_same_source_and_policy() {
        let doc = graph();
        let raw = RawGraph::new(&doc, DocumentKind::Project);
        let config = WorkspaceConfig::default();
        let checked = raw.check(Some(&config)).unwrap();
        let complete = raw
            .check_repairable(Some(&config), &[])
            .unwrap()
            .into_checked_if_complete()
            .unwrap();
        let still_deferred = ["pending@1.0.0".to_owned()];
        assert!(
            raw.check_repairable(Some(&config), &still_deferred)
                .unwrap()
                .into_checked_if_complete()
                .is_none(),
            "an explicit unresolved set cannot impersonate a complete proof"
        );
        assert!(std::ptr::eq(complete.document(), checked.document()));
        assert_eq!(complete.kind(), checked.kind());
        assert!(std::ptr::eq(
            complete.configuration().unwrap(),
            checked.configuration().unwrap()
        ));
        assert!(std::ptr::eq(checked.document(), &doc));
        assert!(std::ptr::eq(checked.configuration().unwrap(), &config));
        assert_eq!(checked.kind(), DocumentKind::Project);
        // Orphan reachability uses the already verified edge shapes rather
        // than rebuilding structural validation diagnostics.
        assert_eq!(checked.orphan_issues(), raw.orphan_issues());
    }
}
