//! Resolve the identities of selected providers before publishing the edges that use them.
use super::inherited_scope::local_names;
use crate::{
    Value, WorkspaceConfig,
    model::{graph, pin},
    peer,
};
use petgraph::{
    algo::kosaraju_scc,
    graph::{DiGraph, NodeIndex},
};
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct Edge {
    pub(super) reassigned: bool,
    pub(super) group: &'static str,
    pub(super) name: String,
    pub(super) target: usize,
}

#[derive(PartialEq, Eq)]
pub(super) enum Evidence {
    Witness,
    Descendants,
    Importer(String),
}

impl Evidence {
    pub(super) fn binding<'a>(
        &'a self,
        name: &str,
        desired: &'a super::Bindings,
    ) -> Option<&'a String> {
        match self {
            Self::Importer(pin) => Some(pin),
            Self::Witness | Self::Descendants => desired.get(name),
        }
    }
}

pub(super) type Changes = BTreeMap<String, Evidence>;

pub(super) struct Snapshot {
    pub(super) key: String,
    pub(super) witness: Option<String>,
    pub(super) changes: Changes,
    pub(super) edges: Vec<Edge>,
    pub(super) body: Value,
}

pub(super) struct Context<'a> {
    pub(super) docs: [&'a Value; 2],
    pub(super) side: usize,
    pub(super) previous: &'a [BTreeMap<String, String>; 2],
    pub(super) desired: &'a BTreeMap<String, String>,
    pub(super) config: &'a WorkspaceConfig,
}

#[derive(Clone, PartialEq, Eq, Ord, PartialOrd)]
enum Provider {
    Unbound,
    Selected { node: usize, reassigned: bool },
    Locked { reference: String, reassigned: bool },
}

type Sources = BTreeMap<String, BTreeSet<Provider>>;

impl Context<'_> {
    pub(super) fn assemble(
        &self,
        peers: &mut peer::Merger<'_>,
        mut nodes: Vec<Snapshot>,
    ) -> Option<(String, BTreeMap<String, Value>)> {
        let original: Vec<_> = nodes.iter().map(|n| n.key.clone()).collect();
        let mut keys = original.clone();
        let doc = self.docs[self.side];
        let nested = nodes.iter().any(|node| {
            let own = &doc["packages"][pin::package_key(&node.key)]["peerDependencies"];
            node.changes.values().any(|e| *e == Evidence::Descendants)
                || node.edges.iter().any(|edge| own.get(&edge.name).is_some())
        });
        if nested {
            let sources = self.providers(&nodes);
            for (node, bindings) in nodes.iter_mut().zip(&sources) {
                for (name, evidence) in &node.changes {
                    if *evidence == Evidence::Descendants {
                        set_transitive(&mut node.body, name, bindings.contains_key(name))?;
                    }
                }
            }
            self.resolve_providers(peers, &nodes, &sources, &original, &mut keys)?;
        } else {
            // A peer-free ordinary subtree needs no provider dependency graph.
            let sources = Sources::new();
            for (i, node) in nodes
                .iter()
                .enumerate()
                .filter(|(_, node)| !node.changes.is_empty())
            {
                keys[i] = self.final_key(peers, node, &sources, &original, &keys)?;
            }
        }
        let root = keys[0].clone();
        let mut records = BTreeMap::new();
        let snapshots = self.docs.map(|doc| graph::section(doc, "snapshots"));
        for (i, node) in nodes.into_iter().enumerate() {
            let mut body = node.body;
            for edge in node.edges {
                if edge.reassigned || keys[edge.target] != original[edge.target] {
                    body[edge.group][&edge.name] =
                        pin::reference(&edge.name, &keys[edge.target]).into();
                }
            }
            match records.entry(keys[i].clone()) {
                std::collections::btree_map::Entry::Occupied(entry)
                    if !super::super::snapshot_equivalence::same_record(
                        (entry.get(), self.side),
                        (&body, self.side),
                        snapshots,
                    ) =>
                {
                    return None;
                }
                entry => {
                    entry.or_insert(body);
                }
            }
        }
        Some((root, records))
    }

    fn resolve_providers(
        &self,
        peers: &mut peer::Merger<'_>,
        nodes: &[Snapshot],
        sources: &[Sources],
        original: &[String],
        keys: &mut [String],
    ) -> Option<()> {
        let mut dependencies = DiGraph::<(), ()>::new();
        for _ in nodes {
            dependencies.add_node(());
        }
        for (i, bindings) in sources.iter().enumerate() {
            for source in bindings.values().flatten() {
                if let Provider::Selected { node: j, .. } = source {
                    dependencies.update_edge(NodeIndex::new(i), NodeIndex::new(*j), ());
                }
            }
        }
        // Only peer bindings determine an instance's identity. An ordinary
        // dependency cycle can therefore be written once all its keys are known.
        for component in kosaraju_scc(&dependencies) {
            let start = component[0];
            let key = |i: usize, keys: &[String], peers: &mut peer::Merger<'_>| {
                self.final_key(peers, &nodes[i], &sources[i], original, keys)
            };
            if component.len() == 1 && !dependencies.contains_edge(start, start) {
                keys[start.index()] = key(start.index(), keys, peers)?;
                continue;
            }
            // pnpm can shorten recursive references. Keep a complete locked
            // assignment only if its concrete edges prove every member's key.
            let fits = |keys: &[String], peers: &mut peer::Merger<'_>| {
                component.iter().all(|i| {
                    let i = i.index();
                    key(i, keys, peers).as_ref() == Some(&keys[i])
                })
            };
            if !fits(keys, peers) {
                for i in &component {
                    let i = i.index();
                    keys[i] = nodes[i].witness.as_ref().unwrap_or(&original[i]).clone();
                }
                if !fits(keys, peers) {
                    return None;
                }
            }
        }

        Some(())
    }

    /// Propagate peer requests up retained ordinary edges until no new contribution
    /// reaches a parent. Missing optional peers still contribute a declaration.
    /// Local providers stop propagation, including on a path that closes a cycle.
    fn providers(&self, nodes: &[Snapshot]) -> Vec<Sources> {
        let doc = self.docs[self.side];
        let mut sources = vec![Sources::new(); nodes.len()];
        let mut parents = vec![Vec::new(); nodes.len()];
        let mut exposed = Vec::with_capacity(nodes.len());
        let mut pending = Vec::new();
        for (i, node) in nodes.iter().enumerate() {
            let package = &doc["packages"][pin::package_key(&node.key)];
            let own = &package["peerDependencies"];
            let mut names: BTreeSet<_> = graph::transitive(&node.body)
                .chain(
                    node.changes
                        .iter()
                        .filter(|(_, evidence)| **evidence == Evidence::Descendants)
                        .map(|(name, _)| name.as_str()),
                )
                .filter(|name| own.get(*name).is_none())
                .collect();
            if !names.is_empty() {
                for local in local_names(&node.body, package) {
                    names.remove(local);
                }
            }
            exposed.push(names);
            for edge in &node.edges {
                if own.get(&edge.name).is_none() {
                    parents[edge.target].push(i);
                }
            }
            for (name, _) in own.as_object().into_iter().flatten() {
                let provider = graph::dependency(&node.body, name).map_or(
                    Provider::Unbound,
                    |(group, reference)| {
                        node.edges
                            .iter()
                            .find(|e| e.group == group && e.name == *name)
                            .map_or_else(
                                // A directly chosen peer has no child node whose new key
                                // could tell its forwarding ancestors to update theirs.
                                || Provider::Locked {
                                    reference: reference.into(),
                                    reassigned: node.changes.contains_key(name)
                                        && graph::dependency(&doc["snapshots"][&node.key], name)
                                            .is_none_or(|(_, old)| old != reference),
                                },
                                |e| Provider::Selected {
                                    node: e.target,
                                    reassigned: e.reassigned,
                                },
                            )
                    },
                );
                pending.push((i, name.clone(), provider));
            }
        }
        while let Some((i, name, provider)) = pending.pop() {
            if !sources[i]
                .entry(name.clone())
                .or_default()
                .insert(provider.clone())
            {
                continue;
            }
            for &parent in &parents[i] {
                if exposed[parent].contains(name.as_str()) {
                    pending.push((parent, name.clone(), provider.clone()));
                }
            }
        }
        sources
    }

    fn final_key(
        &self,
        peers: &mut peer::Merger<'_>,
        node: &Snapshot,
        sources: &Sources,
        original: &[String],
        keys: &[String],
    ) -> Option<String> {
        let selected = node.key.as_str();
        let changed = |provider: &Provider| match provider {
            Provider::Selected { node, reassigned } => {
                *reassigned || keys[*node] != original[*node]
            }
            Provider::Locked { reassigned, .. } => *reassigned,
            Provider::Unbound => false,
        };
        if node.changes.is_empty() && !sources.values().flatten().any(changed) {
            return Some(selected.into());
        }
        let old = peers.original_context(self.side, selected, &self.previous[self.side])?;
        let mut target = (*old).clone();
        let reference = |name: &str, source: &Provider| match source {
            Provider::Unbound => None,
            Provider::Selected { node: i, .. } => {
                Some((pin::reference(name, &keys[*i]), self.side))
            }
            Provider::Locked { reference, .. } => Some((reference.clone(), 1 - self.side)),
        };
        for (name, evidence) in &node.changes {
            let desired = evidence.binding(name, self.desired);
            if *evidence == Evidence::Descendants {
                let mut bound = false;
                for (actual, side) in sources
                    .get(name)
                    .into_iter()
                    .flatten()
                    .filter_map(|source| reference(name, source))
                {
                    bound = true;
                    if !super::super::snapshot_equivalence::same_reference(
                        name,
                        (desired?, 1 - self.side),
                        (&actual, side),
                        self.docs.map(|doc| graph::section(doc, "snapshots")),
                        self.config.resolution.lock.dedupe_peers,
                    ) {
                        return None;
                    }
                }
                if desired.is_some() != bound {
                    return None;
                }
            }
            if let Some(value) = desired {
                target.insert(name.clone(), value.clone());
            } else {
                target.remove(name);
            }
        }
        for (name, providers) in sources {
            if !target.contains_key(name) || !providers.iter().any(changed) {
                continue;
            }
            let mut values: BTreeSet<_> = providers
                .iter()
                .filter_map(|source| reference(name, source).map(|(reference, _)| reference))
                .collect();
            if values.len() != 1 && self.config.resolution.lock.dedupe_peers {
                // A flattened transitive binding can denote one release shared
                // by several concrete contexts. The edges still name each one.
                values = values
                    .iter()
                    .map(|v| pin::package_key(v).to_owned())
                    .collect();
            }
            if values.len() != 1 {
                return None;
            }
            target.insert(name.clone(), values.pop_first()?);
        }
        if target == *old {
            return Some(selected.into());
        }
        let other = 1 - self.side;
        let doc = self.docs[other];
        let observed = node
            .witness
            .as_deref()
            .filter(|w| {
                graph::same_package(
                    &self.docs[self.side]["packages"][pin::package_key(selected)],
                    &doc["packages"][pin::package_key(w)],
                )
            })
            .and_then(|w| {
                peers
                    .original_context(other, w, &self.previous[other])
                    .map(|b| (w, b))
            });
        if let Some((witness, seen)) = &observed
            && crate::model::patch::hash_in_key(selected)
                == crate::model::patch::hash_in_key(witness)
            && (target == **seen
                || peers
                    .context_identity(other, witness, &target, &self.previous[other])
                    .as_deref()
                    == Some(*witness))
        {
            // pnpm may shorten a cyclic provider to its release in the key.
            // The concrete binding stays in the body assembled for this scope.
            return Some((*witness).into());
        }
        let (witness, seen) = observed.unwrap_or((selected, old.clone()));
        peers.projected_identity(
            [selected, witness],
            [&old, &seen],
            &target,
            self.config,
            doc,
        )
    }
}

fn set_transitive(body: &mut Value, name: &str, exposed: bool) -> Option<()> {
    if graph::transitive(body).any(|n| n == name) == exposed {
        return Some(());
    }
    let field = "transitivePeerDependencies";
    if exposed {
        body.as_object_mut()?
            .entry(field)
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()?
            .push(name.into());
    } else {
        let entries = body[field].as_array_mut()?;
        entries.retain(|v| v.as_str() != Some(name));
        if entries.is_empty() {
            body.as_object_mut()?.remove(field);
        }
    }
    Some(())
}
