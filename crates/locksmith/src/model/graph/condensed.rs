//! Shared reachability primitive for strongly connected snapshot graphs.
use petgraph::{
    algo::kosaraju_scc,
    graph::{DiGraph, NodeIndex},
};

/// Component identities are in reverse topological order. A single pass
/// propagates a set of up to 64 root identities through arbitrary cycles.
pub(crate) struct CondensedReachability {
    components: Vec<usize>,
    dag: Vec<Vec<usize>>,
}

impl CondensedReachability {
    pub(crate) fn new<N, E>(graph: &DiGraph<N, E>) -> Self {
        let members = kosaraju_scc(graph);
        let mut components = vec![0; graph.node_count()];
        for (id, nodes) in members.iter().enumerate() {
            for node in nodes {
                components[node.index()] = id;
            }
        }
        let mut dag = vec![Vec::new(); members.len()];
        for (id, nodes) in members.iter().enumerate() {
            for &node in nodes {
                dag[id].extend(
                    graph
                        .neighbors(node)
                        .map(|next| components[next.index()])
                        .filter(|&next| next != id),
                );
            }
            dag[id].sort_unstable();
            dag[id].dedup();
        }
        Self { components, dag }
    }

    pub(crate) fn component(&self, node: NodeIndex) -> usize {
        self.components[node.index()]
    }

    pub(crate) fn masks(&self) -> Vec<u64> {
        vec![0; self.dag.len()]
    }

    pub(crate) fn propagate(&self, masks: &mut [u64]) {
        for id in (0..self.dag.len()).rev() {
            let mask = masks[id];
            if mask != 0 {
                for &next in &self.dag[id] {
                    masks[next] |= mask;
                }
            }
        }
    }
}
