//! Obtain individual missing records from compatible parents or a resolved graph.
use super::ParentSlots;
use crate::{
    DocumentKind, Lockfile, LockfileError, MergeContext, MergeTarget, Value, WorkspaceConfig,
    model::error::missing, model::graph, model::manifest, model::patch, model::pin, model::schema,
    resolve,
};
use std::{
    borrow::Cow,
    cell::OnceCell,
    collections::{HashMap, HashSet},
};

// Snapshot bytes and peer bindings form one record, whether the donor
// was a single compatible parent or a contextual resolution.
pub(super) fn record_peers<'a>(
    lock: &'a Lockfile,
    doc: &Value,
    section: &str,
    key: &str,
) -> Option<&'a graph::InstancePeers> {
    if section == "snapshots" && schema::is_v13(doc) {
        lock.peer_selections(DocumentKind::Project)
            .and_then(|table| table.get(key))
    } else {
        None
    }
}

enum ParentRecord {
    Absent,
    Incompatible,
    Agreed(RestoredRecord),
}

pub(super) struct RestoredRecord {
    pub(super) value: Value,
    pub(super) peers: Option<graph::InstancePeers>,
}

impl RestoredRecord {
    pub(super) fn install(
        self,
        doc: &mut Value,
        section: &str,
        key: &str,
        restored: &mut graph::PeerSelections,
    ) {
        doc[section][key] = self.value;
        if let Some(peers) = self.peers {
            restored.insert(key.to_owned(), peers);
        }
    }
}

pub(super) struct Evidence<'a> {
    pub(super) lock: &'a Lockfile,
    pub(super) context: &'a ParentSlots<'a>,
    // A pin is meaningful in its source graph. Remember only the identities
    // that are still missing from the destination. The graph walk verifies
    // the package before recovering the corresponding snapshot and bindings.
    roots: HashMap<String, HashMap<String, pin::SnapshotKey<String>>>,
    directories: resolve::directories::Inputs<'a>,
    rules: OnceCell<manifest::Overrides<'a>>,
    snapshot_releases: OnceCell<Vec<(&'a Value, HashSet<&'a str>)>>,
}

impl<'a> Evidence<'a> {
    pub(super) fn new(
        lock: &'a Lockfile,
        context: &'a ParentSlots<'a>,
        directories: resolve::directories::Inputs<'a>,
    ) -> Self {
        Self {
            lock,
            context,
            roots: HashMap::new(),
            directories,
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
        Ok(self
            .resolved_lock(doc, cache)?
            .project()
            .expect("resolved project"))
    }

    pub(super) fn can_resolve(&self) -> bool {
        !self.context.parents.iter().skip(2).any(Option::is_some)
    }

    pub(super) fn resolved_lock<'r>(
        &self,
        doc: &Value,
        cache: &'r mut Option<Lockfile>,
    ) -> Result<&'r Lockfile, LockfileError> {
        if !self.can_resolve() {
            return Err(missing(
                &["parents"],
                "resolving this dependency requires a two-parent merge",
            ));
        }
        if cache.is_none() {
            // Resolve against complete source records. A surviving snapshot
            // can otherwise win selection on the damaged side and hide its
            // own package metadata from an agreeing parent.
            let input = self.with_parent_packages(doc);
            let doc = input.as_ref();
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
                Some([&base_view, doc, &other_view]),
                &context,
                self.directories,
            )?);
        }
        Ok(cache.as_ref().expect("resolved lockfile"))
    }

    pub(super) fn select_root(
        &mut self,
        source: &Value,
        name: &str,
        reference: &str,
    ) -> Result<(), LockfileError> {
        let Some(locator) = pin::SnapshotLocator::from_raw(reference) else {
            return Ok(());
        };
        let mut scratch = String::new();
        let Some((key, _)) = schema::resolve_snapshot_record(
            name,
            locator,
            graph::section(source, "snapshots"),
            &mut scratch,
        ) else {
            return Err(missing(
                &["snapshots", &scratch],
                "missing resolved snapshot",
            ));
        };
        let current = self.lock.project().expect("parsed project");
        if let Some((existing, _)) = schema::resolve_snapshot_record(
            name,
            locator,
            graph::section(current, "snapshots"),
            &mut scratch,
        ) {
            if existing != key {
                return Err(missing(
                    &["snapshots", &scratch],
                    "conflicting snapshot identities",
                ));
            }
        } else {
            self.roots
                .entry(name.to_owned())
                .or_default()
                .insert(reference.to_owned(), key.to_owned());
        }
        Ok(())
    }

    pub(super) fn selected_root(
        &self,
        name: &str,
        reference: &str,
    ) -> Option<&pin::SnapshotKey<String>> {
        self.roots.get(name)?.get(reference)
    }

    // A selection view never installs records in the result. Unreachable
    // damage must neither change the output nor abort repair. The reachable
    // walk checks agreement again, including any v13 peer bindings.
    fn supply(
        &self,
        view: &mut Cow<'_, Value>,
        section: &str,
        key: &str,
    ) -> Result<(), LockfileError> {
        if view[section].get(key).is_none()
            && let ParentRecord::Agreed(record) = self.parent_record(view, section, key)?
        {
            view.to_mut()[section][key] = record.value;
        }
        Ok(())
    }

    /// A recorded file needs both records to attest its path. Consult all
    /// agreeing parents before asking a contextual merge to choose a new pin.
    pub(super) fn supply_file(
        &mut self,
        view: &mut Cow<'_, Value>,
        name: &str,
        reference: &str,
    ) -> Result<(), LockfileError> {
        let current = self.lock.project().expect("parsed project");
        let key = graph::snapshot_key(name, reference, graph::section(current, "snapshots"));
        if current["snapshots"].get(&key).is_some() {
            return self.supply(view, "packages", pin::package_key(&key));
        }
        // Only a bare file locator needs the importer's name. A qualified
        // file already carries its package name, even if another parent has
        // an unrelated record with the alias prepended.
        let key = if reference.starts_with("file:") {
            &key
        } else {
            reference
        };
        self.supply(view, "packages", pin::package_key(key))?;
        self.supply(view, "snapshots", key)?;
        if view["snapshots"].get(key).is_some() {
            self.select_root(view, name, reference)?;
        }
        Ok(())
    }

    fn with_parent_packages<'d>(&self, doc: &'d Value) -> Cow<'d, Value> {
        let mut view = Cow::Borrowed(doc);
        if self.context.parents.iter().any(Option::is_some) {
            for key in graph::section(doc, "snapshots")
                .into_iter()
                .flatten()
                .map(|(k, _)| pin::package_key(k))
            {
                // The contextual scan includes orphans. Only a reachable
                // record can make a disagreement fatal.
                let _ = self.supply(&mut view, "packages", key);
            }
        }
        view
    }

    // Return a record that can be restored independently, deferring records
    // which need the workspace's peer bindings to a single contextual solve.
    pub(super) fn record(
        &self,
        doc: &Value,
        section: &str,
        key: &str,
    ) -> Result<Option<RestoredRecord>, LockfileError> {
        let parent = self.parent_record(doc, section, key)?;
        if let ParentRecord::Agreed(record) = parent {
            return Ok(Some(record));
        }
        let package = pin::package_key(key);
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
            )
            .map(|record| record.map(|value| RestoredRecord { value, peers: None }));
        }
        // A sibling instance can witness the release's dependencies. Contextual
        // resolution must still reconstruct this exact peer/patch identity.
        if section == "snapshots" && key != package && self.can_rebind(doc, package) {
            return Ok(None);
        }
        if matches!(parent, ParentRecord::Absent)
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

    fn parent_record(
        &self,
        doc: &Value,
        section: &str,
        key: &str,
    ) -> Result<ParentRecord, LockfileError> {
        let package = pin::package_key(key);
        let mut agreed = None;
        let mut fallback = ParentRecord::Absent;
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
            if config.resolution != self.context.configuration.resolution
                || config.override_tie_break != self.context.configuration.override_tie_break
                || !manifest::same_overrides(doc, parent)
                || !patch::records_match(doc, schema::rule_map(parent, "patchedDependencies"))
            {
                fallback = ParentRecord::Incompatible;
                continue;
            }
            let peers = record_peers(lock, doc, section, key);
            if agreed.is_some_and(|first| first != (record, peers)) {
                return Err(missing(
                    &[section, key],
                    "parents disagree on the missing record",
                ));
            }
            agreed = Some((record, peers));
        }
        Ok(match agreed {
            Some((value, peers)) => ParentRecord::Agreed(RestoredRecord {
                value: value.clone(),
                peers: peers.cloned(),
            }),
            None => fallback,
        })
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_bootstrap_record_cannot_witness_a_project_snapshot() {
        let key = "pnpm@12.31.0";
        let bootstrap = Lockfile::parse(&json!({
            "lockfileVersion":"9.0",
            "importers":{".":{"packageManagerDependencies":{"pnpm":{"specifier":"12.31.0","version":"12.31.0"}}}},
            "packages":{key:{"resolution":{}}},"snapshots":{key:{}}
        }).to_string()).unwrap();
        let project = Lockfile::parse("lockfileVersion: '9.0'\nimporters: {.: {}}\n").unwrap();
        let config = WorkspaceConfig::default();
        let context = ParentSlots {
            manifests: &Default::default(),
            configuration: &config,
            patches: &Default::default(),
            parents: &[Some((&bootstrap, &config))],
            registry: None,
            no_orphans: false,
        };
        let evidence = Evidence::new(&project, &context, Default::default());
        assert!(matches!(
            evidence
                .parent_record(project.project().unwrap(), "snapshots", key)
                .unwrap(),
            ParentRecord::Absent
        ));
    }

    #[test]
    fn a_recovered_root_must_keep_its_snapshot_spelling() {
        let full = "lib@file:lib";
        let named = "alias@lib@file:lib";
        let mut doc = json!({"lockfileVersion":"9.0","importers":{".":{}},
            "snapshots":{named:{}, full:{}}});
        let lock = Lockfile::parse(&doc.to_string()).unwrap();
        let context = ParentSlots {
            manifests: &Default::default(),
            configuration: &Default::default(),
            patches: &Default::default(),
            parents: &[],
            registry: None,
            no_orphans: false,
        };
        let mut evidence = Evidence::new(&lock, &context, Default::default());
        evidence.select_root(&doc, "alias", full).unwrap();
        doc["snapshots"].as_object_mut().unwrap().remove(named);
        // The donor's full reference would silently resolve to the named record.
        assert!(evidence.select_root(&doc, "alias", full).is_err());
        doc["snapshots"].as_object_mut().unwrap().remove(full);
        assert!(evidence.select_root(&doc, "alias", full).is_err());
        assert!(evidence.selected_root("alias", full).is_none());
    }
}
