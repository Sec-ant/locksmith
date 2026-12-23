use super::{Contexts, instance};
use crate::model::{graph, pin};
use std::collections::{BTreeMap, BTreeSet, HashSet};

#[derive(PartialEq, Eq)]
pub(super) enum ChildWitness {
    Compatible,
    RestoresPeer,
}

impl<'a> Contexts<'a> {
    /// A required sibling can witness inherited peer bindings when an ordinary
    /// child gains or loses the subtree that supplies them.
    pub(super) fn keeps_unbound_transitives(
        &mut self,
        parent: &str,
        old: &str,
        new: &str,
        mut immutable: impl FnMut(&'a str) -> bool,
    ) -> Option<ChildWitness> {
        let [base, donor] = self.docs;
        if [(base, old), (donor, new)].into_iter().any(|(doc, key)| {
            key != pin::package_key(key)
                || graph::direct_peer_names(doc, &doc["packages"][key], &doc["snapshots"][key])
                    .next()
                    .is_some()
        }) {
            return None;
        }
        let previous: BTreeSet<_> = graph::transitive(&base["snapshots"][old]).collect();
        let installed: BTreeSet<_> = graph::transitive(&donor["snapshots"][new]).collect();
        let restoring = installed.is_subset(&previous);
        let (larger, smaller) = if restoring {
            (&previous, &installed)
        } else {
            (&installed, &previous)
        };
        let changed: BTreeSet<_> = larger.difference(smaller).copied().collect();
        if changed.is_empty()
            || !smaller.is_subset(larger)
            || !self
                .bindings(0, old)
                .zip(self.bindings(1, new))
                .is_some_and(|(a, b)| a == b && changed.iter().all(|name| !a.contains_key(*name)))
            || !self
                .bindings(0, parent)
                .zip(self.bindings(1, parent))
                .is_some_and(|(a, b)| a == b && changed.iter().all(|name| !a.contains_key(*name)))
        {
            return None;
        }
        let [before, after] = [base, donor].map(|doc| &doc["snapshots"][parent]);
        let witnessed = changed.iter().all(|&peer| {
            if ![before, after]
                .into_iter()
                .all(|body| graph::transitive(body).any(|name| name == peer))
            {
                return false;
            }
            if restoring {
                // Every path reintroduced by the old child must go through a required
                // sibling already resolving to that same complete instance in both locks.
                return self
                    .exposing_children(0, old, peer)
                    .is_some_and(|children| {
                        children.into_iter().all(|((group, alias), child)| {
                            group == "dependencies"
                                && [before, after].into_iter().enumerate().all(|(side, body)| {
                                    self.ordinary_edge(side, parent, alias)
                                        && body["dependencies"][alias]
                                            .as_str()
                                            .and_then(|raw| instance(self.docs[side], alias, raw))
                                            == Some(child)
                                })
                                && immutable(child)
                        })
                    });
            }
            let Some(required) = self.terminal_bindings(1, new, peer, false) else {
                return false;
            };
            let mut witnessed = BTreeSet::new();
            for (name, raw) in graph::section(before, "dependencies").into_iter().flatten() {
                let old_key = raw.as_str().and_then(|pin| instance(base, name, pin));
                let new_key = after["dependencies"][name]
                    .as_str()
                    .and_then(|pin| instance(donor, name, pin));
                let Some(key) = old_key.filter(|k| Some(*k) == new_key) else {
                    continue;
                };
                if !self.ordinary_edge(0, parent, name)
                    || !self.ordinary_edge(1, parent, name)
                    || !graph::transitive(&base["snapshots"][key]).any(|p| p == peer)
                    || !immutable(key)
                    || !self
                        .bindings(0, key)
                        .is_some_and(|bindings| !bindings.contains_key(peer))
                {
                    continue;
                }
                if let Some(outcomes) = self.terminal_bindings(0, key, peer, true) {
                    witnessed.extend(outcomes);
                }
            }
            required.is_subset(&witnessed)
        }) && smaller.iter().all(|peer| {
            self.exposing_children(0, old, peer)
                .zip(self.exposing_children(1, new, peer))
                .is_some_and(|(a, b)| a == b && a.values().all(|k| immutable(k)))
        });
        witnessed.then_some(if restoring {
            ChildWitness::RestoresPeer
        } else {
            ChildWitness::Compatible
        })
    }

    fn exposing_children(
        &self,
        side: usize,
        root: &str,
        peer: &str,
    ) -> Option<BTreeMap<(&'static str, &'a str), &'a str>> {
        let doc = self.docs[side];
        let mut found = BTreeMap::new();
        for (group, alias, pin) in graph::dep_edges(&doc["snapshots"][root]) {
            let child = instance(doc, alias, pin.as_str()?)?;
            let body = &doc["snapshots"][child];
            if graph::peer_names(doc, &doc["packages"][pin::package_key(child)], body)
                .contains(peer)
            {
                found.insert((group, alias.as_str()), child);
            }
        }
        (!found.is_empty()).then_some(found)
    }

    /// Follow only paths exposing this peer. A bare key may still lead to a
    /// concrete binding below it. A stable sibling must expose the witness
    /// even when optional branches are skipped.
    pub(super) fn terminal_bindings(
        &self,
        side: usize,
        root: &str,
        peer: &str,
        required_only: bool,
    ) -> Option<BTreeSet<Option<&'a str>>> {
        self.trace_terminals(side, root, peer, required_only, false)
    }

    pub(super) fn only_missing_optional(
        &self,
        side: usize,
        key: &str,
        name: &str,
        required_only: bool,
    ) -> bool {
        self.trace_terminals(side, key, name, required_only, true)
            .is_some_and(|ends| ends.len() == 1 && ends.contains(&None))
    }

    pub(super) fn optional_only_transition(
        &mut self,
        parent: &str,
        edge: &str,
        old: &str,
        new: &str,
    ) -> Option<BTreeSet<String>> {
        let [base, donor] = self.docs;
        if [(base, old), (donor, new)].into_iter().any(|(doc, key)| {
            key != pin::package_key(key)
                || graph::direct_peer_names(doc, &doc["packages"][key], &doc["snapshots"][key])
                    .next()
                    .is_some()
        }) {
            return None;
        }
        let previous: BTreeSet<_> = graph::transitive(&base["snapshots"][old]).collect();
        let installed: BTreeSet<_> = graph::transitive(&donor["snapshots"][new]).collect();
        let (side, exposing, names) = match (previous.is_empty(), installed.is_empty()) {
            (true, false) => (1, new, installed),
            (false, true) => (0, old, previous),
            _ => return None,
        };
        let a = self.bindings(0, parent)?;
        let b = self.bindings(1, parent)?;
        let child = self.bindings(side, exposing)?;
        (a == b
            && names.iter().all(|&n| {
                !a.contains_key(n)
                    && !child.contains_key(n)
                    && self
                        .trace_terminals(side, exposing, n, false, true)
                        .is_some_and(|ends| ends.len() == 1 && ends.contains(&None))
                    && if side == 1 {
                        !graph::transitive(&base["snapshots"][parent]).any(|p| p == n)
                            && graph::transitive(&donor["snapshots"][parent]).any(|p| p == n)
                    } else {
                        // The target reintroduces this optional peer on the child.
                        // The parent must already forward it independently in both locks.
                        [base, donor]
                            .iter()
                            .all(|doc| graph::transitive(&doc["snapshots"][parent]).any(|p| p == n))
                            && graph::section(&base["snapshots"][parent], "dependencies")
                                .into_iter()
                                .flatten()
                                .any(|(alias, raw)| {
                                    if alias == edge {
                                        return false;
                                    }
                                    let candidates = [
                                        raw.as_str(),
                                        donor["snapshots"][parent]["dependencies"][alias].as_str(),
                                    ];
                                    candidates.into_iter().enumerate().all(|(side, pin)| {
                                        let doc = self.docs[side];
                                        self.ordinary_edge(side, parent, alias)
                                            && pin
                                                .and_then(|r| instance(doc, alias, r))
                                                .and_then(|k| {
                                                    self.trace_terminals(side, k, n, true, true)
                                                })
                                                .is_some_and(|ends| {
                                                    ends.len() == 1 && ends.contains(&None)
                                                })
                                    })
                                })
                    }
            }))
        .then(|| names.into_iter().map(str::to_owned).collect())
    }

    fn trace_terminals(
        &self,
        side: usize,
        root: &str,
        peer: &str,
        required_only: bool,
        optional_only: bool,
    ) -> Option<BTreeSet<Option<&'a str>>> {
        let doc = self.docs[side];
        let mut found = BTreeSet::new();
        visit_exposed(doc, root, peer, required_only, |key, body| {
            if optional_only
                && !doc["packages"][pin::package_key(key)]["resolution"]["integrity"].is_string()
            {
                return None;
            }
            if !self.ordinary_edge(side, key, peer) {
                if optional_only
                    && doc["packages"][pin::package_key(key)]["peerDependenciesMeta"][peer]["optional"]
                        != true
                {
                    return None;
                }
                let provider = match graph::dependency(body, peer) {
                    Some((_, pin)) => Some(instance(doc, peer, pin)?),
                    None => None,
                };
                found.insert(provider);
                return Some(true);
            }
            Some(false)
        })?;
        (!found.is_empty()).then_some(found)
    }
}

/// Follow the dependency paths forwarding one peer until a concrete consumer
/// is reached. A callback can reject an unresolved publication or mark a terminal.
pub(super) fn visit_exposed<'a>(
    doc: &'a crate::Value,
    root: &str,
    peer: &str,
    required_only: bool,
    mut terminal: impl FnMut(&'a str, &'a crate::Value) -> Option<bool>,
) -> Option<()> {
    let mut seen = HashSet::new();
    let mut pending = vec![
        graph::section(doc, "snapshots")?
            .get_key_value(root)?
            .0
            .as_str(),
    ];
    while let Some(key) = pending.pop() {
        if !seen.insert(key) {
            continue;
        }
        let body = &doc["snapshots"][key];
        if terminal(key, body)? || !graph::transitive(body).any(|name| name == peer) {
            continue;
        }
        for (group, name, raw) in graph::dep_edges(body) {
            if !required_only || group == "dependencies" {
                pending.push(instance(doc, name, raw.as_str()?)?);
            }
        }
    }
    Some(())
}
