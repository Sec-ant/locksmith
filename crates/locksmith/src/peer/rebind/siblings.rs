use std::collections::{BTreeMap, BTreeSet};

use super::RebindStage;
use crate::peer::{
    Merger, bindings::Bindings, canonical_binding, canonical_providers, providers::sibling_binding,
};
use crate::{
    Value,
    model::{graph, patch::hash_in_key, pin, schema},
};

pub(super) type Targets<'a> = BTreeMap<(&'static str, &'a str), BTreeMap<&'a str, String>>;

pub(super) struct Sibling<'a> {
    slot: (&'static str, &'a str),
    peer: &'a str,
    original: String,
    parent: bool,
}

fn children(
    body: &Value,
) -> impl Iterator<Item = (&'static str, &String, pin::SnapshotLocator<'_>)> {
    graph::dep_edges(body).filter_map(|(group, name, value)| {
        let pin = pin::SnapshotReference::from_record(value)?.snapshot()?;
        Some((group, name, pin))
    })
}

pub(super) fn targets<'a>(relations: &[Sibling<'a>], body: &Value, parent: &str) -> Targets<'a> {
    let mut targets = Targets::new();
    for relation in relations {
        let next = if relation.parent {
            Some(pin::reference(relation.peer, parent))
        } else {
            sibling_binding(body, relation.peer, Some(relation.slot)).map(|(raw, _)| raw)
        };
        if let Some(next) = next
            && canonical_binding(relation.peer, &next)
                != canonical_binding(relation.peer, &relation.original)
        {
            targets
                .entry(relation.slot)
                .or_default()
                .insert(relation.peer, next);
        }
    }
    targets
}

impl<'a> Merger<'a> {
    fn shortened_provider(
        &self,
        side: usize,
        key: &str,
        peer: &str,
        raw: &str,
    ) -> Option<pin::SnapshotKey<String>> {
        let (actual, version) = canonical_binding(peer, raw);
        let doc = self.documents[side].expect("source of a peer-cycle edge");
        let locator = pin::SnapshotLocator::from_raw(raw)?;
        (version.contains('(')
            && super::context(key)?.get(actual).copied() == Some(pin::package_key(version)))
        .then(|| schema::typed_snapshot_key(peer, locator, graph::section(doc, "snapshots")))
    }

    pub(super) fn sibling_relations(&self, side: usize, parent: &str) -> Vec<Sibling<'a>> {
        let doc = self.documents[side].expect("retained peer source");
        let original = &doc["snapshots"][parent];
        let snapshots = graph::section(doc, "snapshots");
        let direct = self.source_peer_edges(side, parent);
        let parent_name = pin::package_parts(pin::package_key(parent)).map(|(name, _)| name);
        let aliases: BTreeSet<_> = graph::dep_edges(original)
            .filter_map(|(_, name, pin)| {
                let actual = canonical_binding(name, pin.as_str()?).0;
                (actual != name).then_some(actual)
            })
            .collect();
        let mut relations = Vec::new();
        for (group, name, old) in children(original) {
            if direct(name) {
                continue;
            }
            let key = schema::typed_snapshot_key(name, old, snapshots);
            let child = &doc["snapshots"][key.as_str()];
            let is_peer = self.source_peer_edges(side, key.as_str());
            let slot = (group, name.as_str());
            let mut encoded = None;
            let supplied = |peer: &str| {
                if let Some((group, raw)) = graph::dependency(original, peer)
                    && (group, peer) != slot
                {
                    return Some((raw.to_owned(), false));
                }
                if aliases.contains(peer)
                    && let Some((raw, _)) = sibling_binding(original, peer, Some(slot))
                {
                    return Some((raw, false));
                }
                (parent_name == Some(peer)).then(|| (pin::reference(peer, parent), true))
            };
            for (_, peer, raw) in graph::dep_edges(child) {
                if is_peer(peer)
                    && let Some(raw) = raw.as_str()
                    && let Some((binding, parent)) = supplied(peer)
                    && canonical_binding(peer, &binding) == canonical_binding(peer, raw)
                    && (!parent
                        || encoded
                            .get_or_insert_with(|| super::context(key.as_str()))
                            .as_ref()
                            .and_then(|tokens| tokens.get(peer.as_str()))
                            .copied()
                            == Some(binding.as_str()))
                {
                    relations.push(Sibling {
                        slot,
                        peer,
                        original: binding,
                        parent,
                    });
                }
            }
            // A forwarded peer can be named by its npm alias target in the key.
            // Require the complete nested reference that the parent actually supplies.
            let mut cycle = None;
            for peer in graph::transitive(child) {
                if let Some((binding, parent)) = supplied(peer) {
                    let (actual, raw) = canonical_binding(peer, &binding);
                    if raw.contains('(')
                        && encoded
                            .get_or_insert_with(|| super::context(key.as_str()))
                            .as_ref()
                            .and_then(|tokens| tokens.get(actual))
                            .copied()
                            == Some(raw)
                        && *cycle.get_or_insert_with(|| {
                            graph::dep_edges(child).any(|(_, name, v)| {
                                let Some(raw) = v.as_str().filter(|_| is_peer(name)) else {
                                    return false;
                                };
                                self.shortened_provider(side, key.as_str(), name, raw)
                                    .is_some_and(|target| {
                                        let cycles = &self.binding_graphs[side].cycles;
                                        cycles.binding(doc, key.as_str(), name, target.as_str())
                                            || (cycles.name(doc, name)
                                                && supplied(name).is_some_and(|(local, _)| {
                                                    canonical_binding(name, &local)
                                                        == canonical_binding(name, raw)
                                                }))
                                    })
                            })
                        })
                    {
                        relations.push(Sibling {
                            slot,
                            peer,
                            original: binding,
                            parent,
                        });
                    }
                }
            }
        }
        relations
    }

    // A peer supplied implicitly can itself consume the importer's selected
    // packages. A shared direct peer anchors that relationship in the parent.
    pub(super) fn implicit_peer_changes(
        &mut self,
        side: usize,
        key: &str,
        source: &Bindings,
        changes: &BTreeMap<String, String>,
        declared: &BTreeMap<String, String>,
        previous: &BTreeMap<String, String>,
    ) -> Option<BTreeMap<String, String>> {
        let doc = self.documents[side].expect("retained peer source");
        let parent = &doc["snapshots"][key];
        let direct = self.source_peer_edges(side, key);
        let scope = canonical_providers(declared);
        let mut result = BTreeMap::new();
        for (group, name, raw) in children(parent) {
            if !direct(name)
                || !source.peers.contains_key(name)
                || scope.contains_key(name)
                || changes.contains_key(name)
            {
                continue;
            }
            let child = schema::typed_snapshot_key(name, raw, graph::section(doc, "snapshots"));
            let Some(own) = self.original_bindings(side, child.as_str(), previous) else {
                continue;
            };
            let child_peer = self.source_peer_edges(side, child.as_str());
            let mut anchored = false;
            let mut updates = BTreeMap::new();
            for (peer, old) in own.peers.iter() {
                if own.versions_only.contains(peer) {
                    continue;
                }
                let original = canonical_binding(peer, old);
                let is_direct = child_peer(peer);
                let local = sibling_binding(parent, peer, Some((group, name)));
                if local.as_ref().map_or(is_direct, |(supplied, _)| {
                    canonical_binding(peer, supplied) != original
                }) {
                    continue;
                }
                let cycle = is_direct
                    .then(|| self.shortened_provider(side, child.as_str(), peer, old))
                    .flatten()
                    .filter(|provider| {
                        self.binding_graphs[side].cycles.binding(
                            doc,
                            child.as_str(),
                            peer,
                            provider.as_str(),
                        )
                    });
                let projected;
                let (before, after) = match (previous.get(peer), changes.get(peer), &cycle) {
                    (Some(before), Some(after), _) => (before, after),
                    // A package can supply a peer from its own ordinary dependencies
                    // even when the importer does not declare that provider.
                    (None, None, Some(provider)) => {
                        let key = provider.as_str();
                        let Some(selected) =
                            self.original_bindings(side, key, previous)
                                .and_then(|source| {
                                    self.recontextualize_bindings(
                                        (side, key),
                                        source,
                                        hash_in_key(key),
                                        changes,
                                        previous,
                                        RebindStage::Identity,
                                    )
                                })
                        else {
                            continue;
                        };
                        projected = pin::reference(peer, &selected);
                        (old, &projected)
                    }
                    _ => continue,
                };
                if before == after || canonical_binding(peer, before) != original {
                    continue;
                }
                if is_direct {
                    let (actual, version) = canonical_binding(peer, after);
                    if actual != original.0
                        || pin::package_or_link(version) != pin::package_or_link(original.1)
                        || hash_in_key(version) != hash_in_key(original.1)
                    {
                        continue;
                    }
                }
                anchored |= cycle.is_some();
                updates.insert(peer.clone(), after.clone());
            }
            if anchored
                && let Some(selected) =
                    self.recontextualize_source(side, child.as_str(), &updates, previous)
            {
                result.insert(name.clone(), pin::reference(name, &selected));
            }
        }
        (!result.is_empty()).then_some(result)
    }
}
