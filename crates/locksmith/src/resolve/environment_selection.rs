//! Select a complete pnpm bootstrap graph and interpret the project with its runner.
use super::{MergeTarget, Source};
use crate::model::error::missing;
use crate::{
    DocumentKind, Lockfile, LockfileError, Value, WorkspaceConfig,
    model::{graph, manifest::ManagerPolicy},
};
use std::sync::Arc;

/// Bootstrap selection retains the proof and the exact immutable source.
/// A workspace may choose a preliminary duplicate candidate, but the final
/// resolver can extract a document only after all deferred bodies are checked.
pub(crate) struct EnvironmentChoice<'doc, 'cfg, 'deferred> {
    side: usize,
    source: Option<&'doc Lockfile>,
    proof: Option<graph::RepairableGraph<'doc, 'cfg, 'deferred>>,
}

impl EnvironmentChoice<'_, '_, '_> {
    pub(crate) fn side(self) -> usize {
        self.side
    }

    pub(crate) fn into_complete(self) -> Result<Option<Arc<Value>>, LockfileError> {
        let Some(proof) = self.proof else {
            return Ok(None);
        };
        let original = proof.document();
        let checked = proof.into_checked_if_complete().ok_or_else(|| {
            missing(
                &["snapshots"],
                "remaining bootstrap snapshot alternatives require recovery",
            )
        })?;
        let arc = self
            .source
            .and_then(|lock| lock.document_arc(DocumentKind::Environment))
            .expect("checked bootstrap source");
        debug_assert!(std::ptr::eq(arc.as_ref(), original));
        debug_assert!(std::ptr::eq(arc.as_ref(), checked.document()));
        Ok(Some(arc))
    }
}

// Package-manager dependencies and their transitive platform binaries form a
// separate lock document. Reuse the complete graph for the declared manager.
pub(crate) fn environment_source<'doc, 'cfg, 'deferred>(
    locks: [Option<&'doc Lockfile>; 3],
    target: MergeTarget,
    root: Option<&Value>,
    mut configuration: impl FnMut(usize) -> Option<&'cfg WorkspaceConfig>,
    duplicate_snapshots: [&'deferred [String]; 3],
) -> Result<EnvironmentChoice<'doc, 'cfg, 'deferred>, LockfileError> {
    let mut best = None;
    let mut invalid_environment = None;
    let mut matched_config = false;
    let mut wanted = None;
    for side in [target.index(), target.other_index(), Source::Base as usize] {
        let Some(config) = configuration(side) else {
            continue;
        };
        let lock = locks[side];
        if !config.matches_config_dependencies(lock.and_then(Lockfile::environment)) {
            continue;
        }
        matched_config = true;
        let recorded = lock.and_then(Lockfile::recorded_pnpm_version);
        let same_runner = config
            .pnpm_version
            .as_ref()
            .zip(recorded.as_ref())
            .is_none_or(|(v, pin)| v == pin);
        let policy = ManagerPolicy::for_workspace(root, Some(config), recorded.as_ref());
        let missing_pin = match policy {
            ManagerPolicy::Ignored => false,
            ManagerPolicy::Unspecified if same_runner => false,
            ManagerPolicy::Unspecified => continue,
            ManagerPolicy::Declared(manager) => {
                wanted = Some(manager.specifier);
                match lock.and_then(|lock| lock.matches_pnpm_manager(&manager)) {
                    Some(true) if same_runner || !manager.requires_pin => false,
                    None if !manager.requires_pin => true,
                    _ => continue,
                }
            }
        };
        let proof = if let Some(env) = lock.and_then(Lockfile::environment) {
            // Recovery checks each duplicate snapshot body after choosing an environment.
            let raw = graph::RawGraph::new(env, DocumentKind::Environment);
            match raw.check_repairable(Some(config), duplicate_snapshots[side]) {
                Ok(proof) => Some(proof),
                Err(issues) => {
                    invalid_environment.get_or_insert(issues);
                    continue;
                }
            }
        } else {
            None
        };
        let choice = EnvironmentChoice {
            side,
            source: lock,
            proof,
        };
        let priority = (missing_pin, !same_runner);
        if priority == (false, false) {
            return Ok(choice);
        }
        if best.as_ref().is_none_or(|(old, _)| priority < *old) {
            best = Some((priority, choice));
        }
    }
    if let Some((_, choice)) = best {
        return Ok(choice);
    }
    if let Some(issues) = invalid_environment {
        return Err(LockfileError::InvalidGraph(issues));
    }
    if matched_config {
        let message = wanted.map_or_else(
            || "no bootstrap graph matches the configured pnpm version".to_owned(),
            |version| {
                format!(
                    "no locked bootstrap graph for pnpm@{version} matches the final configuration"
                )
            },
        );
        return Err(missing(
            &["importers", ".", "packageManagerDependencies", "pnpm"],
            message,
        ));
    }
    Err(missing(
        &["importers", ".", "configDependencies"],
        "no bootstrap graph matches the final configuration dependencies",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_bootstrap_requires_complete_snapshot_evidence() {
        let lock = Lockfile::parse("lockfileVersion: '9.0'\nimporters:\n  .:\n    packageManagerDependencies:\n      pnpm: {specifier: 12.21.0, version: 12.21.0}\npackages:\n  pnpm@12.21.0: {resolution: {}}\nsnapshots:\n  pnpm@12.21.0: {}\n---\nlockfileVersion: '9.0'\nimporters:\n  .: {}\n").unwrap();
        let config = WorkspaceConfig::default();
        let chosen = environment_source(
            [Some(&lock); 3],
            MergeTarget::Ours,
            None,
            |_| Some(&config),
            [&[]; 3],
        )
        .unwrap();
        let original = lock.environment().unwrap();
        assert!(std::ptr::eq(
            chosen.into_complete().unwrap().unwrap().as_ref(),
            original
        ));
        let deferred = [String::from("pnpm@12.21.0")];
        let preliminary = environment_source(
            [Some(&lock); 3],
            MergeTarget::Ours,
            None,
            |_| Some(&config),
            [&deferred; 3],
        )
        .unwrap();
        assert!(preliminary.into_complete().is_err());
    }
}
