//! A parent's own bound peer can supply the same exported instance to its child.
use super::{Dispute, shared_roots::RootUses};
use crate::{
    DocumentKind, Lockfile, Value,
    model::{graph, patch, pin, schema},
    peer,
    resolve::{locked_subtree::resolved, published::verified_peer_binding},
};
use std::cell::OnceCell;

pub(super) struct LocalPairs<'a> {
    locks: [&'a Lockfile; 3],
    docs: [&'a Value; 3],
    bindings: Option<peer::Merger<'a>>,
    paths: OnceCell<RootUses<'a>>,
}

impl<'a> LocalPairs<'a> {
    pub(super) fn new(locks: [&'a Lockfile; 3]) -> Self {
        Self {
            docs: locks.map(|lock| lock.project().expect("project graph")),
            locks,
            bindings: None,
            paths: OnceCell::new(),
        }
    }

    fn direct(&mut self, side: usize, key: &str, alias: &str) -> Option<&'a str> {
        let doc = self.docs[side];
        let (_, raw) = graph::dependency(&doc["snapshots"][key], alias)?;
        if !graph::declares_peer(doc, &doc["packages"][pin::package_key(key)], alias) {
            return None;
        }
        let direct = if schema::is_v13(doc) {
            self.locks[side].project_peer_selection(key)?.get(alias)
                == Some(&graph::PeerBinding::Direct)
        } else {
            verified_peer_binding(key, alias, Some(raw), || {
                self.bindings
                    .get_or_insert_with(|| {
                        peer::Merger::from_locks(DocumentKind::Project, self.locks.map(Some))
                    })
                    .recorded_bindings(side, key)
                    .map(|bindings| (*bindings).clone())
            })
            .ok()
                == Some(true)
        };
        if !direct {
            return None;
        }
        resolved(doc, alias, raw, &mut String::new())
    }

    pub(super) fn loses(&mut self, edge: &Dispute<'_>, native: &str) -> bool {
        let [base, installed, output] = self.docs;
        let parent = edge.key;
        let release = pin::package_key(parent);
        let mut scratch = String::new();
        for (group, alias, raw) in graph::dep_edges(&installed["snapshots"][parent]) {
            if alias == edge.name {
                continue;
            }
            let Some(child) = raw
                .as_str()
                .and_then(|r| resolved(installed, alias, r, &mut scratch))
            else {
                continue;
            };
            if output["snapshots"][parent][group][alias]
                .as_str()
                .and_then(|r| resolved(output, alias, r, &mut scratch))
                != Some(child)
                || graph::dependency(&installed["snapshots"][child], edge.name).is_none()
                || self.direct(1, child, edge.name) != Some(native)
                || self.direct(2, child, edge.name) != Some(native)
                || self.direct(1, parent, edge.name) != Some(native)
                || !self.direct(2, parent, edge.name).is_some_and(|key| {
                    key != native
                        && pin::package_key(key) == pin::package_key(native)
                        && patch::hash_in_key(key) == patch::hash_in_key(native)
                })
                || !graph::same_package(
                    &installed["packages"][release],
                    &output["packages"][release],
                )
                || !self.locks[1].same_project_peers(self.locks[2], parent)
            {
                continue;
            }
            let paths = self
                .paths
                .get_or_init(|| RootUses::new([base, installed, output]));
            for previous in paths.original_parents(parent) {
                if !same_artifact(base, previous, installed, parent) {
                    continue;
                }
                let Some(prior_child) = base["snapshots"][previous][group][alias]
                    .as_str()
                    .and_then(|r| resolved(base, alias, r, &mut scratch))
                else {
                    continue;
                };
                if same_artifact(base, prior_child, installed, child)
                    && let Some(prior) = self.direct(0, previous, edge.name)
                    && self.direct(0, prior_child, edge.name) == Some(prior)
                    && self
                        .paths
                        .get()
                        .expect("aligned source paths")
                        .on_adopted_root([previous, parent, parent], [prior_child, child, child])
                {
                    return true;
                }
            }
        }
        false
    }
}

fn same_artifact(a: &Value, left: &str, b: &Value, right: &str) -> bool {
    let key = pin::package_key(left);
    key == pin::package_key(right)
        && patch::hash_in_key(left) == patch::hash_in_key(right)
        && graph::same_package(&a["packages"][key], &b["packages"][key])
}
