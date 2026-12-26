//! Attribute changes to workspace roots. Only a root's own development
//! dependencies are entry points. Runtime edges can cross workspace links.
use crate::{Value, model::graph};
use indexmap::IndexMap;
use petgraph::graph::{DiGraph, NodeIndex};
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Site<'a> {
    Importer(&'a str),
    Snapshot(&'a str),
}

#[derive(Default)]
pub(crate) struct Exposure {
    pub(crate) direct: Vec<String>,
    pub(crate) reachable: Vec<String>,
    pub(crate) example_path: Option<Vec<String>>,
}

pub(crate) struct Impact<'a> {
    graph: DiGraph<&'a str, ()>,
    workspaces: IndexMap<&'a str, NodeIndex>,
    direct: Vec<Vec<NodeIndex>>,
    snapshots: IndexMap<&'a str, NodeIndex>,
}

impl<'a> Impact<'a> {
    pub(crate) fn build(
        doc: &'a Value,
        bindings: Option<&graph::PeerSelections>,
        mut references: impl FnMut(&'static str, &'a str, &mut dyn FnMut(&str, &str, &str)),
        mut external: impl FnMut(&str, &str, &str, String),
    ) -> Self {
        let mut graph = DiGraph::new();
        let mut nodes = |section| -> IndexMap<&'a str, NodeIndex> {
            let mut keys: Vec<_> = graph::section(doc, section)
                .into_iter()
                .flatten()
                .map(|(key, _)| key.as_str())
                .collect();
            keys.sort_unstable();
            keys.into_iter()
                .map(|key| (key, graph.add_node(key)))
                .collect()
        };
        let workspaces = nodes("importers");
        let snapshots = nodes("snapshots");
        let links = graph::LinkedProjects::new(doc.get("importers"));

        let mut direct = vec![Vec::new(); workspaces.len()];
        let mut edges = Vec::new();
        let mut named = String::new();
        for (section, nodes) in [("importers", &workspaces), ("snapshots", &snapshots)] {
            for (&key, &from) in nodes {
                let is_workspace = section == "importers";
                let mut connect = |group: &str, name: &str, pin: &str| {
                    let target = if let Some(relative) = pin.strip_prefix("link:") {
                        let base = if is_workspace { key } else { "." };
                        let id = links.resolve(base, relative);
                        let Some(target) = workspaces.get(id.as_str()) else {
                            external(section, key, name, id);
                            return;
                        };
                        *target
                    } else {
                        crate::model::schema::write_snapshot_key(&mut named, name, pin);
                        let Some(&target) =
                            snapshots.get(named.as_str()).or_else(|| snapshots.get(pin))
                        else {
                            // A scoped convergence can ignore an incomplete, detached installed record.
                            return;
                        };
                        target
                    };
                    if is_workspace {
                        direct[from.index()].push(target);
                        // A workspace's devDependencies are entry points only
                        // when that workspace itself is the root of the walk.
                        if group == "devDependencies" {
                            return;
                        }
                    }
                    edges.push(target);
                };
                references(section, key, &mut connect);
                // A v13 forwarder can select a different instance than its
                // child. Only the snapshot owns that edge, never an importer
                // whose path happens to spell the same as the snapshot key.
                if !is_workspace && let Some(peers) = bindings.and_then(|b| b.get(key)) {
                    for (name, binding) in peers {
                        if let Some(raw) = binding.below() {
                            connect("below", name, raw);
                        }
                    }
                }
                edges.sort_unstable();
                edges.dedup();
                for to in edges.drain(..).rev() {
                    graph.add_edge(from, to, ());
                }
            }
        }
        for edges in &mut direct {
            edges.sort_unstable();
            edges.dedup();
        }

        Self {
            graph,
            workspaces,
            direct,
            snapshots,
        }
    }

    /// A condensed DAG propagates 64 roots at a time, keeping temporary memory
    /// linear even for cycles shared by thousands of importers.
    pub(crate) fn attribute<'b>(
        &self,
        targets: impl ExactSizeIterator<Item = impl IntoIterator<Item = Site<'b>>>,
    ) -> (usize, Vec<Exposure>) {
        // One multi-source BFS supplies a shortest witness for every reachable
        // snapshot. Stable node and edge order also breaks equal-length ties.
        let mut previous = vec![None; self.graph.node_count()];
        let mut distance = vec![usize::MAX; self.graph.node_count()];
        let mut queue = VecDeque::new();
        for &root in self.workspaces.values() {
            distance[root.index()] = 0;
        }
        for &root in self.workspaces.values() {
            for &to in &self.direct[root.index()] {
                if distance[to.index()] == usize::MAX {
                    distance[to.index()] = 1;
                    previous[to.index()] = Some(root);
                    queue.push_back(to);
                }
            }
        }
        while let Some(from) = queue.pop_front() {
            for to in self.graph.neighbors(from) {
                if distance[to.index()] == usize::MAX {
                    distance[to.index()] = distance[from.index()] + 1;
                    previous[to.index()] = Some(from);
                    queue.push_back(to);
                }
            }
        }
        let reachable = self
            .snapshots
            .values()
            .filter(|n| distance[n.index()] != usize::MAX)
            .count();

        if targets.len() == 0 {
            return (reachable, Vec::new());
        }
        let mut groups = Vec::with_capacity(targets.len());
        let mut by_node = vec![Vec::new(); self.graph.node_count()];
        for (i, sites) in targets.enumerate() {
            let mut group = Exposure::default();
            let mut witness = None;
            for site in sites {
                let node = match site {
                    Site::Importer(id) => self.workspaces[id],
                    Site::Snapshot(id) => self.snapshots[id],
                };
                by_node[node.index()].push(i);
                let d = distance[node.index()];
                if d != usize::MAX && witness.is_none_or(|(best, _)| d < best) {
                    witness = Some((d, node));
                }
            }
            if let Some((_, mut node)) = witness {
                let mut path = vec![self.graph[node].to_owned()];
                while let Some(p) = previous[node.index()] {
                    path.push(self.graph[p].to_owned());
                    node = p;
                }
                path.reverse();
                group.example_path = Some(path);
            }

            groups.push(group);
        }
        let reachability = graph::CondensedReachability::new(&self.graph);
        let mut group_components = vec![Vec::new(); groups.len()];
        for (node, memberships) in by_node.iter().enumerate() {
            for &group in memberships {
                group_components[group].push(reachability.component(NodeIndex::new(node)));
            }
        }
        let roots: Vec<_> = self.workspaces.values().copied().collect();
        for chunk in roots.chunks(u64::BITS as usize) {
            let mut masks = reachability.masks();
            let mut direct = vec![0u64; groups.len()];
            for (bit, &root) in chunk.iter().enumerate() {
                let flag = 1u64 << bit;
                masks[reachability.component(root)] |= flag;
                for &to in &self.direct[root.index()] {
                    masks[reachability.component(to)] |= flag;
                    for &group in &by_node[to.index()] {
                        direct[group] |= flag;
                    }
                }
            }
            reachability.propagate(&mut masks);
            for (index, group) in groups.iter_mut().enumerate() {
                let affected = group_components[index]
                    .iter()
                    .fold(0, |mask, &id| mask | masks[id]);
                for (mut mask, output) in [
                    (affected, &mut group.reachable),
                    (direct[index], &mut group.direct),
                ] {
                    while mask != 0 {
                        let bit = mask.trailing_zeros() as usize;
                        output.push(self.graph[chunk[bit]].to_owned());
                        mask &= mask - 1;
                    }
                }
            }
        }

        (reachable, groups)
    }
}
