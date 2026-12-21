//! Select a reader and the importer-supplied peers it actually used in one branch.
mod external;
use super::SharedRootEdits;
use crate::{
    DocumentKind, Lockfile, LockfileError, MergeContext, Value,
    model::{error::missing, graph, pin, schema},
    peer,
    resolve::{
        WitnessUse, WorkspaceProjects, importer_witness,
        locked_subtree::{resolved, verified_subtree},
        peer_names,
        required_peers::{Adopter, PeerChecks},
    },
};
use std::collections::{BTreeMap, BTreeSet, HashSet};

struct Root {
    group: &'static str,
    alias: String,
    provider: String,
}

pub(super) struct Plan(BTreeMap<String, Vec<Root>>);

#[derive(Default)]
pub(super) struct Companions {
    // One installed importer supplies each peer-connected group.
    importers: BTreeMap<String, (usize, BTreeMap<String, Root>)>,
    readers: BTreeMap<String, usize>,
    previous: Option<Lockfile>,
}

impl SharedRootEdits {
    pub(in crate::resolve) fn has_companions(&self) -> bool {
        self.companions.previous.is_some()
    }

    /// A retry starts before the optional folds that selected the other
    /// importers' pins. Recover those pins if their full subtrees are present.
    pub(in crate::resolve) fn retain_other_importers(
        &self,
        result: &mut Lockfile,
        config: &crate::WorkspaceConfig,
    ) -> Result<(), LockfileError> {
        let Some(previous) = &self.companions.previous else {
            return Ok(());
        };
        let kind = DocumentKind::Project;
        let before = previous.project().expect("previous merge");
        let after = result.project().expect("assembled project");
        let mut staged = result.clone();
        let mut verified = HashSet::new();
        let mut changes = Vec::new();
        let mut scratch = String::new();
        for (id, importer) in graph::section(before, "importers").into_iter().flatten() {
            if self.companions.importers.contains_key(id) || importer == &after["importers"][id] {
                continue;
            }
            for (group, alias, raw) in
                graph::references(importer, kind, "importers", id, true, &mut Vec::new())
            {
                let current = &after["importers"][id][group][alias];
                if current["version"] != raw
                    && current["specifier"] == importer[group][alias]["specifier"]
                    && let Some(next) = current["version"].as_str()
                    && graph::matching_child_instances([before, after], alias, raw, next).is_some()
                    && let Some(key) = resolved(before, alias, raw, &mut scratch)
                {
                    if staged.project().expect("assembled project")["snapshots"]
                        .get(key)
                        .is_none()
                    {
                        let Some(complete) = restore_missing(&staged, previous, key) else {
                            continue;
                        };
                        staged = complete;
                    }
                    if resolved(
                        staged.project().expect("assembled project"),
                        alias,
                        raw,
                        &mut scratch,
                    ) == Some(key)
                        && verified_subtree(previous, &staged, key, &mut verified)
                    {
                        changes.push((id, group, alias, raw));
                    }
                }
            }
        }
        if !changes.is_empty() {
            let assembled = result.document_arc(kind).expect("assembled project");
            let doc = staged.document_mut(kind).expect("assembled project");
            for (id, group, alias, raw) in changes {
                doc["importers"][id][group][alias]["version"] = raw.into();
            }
            graph::prune_scoped(doc, kind, &assembled, Some(config))?;
            *result = staged;
        }
        Ok(())
    }

    pub(in crate::resolve) fn validate_companions(
        &self,
        result: &Lockfile,
        inputs: [&Lockfile; 3],
        context: &MergeContext<'_>,
    ) -> Result<(), LockfileError> {
        self.companions.validate(result, inputs, context)
    }
    pub(in crate::resolve) fn importer_side(&self, id: &str, name: &str) -> Option<usize> {
        let (side, roots) = self.companions.importers.get(id)?;
        roots.contains_key(name).then_some(side + 1)
    }
}

/// Add only missing records from the previously accepted graph. Existing
/// records and their raw alias targets keep their current meaning.
fn restore_missing(result: &Lockfile, previous: &Lockfile, root: &str) -> Option<Lockfile> {
    use super::super::{Records, RetainedReferences, install_closure, witnessed_closure};

    let kind = DocumentKind::Project;
    let output = result.project().expect("assembled project");
    let prior = previous.project().expect("accepted project");
    let mut snapshots = Records::new();
    let mut packages = Records::new();
    let mut checked = HashSet::new();
    let mut pending = vec![root.to_owned()];
    let mut scratch = String::new();
    while let Some(key) = pending.pop() {
        if checked.contains(&key) {
            continue;
        }
        // Both comparisons use the accepted graph, so an existing edge must
        // have the same concrete source in order to join these records.
        let (bodies, releases, visited) =
            witnessed_closure(output, [prior; 2], 0, &key, None, &|_, _, _| true)?;
        for key in visited.into_keys() {
            if checked.insert(key.clone()) {
                for (alias, role) in previous.project_peer_selection(&key).into_iter().flatten() {
                    if let graph::PeerBinding::Below(raw) = role
                        && let Some(child) = resolved(prior, alias, raw, &mut scratch)
                    {
                        pending.push(child.into());
                    }
                }
            }
        }
        snapshots.extend(bodies);
        packages.extend(releases);
    }
    let mut retained = RetainedReferences::from_graph(output);
    for (key, roles) in result.peer_selections(kind).into_iter().flatten() {
        if output["snapshots"].get(key).is_some() {
            for (alias, role) in roles {
                if let graph::PeerBinding::Below(raw) = role {
                    retained.add(alias, raw);
                }
            }
        }
    }
    if !retained.preserves_targets(output, &snapshots, None) {
        return None;
    }
    let mut staged = result.clone();
    staged.adopt_project_peers(previous, snapshots.keys());
    install_closure(
        staged.document_mut(kind).expect("assembled project"),
        snapshots,
        packages,
    );
    verified_subtree(previous, &staged, root, &mut HashSet::new()).then_some(staged)
}

fn root<'a>(
    doc: &'a Value,
    id: &str,
    group: &str,
    name: &str,
    scratch: &mut String,
) -> Option<&'a str> {
    resolved(
        doc,
        name,
        doc["importers"][id][group][name]["version"].as_str()?,
        scratch,
    )
}

impl Plan {
    pub(super) fn supplies(&self, key: &str) -> bool {
        self.0.values().flatten().any(|root| root.provider == key)
    }

    /// A different workspace vote can be reconsidered when the only differing
    /// providers are direct peers that the same importer supplied in both inputs.
    pub(super) fn from_source(
        locks: [&Lockfile; 3],
        (reader, current_provider, wanted): (&str, &str, &str),
        side: usize,
        owners: &BTreeSet<&str>,
        context: &MergeContext<'_>,
    ) -> Option<Self> {
        let [_, native, _] = locks;
        let docs = locks.map(|lock| lock.project().expect("merge project"));
        let [output, source, _] = docs;
        native
            .checked_graph(
                DocumentKind::Project,
                Some(context.configurations[side + 1]),
            )
            .ok()?;
        let mut scratch = String::new();
        let mut installed_owners = BTreeSet::new();
        graph::SourceOwnership::with_selections(
            source,
            native.peer_selections(DocumentKind::Project),
        )
        .visit(&BTreeSet::from([reader]), |_, id| {
            installed_owners.insert(id);
        });
        if &installed_owners != owners {
            return None;
        }
        let mut names = peer_names(source, reader);
        names.extend(peer_names(source, wanted));
        names.extend(peer_names(docs[2], current_provider));
        let mut plan = BTreeMap::<String, Vec<Root>>::new();
        for &id in owners {
            let [before, after] = [
                (output, context.configuration),
                (source, context.configurations[side + 1]),
            ]
            .map(|(doc, cfg)| {
                peer::peer_provider_subset(
                    &doc["importers"],
                    id,
                    cfg.resolution.workspace_root_peers,
                    &names,
                )
            });
            for name in &names {
                if before.get(name) == after.get(name) {
                    continue;
                }
                let root_group = schema::DEPENDENCY_GROUPS
                    .into_iter()
                    .find(|g| source["importers"][id][g].get(name).is_some())?;
                let [Some(current), Some(next), Some(old)] =
                    docs.map(|doc| root(doc, id, root_group, name, &mut scratch))
                else {
                    return None;
                };
                if current != old
                    || next == current
                    || output["importers"][id][root_group][name]["specifier"]
                        != source["importers"][id][root_group][name]["specifier"]
                {
                    return None;
                }
                let shared = [[reader; 3], [current_provider, wanted, current_provider]]
                    .into_iter()
                    .any(|users| {
                        [0, 1, 2].into_iter().all(|i| {
                            let doc = docs[i];
                            let user = users[i];
                            graph::declares_peer(
                                doc,
                                &doc["packages"][pin::package_key(user)],
                                name,
                            ) && graph::dependency(&doc["snapshots"][user], name)
                                .and_then(|(_, raw)| resolved(doc, name, raw, &mut scratch))
                                == Some([current, next, old][i])
                        })
                    });
                if !shared {
                    return None;
                }
                importer_witness(
                    (output, current),
                    [Some((side, source))],
                    id,
                    name,
                    WitnessUse::AdoptSnapshot,
                    |_, key| (key == next).then_some(()),
                )
                .ok()??;
                plan.entry(id.into()).or_default().push(Root {
                    alias: name.clone(),
                    group: root_group,
                    provider: next.into(),
                });
            }
        }
        (!plan.is_empty()).then_some(Self(plan))
    }

    pub(super) fn has_external_owner(&self, owners: &BTreeSet<&str>) -> bool {
        owners.iter().any(|id| !self.0.contains_key(*id))
    }

    /// The installed importer can already supply the reader's exact provider.
    /// An indirect supplier also needs a one-sided edit to its own pin that
    /// the alternative would undo. Every retained companion keeps its native
    /// subtree, including the provider's concrete v13 bindings.
    pub(super) fn retains_provider(
        &self,
        [result, previous, ancestor]: [&Lockfile; 3],
        paths: &super::RootUses<'_>,
        (reader, peer, providers, side): (&str, &str, [&str; 3], usize),
        owners: &BTreeSet<&str>,
    ) -> bool {
        let output = result.project().expect("merge project");
        let prior = previous.project().expect("merge parent");
        let base = ancestor.project().expect("merge base");
        let release = pin::package_key(reader);
        if !graph::same_snapshot(&output["snapshots"][reader], &prior["snapshots"][reader])
            || !graph::same_package(&output["packages"][release], &prior["packages"][release])
            || !previous.same_project_peers(result, reader)
        {
            return false;
        }
        let readers = paths.branches_avoiding([reader; 3], providers, None);
        let suppliers = paths.branches_avoiding(providers, [reader; 3], Some(side));
        let mut verified = HashSet::new();
        let mut scratch = String::new();
        if self.has_external_owner(owners) {
            // The new record would also change an importer outside this plan.
            // Its original complete reader and every enclosing scope must agree.
            let selected = providers[2];
            if !verified_subtree(result, previous, reader, &mut verified)
                || ![result, previous].into_iter().all(|lock| {
                    graph::ReverseOwners::with_selections(
                        lock.project().expect("merge project"),
                        lock.peer_selections(DocumentKind::Project),
                    )
                    .agreed_provider(reader, peer, pin::package_key(selected))
                        == Some(selected)
                })
            {
                return false;
            }
        }
        owners.iter().all(|&id| {
            let owner = super::Owner::Importer(id);
            let Some(readers) = readers.get(&owner) else {
                return false;
            };
            let Some(changes) = self.0.get(id) else {
                return true;
            };
            let Some(suppliers) = suppliers.get(&owner) else {
                return false;
            };
            let mut supplied = false;
            let witnessed = changes.iter().all(|change| {
                let key = root(output, id, change.group, &change.alias, &mut scratch)
                    .expect("witnessed importer pin");
                let entry = &output["importers"][id][change.group][&change.alias];
                let base_entry = &base["importers"][id][change.group][&change.alias];
                let reverts_pin = base_entry["specifier"] == entry["specifier"]
                    && root(base, id, change.group, &change.alias, &mut scratch)
                        == Some(&change.provider);
                supplied |= (key == providers[2] || reverts_pin)
                    && suppliers.iter().any(|s| s[2] == key)
                    && readers.iter().any(|r| r[2] != key);
                verified_subtree(result, previous, key, &mut verified)
            });
            supplied && witnessed
        })
    }

    pub(super) fn check_requirements(
        &self,
        [previous, source]: [&Value; 2],
        reader: &str,
        config: &crate::WorkspaceConfig,
        projects: &WorkspaceProjects<'_>,
    ) -> Result<(), LockfileError> {
        let mut checks = PeerChecks::new(previous, source, config, projects);
        let mut scratch = String::new();
        for (id, roots) in &self.0 {
            for change in roots {
                let current = root(previous, id, change.group, &change.alias, &mut scratch)
                    .expect("witnessed importer pin");
                if !checks.preserves(current, &change.provider, Adopter::Importer(id)) {
                    return Err(missing(
                        &["importers", id, change.group, &change.alias],
                        "the joint importer assignment would introduce an unmet peer in the provider",
                    ));
                }
            }
        }
        if !checks.preserves_children(
            reader,
            &previous["snapshots"][reader],
            &source["snapshots"][reader],
        ) {
            return Err(missing(
                &["snapshots", reader],
                "the joint importer assignment would introduce an unmet peer in the reader's children",
            ));
        }
        Ok(())
    }
}

impl Companions {
    pub(super) fn remember(
        &mut self,
        previous: &Lockfile,
        reader: &str,
        side: usize,
        plan: Plan,
        inputs: [&Lockfile; 3],
        owners: &BTreeSet<&str>,
    ) -> Result<(), LockfileError> {
        for (id, roots) in &plan.0 {
            if let Some((prior, seen)) = self.importers.get(id)
                && (*prior != side
                    || roots.iter().any(|root| {
                        seen.get(&root.alias)
                            .is_some_and(|a| a.group != root.group || a.provider != root.provider)
                    }))
            {
                return Err(missing(
                    &["importers", id],
                    "the shared readers require incompatible source assignments in this importer",
                ));
            }
        }
        if self.readers.get(reader).is_some_and(|&prior| prior != side) {
            return Err(missing(
                &["snapshots", reader],
                "the shared reader requires incompatible complete source records",
            ));
        }
        let retained = self.previous.get_or_insert_with(|| previous.clone());
        if let Some(expected) = plan.external_projection(
            [retained, inputs[side + 1], inputs[2 - side], inputs[0]],
            reader,
            owners,
        ) {
            *retained = expected;
        }
        self.readers.insert(reader.into(), side);
        for (id, roots) in plan.0 {
            self.importers
                .entry(id)
                .or_insert_with(|| (side, BTreeMap::new()))
                .1
                .extend(roots.into_iter().map(|r| (r.alias.clone(), r)));
        }
        Ok(())
    }

    fn validate(
        &self,
        result: &Lockfile,
        inputs: [&Lockfile; 3],
        context: &MergeContext<'_>,
    ) -> Result<(), LockfileError> {
        let Some(previous) = &self.previous else {
            return Ok(());
        };
        let before = previous.project().expect("previous merge");
        let after = result.project().expect("merged project");
        let projects =
            WorkspaceProjects::new(context.manifests.iter().map(|(id, m)| (id.as_str(), m)));
        let mut checks = PeerChecks::new(before, after, context.configuration, &projects);
        let mut old_subtrees = HashSet::new();
        let mut source_subtrees = [HashSet::new(), HashSet::new()];
        let mut scratch = String::new();
        for (id, importer) in graph::section(before, "importers").into_iter().flatten() {
            let affected = self.importers.get(id);
            if let Some((side, changed)) = affected {
                for pin in changed.values() {
                    if root(after, id, pin.group, &pin.alias, &mut scratch) != Some(&pin.provider)
                        || !verified_subtree(
                            inputs[side + 1],
                            result,
                            &pin.provider,
                            &mut source_subtrees[*side],
                        )
                    {
                        return Err(missing(
                            &["importers", id, pin.group, &pin.alias],
                            "the merger did not retain the importer's complete recorded provider",
                        ));
                    }
                }
            } else if &after["importers"][id] != importer {
                return Err(missing(
                    &["importers", id],
                    "reselecting a shared reader would change another importer",
                ));
            }
            for group in schema::DEPENDENCY_GROUPS {
                for (alias, entry) in graph::section(importer, group).into_iter().flatten() {
                    let new = &after["importers"][id][group][alias];
                    let accepted = match (
                        entry["version"]
                            .as_str()
                            .and_then(|v| resolved(before, alias, v, &mut scratch)),
                        new["version"]
                            .as_str()
                            .and_then(|v| resolved(after, alias, v, &mut scratch)),
                    ) {
                        (Some(old), Some(next)) => match affected {
                            Some((side, _)) => {
                                (old == next
                                    || (pin::package_key(old) == pin::package_key(next)
                                        && root(
                                            inputs[side + 1].project().expect("merge parent"),
                                            id,
                                            group,
                                            alias,
                                            &mut scratch,
                                        ) == Some(next)))
                                    && checks.preserves(old, next, Adopter::Importer(id))
                            }
                            None => {
                                old == next
                                    && verified_subtree(previous, result, old, &mut old_subtrees)
                            }
                        },
                        _ => entry == new,
                    };
                    if !accepted {
                        return Err(missing(
                            &["importers", id, group, alias],
                            "the shared importer selection would change an independent instance or introduce an unmet peer",
                        ));
                    }
                }
            }
        }
        for (key, side) in &self.readers {
            let native = inputs[side + 1];
            if !graph::same_snapshot(
                &native.project().expect("merge parent")["snapshots"][key],
                &after["snapshots"][key],
            ) || !native.same_project_peers(result, key)
            {
                return Err(missing(
                    &["snapshots", key],
                    "the shared reader requires one complete recorded peer assignment",
                ));
            }
        }
        Ok(())
    }
}
