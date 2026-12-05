//! Rebind each importer's root pins in its workspace provider scope.
use std::collections::{BTreeMap, BTreeSet};

use serde_json::Map;

use super::{
    Resolver,
    requirements::{Scope, references},
};
use crate::{
    LockfileError, Value,
    model::{
        error::missing,
        graph,
        pin::{package_key, reference},
        schema::DEPENDENCY_GROUPS,
    },
    peer,
};

pub(super) fn installed_snapshots(
    roots: impl Iterator<Item = (String, String)>,
    snapshots: &Map<String, Value>,
    packages: &Map<String, Value>,
) -> BTreeSet<String> {
    let mut pending: Vec<_> = roots
        .filter(|(_, value)| !value.starts_with("link:"))
        .map(|(name, value)| graph::snapshot_key(&name, &value, Some(snapshots)))
        .collect();
    let mut seen = BTreeSet::new();
    while let Some(key) = pending.pop() {
        if !seen.insert(key.clone()) {
            continue;
        }
        let body = snapshots.get(&key).expect("assembled dependency snapshot");
        let own = packages[package_key(&key)].get("peerDependencies");
        for (_, name, value) in references(body) {
            if !value.starts_with("link:") && own.is_none_or(|peers| peers.get(name).is_none()) {
                pending.push(graph::snapshot_key(name, value, Some(snapshots)));
            }
        }
    }
    seen
}

pub(super) fn root_pins(record: &Value) -> Vec<(String, String)> {
    DEPENDENCY_GROUPS
        .into_iter()
        .flat_map(|group| {
            graph::section(record, group)
                .into_iter()
                .flatten()
                .map(|(name, dep)| {
                    (
                        name.clone(),
                        dep["version"].as_str().expect("selected root").to_owned(),
                    )
                })
        })
        .collect::<Vec<_>>()
}

impl<F: Fn(&str) -> Option<usize>> Resolver<'_, '_, '_, F> {
    pub(super) fn resolve_importers(
        &mut self,
        importers: &mut Map<String, Value>,
        original_roots: &BTreeMap<String, Vec<(String, String)>>,
        workspace_root_peers: bool,
    ) -> Result<(), LockfileError> {
        let mut ids: Vec<_> = importers.keys().cloned().collect();
        if let Some(pos) = ids.iter().position(|id| id == ".") {
            ids[..=pos].rotate_right(1);
        }
        for id in ids {
            if self.policy.optional_peer_scope != crate::OptionalPeerScope::Workspace {
                self.scope_id += 1;
                let root = (id != "." && workspace_root_peers).then(|| original_roots["."].clone());
                self.project = installed_snapshots(
                    original_roots[&id]
                        .iter()
                        .cloned()
                        .chain(root.into_iter().flatten()),
                    self.snapshots,
                    self.packages,
                );
            }
            let roots: Vec<_> = DEPENDENCY_GROUPS
                .into_iter()
                .flat_map(|group| {
                    graph::section(&importers[&id], group)
                        .into_iter()
                        .flatten()
                        .map(move |(name, dep)| {
                            (
                                group,
                                name.clone(),
                                dep["version"].as_str().expect("selected root").to_owned(),
                            )
                        })
                })
                .collect();
            let mut settled = false;
            for _ in 0..=roots.len() {
                let mut scope = Scope::new();
                for importer in [
                    (id != "." && workspace_root_peers).then_some("."),
                    Some(id.as_str()),
                ]
                .into_iter()
                .flatten()
                {
                    for group in DEPENDENCY_GROUPS {
                        for (name, dep) in graph::section(&importers[importer], group)
                            .into_iter()
                            .flatten()
                        {
                            scope.insert(
                                name.clone(),
                                peer::root_provider(
                                    importer,
                                    dep["version"].as_str().expect("selected root"),
                                ),
                            );
                        }
                    }
                }
                let scope = peer::canonical_providers(&scope);
                let scope = self.environments.overlay(
                    &self.environments.empty(),
                    scope
                        .iter()
                        .map(|(name, value)| (name.as_str(), value.as_str())),
                );
                let mut changed = false;
                for (group, name, initial) in &roots {
                    if initial.starts_with("link:") {
                        continue;
                    }
                    let key = graph::snapshot_key(name, initial, Some(self.snapshots));
                    let rebound = self.node(&key, &scope).map_err(|error| match error {
                        LockfileError::ResolutionRequired {
                            path,
                            message,
                            request,
                        } => LockfileError::ResolutionRequired {
                            request,
                            path: ["importers".into(), id.clone(), name.clone()]
                                .into_iter()
                                .chain(path)
                                .collect(),
                            message,
                        },
                        error => error,
                    })?;
                    let rebound = rebound.map_or(key.as_str(), |id| self.environments.text(id));
                    let next = Value::String(reference(name, rebound));
                    let previous = &mut importers[&id][*group][name]["version"];
                    changed |= *previous != next;
                    *previous = next;
                }
                if !changed {
                    settled = true;
                    break;
                }
            }
            if !settled {
                return Err(missing(
                    &["importers", &id],
                    "new peer identities do not reach a stable context",
                ));
            }
        }
        Ok(())
    }
}
