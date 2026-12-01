//! Obtain individual missing records from compatible parents or a resolved graph.
use super::ParentSlots;
use crate::{
    Lockfile, LockfileError, MergeContext, MergeTarget, Value, WorkspaceConfig,
    model::error::missing, model::graph, model::manifest, model::patch, model::pin, model::schema,
    resolve,
};
use std::{borrow::Cow, cell::OnceCell, collections::HashSet};

pub(super) struct Evidence<'a> {
    pub(super) lock: &'a Lockfile,
    pub(super) context: &'a ParentSlots<'a>,
    rules: OnceCell<manifest::Overrides<'a>>,
    snapshot_releases: OnceCell<Vec<(&'a Value, HashSet<&'a str>)>>,
}

impl<'a> Evidence<'a> {
    pub(super) fn new(lock: &'a Lockfile, context: &'a ParentSlots<'a>) -> Self {
        Self {
            lock,
            context,
            rules: OnceCell::new(),
            snapshot_releases: OnceCell::new(),
        }
    }

    pub(super) fn merge_context(
        &self,
        configurations: [&'a WorkspaceConfig; 3],
    ) -> MergeContext<'a> {
        MergeContext {
            target: MergeTarget::Ours,
            manifests: self.context.manifests,
            configurations,
            configuration: self.context.configuration,
            patches: self.context.patches,
            registry: self.context.registry,
        }
    }

    pub(super) fn resolved<'r>(
        &self,
        doc: &Value,
        cache: &'r mut Option<Lockfile>,
    ) -> Result<&'r Value, LockfileError> {
        if self.context.parents.iter().skip(2).any(Option::is_some) {
            return Err(missing(
                &["parents"],
                "resolving this dependency requires a two-parent merge",
            ));
        }
        if cache.is_none() {
            let parent = |index: usize| -> Result<_, LockfileError> {
                let Some((lock, config)) = self.context.parents.get(index).copied().flatten()
                else {
                    return Ok((self.lock, Cow::Borrowed(doc), self.context.configuration));
                };
                let project = lock
                    .project()
                    .ok_or_else(|| missing(&["parents"], "expected a project lockfile"))?;
                Ok((lock, compatible_artifacts(doc, project), config))
            };
            let (base, base_view, b) = parent(0)?;
            let (other, other_view, t) = parent(1)?;
            let context = self.merge_context([b, self.context.configuration, t]);
            *cache = Some(resolve::resolve_project(
                [base, self.lock, other],
                [&base_view, doc, &other_view],
                &context,
            )?);
        }
        Ok(cache.as_ref().unwrap().project().expect("resolved project"))
    }

    // Return a record that can be restored independently, deferring records
    // which need the workspace's peer bindings to a single contextual solve.
    pub(super) fn record(
        &self,
        doc: &Value,
        section: &str,
        key: &str,
    ) -> Result<Option<Value>, LockfileError> {
        let package = pin::package_key(key);
        let mut agreed = None;
        let mut local_candidate = false;
        for &(lock, config) in self.context.parents.iter().flatten() {
            let Some(parent) = lock.project() else {
                continue;
            };
            let Some(record) = parent[section].get(key) else {
                continue;
            };
            if section == "snapshots" && !same_artifact(doc, parent, package) {
                continue;
            }
            local_candidate = true;
            if config.resolution != self.context.configuration.resolution
                || config.override_tie_break != self.context.configuration.override_tie_break
                || !manifest::same_overrides(doc, parent)
                || !patch::records_match(doc, schema::rule_map(parent, "patchedDependencies"))
            {
                continue;
            }
            if agreed.is_some_and(|first| first != record) {
                return Err(missing(
                    &[section, key],
                    "parents disagree on the missing record",
                ));
            }
            agreed = Some(record);
        }
        if let Some(record) = agreed {
            return Ok(Some(record.clone()));
        }
        if let Some(registry) = self
            .context
            .registry
            .filter(|r| r.releases.contains_key(package))
        {
            return resolve::published::locked_record(
                doc,
                self.context.configuration,
                self.rules.get_or_init(|| {
                    manifest::Overrides::new(
                        self.lock.project().expect("project"),
                        self.context.configuration,
                    )
                }),
                registry,
                section,
                key,
            );
        }
        // A sibling instance can witness the release's dependencies. Contextual
        // resolution must still reconstruct this exact peer/patch identity.
        if section == "snapshots" && key != package && self.can_rebind(doc, package) {
            return Ok(None);
        }
        if !local_candidate
            && let Some(error) = resolve::published::missing_locked(
                &[section, key],
                key,
                self.context.configuration,
                self.context.registry,
            )
        {
            return Err(error);
        }
        Ok(None)
    }
    fn can_rebind(&self, doc: &Value, package: &str) -> bool {
        self.snapshot_releases
            .get_or_init(|| {
                self.context
                    .parents
                    .iter()
                    .flatten()
                    .map(|(lock, _)| *lock)
                    .chain([self.lock])
                    .filter_map(Lockfile::project)
                    .filter_map(|source| {
                        Some((
                            source,
                            graph::section(source, "snapshots")?
                                .keys()
                                .map(|id| pin::package_key(id))
                                .collect(),
                        ))
                    })
                    .collect()
            })
            .iter()
            .any(|(source, keys)| keys.contains(package) && same_artifact(doc, source, package))
    }
}

fn same_artifact(doc: &Value, parent: &Value, package: &str) -> bool {
    doc["packages"][package]
        .get("resolution")
        .is_none_or(|r| parent["packages"][package].get("resolution") == Some(r))
}

// Retain the parent's evidence for unrelated releases when one artifact differs.
fn compatible_artifacts<'a>(doc: &Value, parent: &'a Value) -> Cow<'a, Value> {
    let mut view = Cow::Borrowed(parent);
    for section in ["packages", "snapshots"] {
        let Some(entries) = graph::section(parent, section) else {
            continue;
        };
        let compatible = |key: &str| same_artifact(doc, parent, pin::package_key(key));
        if entries.keys().any(|k| !compatible(k)) {
            view.to_mut()[section]
                .as_object_mut()
                .unwrap()
                .retain(|k, _| compatible(k));
        }
    }
    view
}
