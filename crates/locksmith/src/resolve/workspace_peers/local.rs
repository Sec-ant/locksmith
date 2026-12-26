//! Keep a flattened consumer on the concrete peer supplied by its final parent.
use super::{ProviderChoice, collect_disputes, record_graph_state};
use crate::resolve::locked_subtree::resolved;
use crate::resolve::{
    WorkspaceProjects,
    required_peers::{Adopter, PeerChecks},
};
use crate::{
    DocumentKind, Lockfile, LockfileError, Value, WorkspaceConfig,
    model::{graph, pin},
};
use std::collections::{BTreeSet, HashSet};

/// Find the concrete ordinary provider shared by the consumer's reachable
/// enclosing scopes. An intervening consumer forwards a peer only when its
/// lock record says so. Independent or conflicting local assignments supply
/// no common witness for a flattened consumer.
pub(super) fn sibling<'a>(
    doc: &'a Value,
    parents: &graph::ReverseOwners<'a>,
    consumer: &str,
    name: &str,
    mut observe: impl FnMut(&'a str),
) -> Option<&'a str> {
    let mut pending = vec![consumer];
    let mut seen = HashSet::new();
    let mut selected = None;
    let mut scratch = String::new();
    while let Some(child) = pending.pop() {
        if !seen.insert(child) {
            continue;
        }
        for parent in parents.parents_of(child) {
            let body = &doc["snapshots"][parent];
            if let Some((_, raw)) = graph::dependency(body, name) {
                if graph::declares_peer(doc, &doc["packages"][pin::package_key(parent)], name) {
                    continue;
                }
                let provider = resolved(doc, name, raw, &mut scratch)?;
                observe(parent);
                if *selected.get_or_insert(provider) != provider {
                    return None;
                }
            } else if graph::transitive(body).any(|peer| peer == name) {
                pending.push(parent);
            }
        }
    }
    selected
}

pub(crate) fn preserve_local_providers(
    result: &mut Lockfile,
    sources: [&Lockfile; 2],
    config: Option<&WorkspaceConfig>,
    projects: &WorkspaceProjects<'_>,
    no_orphans: bool,
    hook: Option<&crate::resolve::published::HookWitness<'_>>,
    merge_configs: Option<[&WorkspaceConfig; 2]>,
) -> Result<bool, LockfileError> {
    let inputs = sources.map(|src| src.project().expect("source project"));
    let kind = DocumentKind::Project;
    let default_config = WorkspaceConfig {
        pnpm_version: result.recorded_pnpm_version(),
        ..Default::default()
    };
    let mut seen = BTreeSet::new();
    let source_parents = std::cell::OnceCell::new();
    loop {
        let doc = result.project().expect("assembled project");
        if inputs.iter().any(|source| std::ptr::eq(doc, *source)) {
            return Ok(!seen.is_empty());
        }
        let conflicts = collect_disputes(doc, inputs, &mut BTreeSet::new());
        if conflicts.is_empty() {
            return Ok(!seen.is_empty());
        }
        // A sibling witness requires a snapshot supplying the disputed
        // dependency as an ordinary edge. Importer pins alone cannot do it.
        let names: HashSet<_> = conflicts.iter().map(|peer| peer.name).collect();
        if !graph::section(doc, "snapshots")
            .into_iter()
            .flatten()
            .any(|(key, body)| {
                graph::dep_edges(body).any(|(_, name, _)| {
                    names.contains(name.as_str())
                        && !graph::declares_peer(doc, &doc["packages"][pin::package_key(key)], name)
                })
            })
        {
            return Ok(!seen.is_empty());
        }
        let parents = graph::ReverseOwners::through(doc, |_, _| true);
        let mut edits = Vec::new();
        let mut scratch = String::new();
        let mut checks = None;
        let mut owners = BTreeSet::new();
        let mut incomparable = BTreeSet::new();
        for peer in &conflicts {
            let current = doc["snapshots"][peer.key][peer.group][peer.name]
                .as_str()
                .expect("disputed edge");
            owners.clear();
            let Some(wanted) = sibling(doc, &parents, peer.key, peer.name, |p| {
                owners.insert(p);
            }) else {
                continue;
            };
            let previous = resolved(doc, peer.name, current, &mut scratch)
                .expect("reachable disputed edge in the assembled graph");
            if previous == wanted {
                continue;
            }
            let source_parents = source_parents
                .get_or_init(|| inputs.map(|d| graph::ReverseOwners::through(d, |_, _| true)));
            // Both installations must actually bind this consumer to the
            // ordinary provider. Merely finding the same release at a parent
            // in one source cannot rule out independent peer instances.
            let native = std::array::from_fn::<_, 2, _>(|side| {
                resolved(inputs[side], peer.name, peer.refs[side], &mut scratch)
            });
            let ordinary = [0, 1].into_iter().all(|side| {
                native[side].is_some()
                    && native[side]
                        == sibling(
                            inputs[side],
                            &source_parents[side],
                            peer.key,
                            peer.name,
                            |_| {},
                        )
            });
            // A provider can also come from the owning workspace in one
            // source. Use that witness only when every live path in all three
            // graphs agrees on the nearest concrete instance.
            let release = pin::package_key(wanted);
            if !ordinary
                && (parents.agreed_provider(peer.key, peer.name, release) != Some(wanted)
                    || ![0, 1].into_iter().all(|side| {
                        native[side].is_some()
                            && native[side]
                                == source_parents[side]
                                    .agreed_provider(peer.key, peer.name, release)
                    }))
            {
                continue;
            }
            let Some(side) = native.iter().position(|k| *k == Some(wanted)) else {
                continue;
            };
            let reference = peer.refs[side];
            if peer
                .provider(inputs, doc, &ProviderChoice::new(reference, Some(side)))
                .as_deref()
                != Some(wanted)
                || hook.is_some_and(|w| {
                    w.installed["snapshots"][peer.key][peer.group][peer.name] != reference
                })
            {
                continue;
            }
            // A provider already live elsewhere may still introduce an unmet
            // peer in the subtree newly exposed to this particular consumer.
            let checks = checks.get_or_insert_with(|| {
                PeerChecks::new(doc, doc, config.unwrap_or(&default_config), projects)
            });
            if !checks.preserves(previous, wanted, Adopter::Parent(peer.key)) {
                if let Some(side) = native.iter().position(|k| *k == Some(previous))
                    && let Some(restored) = super::ordinary_group::restore(
                        [result, sources[side]],
                        (&owners, &parents),
                        peer.name,
                        [wanted, previous],
                        checks,
                        hook,
                    )?
                {
                    // Commit the complete parent group before planning edits
                    // to any of its consumer records on the next pass.
                    edits = restored;
                    break;
                }
                if merge_configs.is_some_and(|configs| Some(configs[side]) == config)
                    && !checks.preserves(wanted, previous, Adopter::Parent(peer.key))
                {
                    incomparable.insert((side, owners.clone()));
                }
                continue;
            }
            edits.push((
                peer.key.to_owned(),
                peer.group,
                peer.name.to_owned(),
                reference.to_owned(),
            ));
        }
        // If either binding introduces an unmet requirement, the workspace
        // that actually supplied every adopter may still witness the original
        // group. Compare it after all of its consumer records have been restored.
        if edits.is_empty() {
            for (side, owners) in incomparable {
                if let Some(group) = super::native_group::restore(
                    [result, sources[side], sources[1 - side]],
                    (&owners, &parents),
                    &conflicts,
                    side,
                    config.expect("merge configuration"),
                    projects,
                ) {
                    edits = group;
                    break;
                }
            }
        }
        if edits.is_empty() {
            return Ok(!seen.is_empty());
        }
        record_graph_state(&mut seen, doc)?;
        let prior = result.clone();
        let output = result.document_mut(kind).expect("assembled project");
        for (key, group, name, reference) in edits {
            output["snapshots"][key][group][name] = reference.into();
        }
        if no_orphans {
            graph::prune_orphans(output, kind, config)?;
        } else {
            graph::prune_scoped(
                output,
                kind,
                prior.project().expect("prior project"),
                config,
            )?;
        }
        result.reconcile_forwarded_peers(sources);
    }
}
