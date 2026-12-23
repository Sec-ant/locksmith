//! Keep a complete branch record when the final merge splits its actual shared provider.
use super::super::{Dispute, ProviderChoice, collect_disputes, native_group::source_adoption};
use super::{RootUses, SharedRootEdits};
use crate::{
    DocumentKind, Lockfile, LockfileError, MergeContext, Value,
    model::graph,
    resolve::{
        WorkspaceProjects, adopted_paths, assembly::PeerSources, locked_subtree::resolved,
        required_peers::PeerChecks,
    },
};
use std::{cell::OnceCell, collections::HashMap};

fn binding<'a>(
    doc: &'a Value,
    key: &str,
    group: &str,
    alias: &str,
    scratch: &mut String,
) -> Option<&'a str> {
    resolved(
        doc,
        alias,
        doc["snapshots"][key][group][alias].as_str()?,
        scratch,
    )
}

impl SharedRootEdits {
    pub(in crate::resolve) fn start_merge_attempt(&mut self) -> &mut Self {
        // Only a completed attempt establishes requirements for subsequent retries.
        self.written.clear();
        self.merge_excluded
            .get_or_insert_with(Default::default)
            .clear();
        self
    }

    pub(in crate::resolve::workspace_peers) fn record_merge_choices(
        &mut self,
        edge: &Dispute<'_>,
        docs: [&Value; 3],
        choices: &[ProviderChoice],
    ) {
        let Some(excluded) = self.merge_excluded.as_mut() else {
            return;
        };
        let mut scratch = String::new();
        let slot = (edge.key.to_owned(), edge.group, edge.name.to_owned());
        let mut rejected = Vec::new();
        if !choices.is_empty() {
            for (i, raw) in edge.refs.iter().enumerate() {
                if let Some(key) = resolved(docs[i], edge.name, raw, &mut scratch)
                    && !choices.iter().any(|choice| {
                        resolved(
                            docs[choice.native.unwrap_or(2)],
                            edge.name,
                            &choice.reference,
                            &mut scratch,
                        ) == Some(key)
                    })
                {
                    rejected.push(key.to_owned());
                }
            }
        }
        if rejected.is_empty() {
            excluded.remove(&slot);
        } else {
            excluded.insert(slot, rejected);
        }
    }

    pub(in crate::resolve) fn merge_requirements(
        &mut self,
        inputs: [&Lockfile; 3],
        result: &Lockfile,
        sources: &HashMap<String, usize>,
        context: &MergeContext<'_>,
    ) -> Result<PeerSources, LockfileError> {
        let source = inputs.map(|l| l.project().expect("merge project"));
        let parents = [source[1], source[2]];
        let output = result.project().expect("assembled project");
        let docs = [parents[0], parents[1], output];
        let paths = OnceCell::new();
        // A merge has no single installed input. A vote for either branch must
        // also belong to the importer slots that actually adopted that branch.
        let mut proposed = Self {
            written: std::mem::take(&mut self.written),
            ..Default::default()
        };
        proposed.constrain_writes(docs, &paths);
        let adopted = [OnceCell::new(), OnceCell::new()];
        let mut scratch = String::new();
        // Assembly can borrow the flat reader directly from the preferred
        // branch. In that case reconciliation never needs to write its peer.
        for edge in collect_disputes(output, parents, &mut Default::default()) {
            let Some(origin) = sources.get(edge.key).and_then(|&side| source.get(side)) else {
                continue;
            };
            let mut selected = |doc| binding(doc, edge.key, edge.group, edge.name, &mut scratch);
            let [Some(left), Some(right), Some(chosen)] = docs.map(&mut selected) else {
                continue;
            };
            if left == right || selected(origin) != Some(chosen) {
                continue;
            }
            let providers = [left, right];
            let Some(current) = providers.iter().position(|key| *key == chosen) else {
                continue;
            };
            let side = 1 - current;
            let wanted = providers[side];
            let roots = adopted[side]
                .get_or_init(|| adopted_paths(parents[current], parents[side], output));
            if !roots.contains_key(edge.key) && !roots.contains_key(wanted) {
                continue;
            }
            let uses = paths.get_or_init(|| RootUses::new(docs));
            if uses.shared_from(edge.key, [left, right, wanted], side, roots)
                && !uses.shared(edge.key, [left, right, chosen])
            {
                proposed
                    .required
                    .entry((edge.key.into(), edge.group, edge.name.into()))
                    .or_insert_with(|| wanted.into());
            }
        }

        let owners = OnceCell::new();
        let mut scopes = [None, None];
        let projects = OnceCell::new();
        let mut checks = None;
        let mut needed = PeerSources::default();
        let mut closures = super::super::NativeClosureCache::default();
        // Only carry requirements whose actual importer paths adopted this
        // branch. A retained importer must witness both sides of the split.
        let adopted_slots = proposed.required.into_iter().filter_map(|(slot, wanted)| {
            let (key, group, alias) = &slot;
            let providers = parents.map(|doc| {
                binding(doc, key, group, alias, &mut scratch).expect("shared source peer")
            });
            let side = providers
                .iter()
                .position(|&provider| provider == wanted)
                .expect("a shared provider is recorded by a merge parent");
            let scope = scopes[side].get_or_insert_with(|| {
                source_adoption(
                    [result, inputs[side + 1], inputs[2 - side]],
                    owners.get_or_init(|| {
                        graph::ReverseOwners::with_selections(
                            output,
                            result.peer_selections(DocumentKind::Project),
                        )
                    }),
                )
            });
            let importers = scope(key, &|id, root| {
                paths.get_or_init(|| RootUses::new(docs)).shared_when(
                    key,
                    [providers[0], providers[1], &wanted],
                    Some(side),
                    |owner, reader_branch, supplier_branch| {
                        matches!(owner,super::Owner::Importer(importer) if importer==id)
                            && reader_branch[2] == root
                            && supplier_branch[side] != supplier_branch[1 - side]
                    },
                )
            })?;
            Some((slot, wanted, providers, side, importers))
        });
        let mut scratch = String::new();
        for (slot, wanted, providers, side, importers) in adopted_slots {
            let (key, group, alias) = &slot;
            let excluded = self
                .merge_excluded
                .as_ref()
                .and_then(|r| r.get(&slot))
                .is_some_and(|v| v.contains(&wanted));
            let companion = if excluded {
                let projects = projects.get_or_init(|| {
                    WorkspaceProjects::new(context.manifests.iter().map(|(id, m)| (id.as_str(), m)))
                });
                let Some(plan) = super::companions::Plan::from_source(
                    [result, inputs[side + 1], inputs[2 - side]],
                    (key, providers[1 - side], &wanted),
                    side,
                    &importers,
                    context,
                ) else {
                    continue;
                };
                let requirements = plan.check_requirements(
                    [output, parents[side]],
                    key,
                    context.configuration,
                    projects,
                );
                if requirements.is_err() || plan.has_external_owner(&importers) {
                    let previous = 1 - side;
                    if plan.retains_provider(
                        [result, inputs[previous + 1], inputs[0]],
                        paths.get_or_init(|| RootUses::new(docs)),
                        (
                            key,
                            alias,
                            [providers[0], providers[1], providers[previous]],
                            previous,
                        ),
                        &importers,
                    ) {
                        continue;
                    }
                }
                requirements?;
                Some(plan)
            } else {
                None
            };
            let checks = checks.get_or_insert_with(|| {
                let projects = projects.get_or_init(|| {
                    WorkspaceProjects::new(context.manifests.iter().map(|(id, m)| (id.as_str(), m)))
                });
                PeerChecks::new(output, output, context.configuration, projects)
            });
            // Selecting the other source replaces the complete reader record.
            // Its ordinary and peer children must preserve their own requirements.
            let record = &parents[side]["snapshots"][key];
            let available = graph::dep_edges(record).all(|(g, n, raw)| {
                if output["snapshots"][key][g][n] == *raw {
                    return true;
                }
                let raw = raw.as_str().expect("checked snapshot reference");
                resolved(parents[side], n, raw, &mut scratch).is_some_and(|provider| {
                    if resolved(output, n, raw, &mut scratch) != Some(provider) {
                        // A jointly selected importer can introduce its known peer context.
                        return companion
                            .as_ref()
                            .is_some_and(|plan| plan.supplies(provider));
                    }
                    if !closures.0[side].contains(provider) {
                        closures.certify_installed(output, parents, side, provider);
                    }
                    closures.0[side].contains(provider)
                })
            });
            if !available {
                if companion.is_some() {
                    return Err(crate::model::error::missing(
                        &["snapshots", key, group, alias],
                        "the shared importer assignment has no compatible complete provider closure",
                    ));
                }
                continue;
            }
            if excluded
                || checks.preserves_children(
                    key,
                    &output["snapshots"][key],
                    &parents[side]["snapshots"][key],
                )
            {
                needed
                    .require(key, alias, side)
                    .map_err(LockfileError::from)?;
                if let Some(plan) = companion {
                    self.companions
                        .remember(result, key, side, plan, inputs, &importers)?;
                }
                self.required.insert(slot, wanted);
            }
        }
        Ok(needed)
    }
}
