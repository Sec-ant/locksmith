//! Restore complete ordinary assignments whose peer bindings remain independent.
use super::super::instance;
use crate::{
    DocumentKind, Lockfile, Value, WorkspaceConfig,
    model::{graph, pin},
    peer,
    resolve::platform,
};
use std::{
    cell::OnceCell,
    collections::{BTreeSet, HashMap, HashSet},
};

pub(crate) struct InstalledChildren<'a> {
    locks: [&'a Lockfile; 2],
    docs: [&'a Value; 2],
    mode: peer::range::PeerVersionMatching,
    independent: [HashMap<&'a str, HashSet<&'a str>>; 2],
    identical: HashSet<&'a str>,
    alias_targets: OnceCell<HashSet<&'a str>>,
}

impl<'a> InstalledChildren<'a> {
    pub(crate) fn new(
        locks: [&'a Lockfile; 2],
        docs: [&'a Value; 2],
        config: &WorkspaceConfig,
    ) -> Self {
        Self {
            locks,
            docs,
            mode: peer::range::PeerVersionMatching::for_pnpm(config.pnpm_version.as_ref()),
            independent: Default::default(),
            identical: HashSet::new(),
            alias_targets: Default::default(),
        }
    }

    pub(crate) fn is_peer_alias_target(&self, name: &str) -> bool {
        self.alias_targets
            .get_or_init(|| {
                let mut targets = HashSet::new();
                for (side, doc) in self.docs.iter().copied().enumerate() {
                    for (key, record) in graph::section(doc, "snapshots").into_iter().flatten() {
                        let package = &doc["packages"][pin::package_key(key)];
                        for alias in graph::direct_peer_names(doc, package, record)
                            .chain(graph::transitive(record))
                        {
                            if let Some((_, raw)) = graph::dependency(record, alias) {
                                let target = peer::canonical_binding(alias, raw).0;
                                if target != alias {
                                    targets.insert(target);
                                }
                            }
                        }
                    }
                    for bindings in self.locks[side]
                        .peer_selections(DocumentKind::Project)
                        .into_iter()
                        .flat_map(|t| t.values())
                    {
                        for (alias, binding) in bindings {
                            if let graph::PeerBinding::Below(raw) = binding {
                                let target = peer::canonical_binding(alias, raw).0;
                                if target != alias {
                                    targets.insert(target);
                                }
                            }
                        }
                    }
                }
                targets
            })
            .contains(name)
    }

    pub(crate) fn accepts(
        &mut self,
        parent: &'a str,
        group: &str,
        name: &'a str,
        [old, new]: [&str; 2],
    ) -> bool {
        let docs = self.docs;
        let locks = self.locks;
        // Replacing this edge must reproduce the complete parent assignment
        // witnessed in the baseline, including every unchanged sibling.
        if !locks[0].same_project_peers(locks[1], parent)
            || !graph::matching_snapshot_edges(
                &docs[0]["snapshots"][parent],
                &docs[1]["snapshots"][parent],
                |field, alias, a, b| {
                    (field == group && alias == name)
                        || (a == b && instance(docs[0], alias, a) == instance(docs[1], alias, b))
                },
            )
            || [old, new]
                .into_iter()
                .any(|key| docs.iter().any(|d| d["snapshots"].get(key).is_none()))
        {
            return false;
        }
        // The old edge may complete an earlier assignment only after the
        // other children have regained their complete baseline subtrees.
        if graph::dep_edges(&docs[0]["snapshots"][parent]).any(|(_, alias, raw)| {
            raw.as_str()
                .and_then(|v| instance(docs[0], alias, v))
                .is_none_or(|k| {
                    !crate::resolve::locked_subtree::immutable_in_project(
                        locks[0],
                        docs[1],
                        k,
                        &mut self.identical,
                        |key| locks[0].same_project_peers(locks[1], key),
                    )
                })
        }) {
            return false;
        }
        if !self.no_consumers(0, parent, name)
            || !self.no_consumers(1, parent, name)
            || !platform::accepts((docs[1], new), (docs[0], old))
        {
            return false;
        }
        let roots = [old, new];
        let exposed = std::array::from_fn::<_, 2, _>(|side| {
            let doc = docs[side];
            let key = roots[side];
            let body = &doc["snapshots"][key];
            (key == pin::package_key(key)
                && graph::direct_peer_names(doc, &doc["packages"][key], body)
                    .next()
                    .is_none())
            .then(|| graph::transitive(body).collect::<BTreeSet<_>>())
        });
        let [Some(before), Some(after)] = exposed else {
            return false;
        };
        before == after
            && before.into_iter().all(|peer| {
                let endpoints = |side| {
                    inherited_receivers(self.locks[side], docs[side], roots[side], peer, self.mode)
                };
                endpoints(0).zip(endpoints(1)).is_some_and(|(a, b)| a == b)
            })
    }
    // A nested package may consume an ordinary provider through intermediate
    // packages without recording its name in their snapshot keys. Stop only at
    // a nearer ordinary provider of the same package or at an immutable leaf.
    fn no_consumers(&mut self, side: usize, parent: &'a str, name: &'a str) -> bool {
        let doc = self.docs[side];
        let wire = self.locks[side].peer_selections(DocumentKind::Project);
        let mut pending = vec![parent];
        let mut seen = HashSet::new();
        let approved = self.independent[side].entry(name).or_default();
        while let Some(key) = pending.pop() {
            if !seen.insert(key) || (key != parent && approved.contains(key)) {
                continue;
            }
            let body = &doc["snapshots"][key];
            let package = &doc["packages"][pin::package_key(key)];
            let matches = |alias: &str, raw: &str| {
                alias == name || peer::canonical_binding(alias, raw).0 == name
            };
            let named = |alias: &str| {
                alias == name
                    || graph::dependency(body, alias).is_some_and(|(_, raw)| matches(alias, raw))
            };
            if graph::declares_peer(doc, package, name)
                || graph::direct_peer_names(doc, package, body).any(named)
                || wire
                    .and_then(|w| w.get(key))
                    .into_iter()
                    .flatten()
                    .any(|(alias, binding)| match binding {
                        graph::PeerBinding::Direct => named(alias),
                        graph::PeerBinding::Below(raw) => matches(alias, raw),
                    })
            {
                return false;
            }
            if key != parent
                && graph::dep_edges(body)
                    .any(|(_, alias, raw)| raw.as_str().is_some_and(|v| matches(alias, v)))
            {
                continue;
            }
            if graph::transitive(body).any(named) {
                return false;
            }
            for (_, alias, raw) in graph::dep_edges(body) {
                let Some(child) = raw.as_str().and_then(|v| instance(doc, alias, v)) else {
                    return false;
                };
                pending.push(child);
            }
        }
        approved.extend(seen);
        true
    }
}
// Keep the same concrete, satisfied peer at every forwarding consumer. Two
// different releases can reach it through different ordinary dependencies.
fn inherited_receivers<'a>(
    lock: &Lockfile,
    doc: &'a Value,
    root: &str,
    name: &str,
    mode: peer::range::PeerVersionMatching,
) -> Option<BTreeSet<(&'a str, &'a str)>> {
    let wire = lock.peer_selections(crate::DocumentKind::Project);
    let mut receivers = BTreeSet::new();
    super::super::inherited::visit_exposed(doc, root, name, false, |key, body| {
        let pkg = &doc["packages"][pin::package_key(key)];
        if !graph::declares_peer(doc, pkg, name) {
            return Some(false);
        }
        if let Some(wire) = wire {
            lock.project()?["snapshots"].get(key)?;
            if (graph::SelectedPeers {
                snapshot: body,
                bindings: wire.get(key),
            })
            .direct(name)
                == Some(false)
            {
                return Some(false);
            }
        }
        let (_, raw) = graph::dependency(body, name)?;
        let provider = instance(doc, name, raw)?;
        let version = pin::package_parts(pin::package_key(provider))?
            .1
            .parse()
            .ok()?;
        if !peer::range::PeerRange::new(pkg["peerDependencies"][name].as_str()?, mode)
            .accepts(&version)
        {
            return None;
        }
        receivers.insert((key, provider));
        Some(true)
    })?;
    (!receivers.is_empty()).then_some(receivers)
}
