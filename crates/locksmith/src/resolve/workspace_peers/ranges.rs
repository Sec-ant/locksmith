//! A native provider can be present under several parents. Before switching
//! an edge, compare what its corresponding consumers will actually load.
mod origin;
mod paths;

use std::collections::{HashMap, HashSet};

use crate::{
    PeerVersionMatching, Value,
    model::{graph, patch, pin, schema},
    peer,
    resolve::{locked_subtree::resolved, published::verified_peer_binding, required_peers},
};

use super::{Records, combined_snapshot_key};

pub(crate) struct RangePolicy<'a> {
    pub(crate) matching: PeerVersionMatching,
    pub(crate) rules: &'a crate::PeerRules,
    pub(crate) manifest: &'a dyn Fn(&str) -> Option<&'a Value>,
    pub(crate) bindings: &'a dyn Fn(usize, &str) -> Option<&'a graph::InstancePeers>,
    // Recovery can stage a different lock. The historical source of the
    // contract stays the original checked installation.
    pub(crate) original_candidate: Option<&'a crate::Lockfile>,
}

/// The only change to an existing record is the proposed parent slot.
#[derive(Clone, Copy)]
pub(super) struct Trial<'a> {
    pub(super) output: &'a Value,
    pub(super) additions: (&'a Records, &'a Records),
    pub(super) source: Option<usize>,
    pub(super) slot: (&'a str, &'a str, &'a str),
    pub(super) reference: &'a str,
    pub(super) provider: &'a str,
    pub(super) comparison: Option<(usize, &'a str)>,
}

pub(super) struct RangeChecks<'doc, 'policy> {
    policy: RangePolicy<'policy>,
    sources: [&'doc Value; 2],
    merger: peer::Merger<'doc>,
    original: Option<peer::Merger<'policy>>,
    added_by: HashMap<String, usize>,
}

impl<'doc, 'policy> RangeChecks<'doc, 'policy> {
    pub(super) fn new(docs: [&'doc Value; 3], policy: RangePolicy<'policy>) -> Self {
        let original = policy.original_candidate.map(|lock| {
            peer::Merger::from_locks(crate::DocumentKind::Project, [Some(lock), None, None])
        });
        Self {
            original,
            policy,
            sources: [docs[0], docs[1]],
            merger: peer::Merger::new(docs.map(Some)),
            added_by: HashMap::new(),
        }
    }

    pub(super) fn record_source(&mut self, additions: &Records, side: usize) {
        self.added_by
            .extend(additions.keys().map(|key| (key.clone(), side)));
    }

    pub(super) fn into_peer_updates(self) -> crate::lockfile::PeerUpdates {
        self.added_by
            .into_iter()
            .filter(|(_, side)| schema::is_v13(self.sources[*side]))
            .map(|(key, side)| {
                let peers = (self.policy.bindings)(side, &key).cloned();
                (key, peers)
            })
            .collect()
    }

    fn direct(&mut self, doc: &Value, side: usize, key: &str, name: &str, raw: &str) -> bool {
        if schema::is_v13(doc) {
            return (self.policy.bindings)(side, key).and_then(|r| r.get(name))
                == Some(&graph::PeerBinding::Direct);
        }
        verified_peer_binding(key, name, Some(raw), || {
            self.merger
                .recorded_bindings(side, key)
                .map(|b| (*b).clone())
        })
        .ok()
            == Some(true)
    }

    /// A donor, including the one chosen by assembly, must preserve the required
    /// bindings that both original consumers used on this importer path.
    pub(super) fn check(&mut self, trial: Trial<'_>) -> Result<(), String> {
        let mut rejection = None;
        if !self.violates(trial, None, &mut rejection, None) {
            return Ok(());
        }
        let (parent, field, alias) = trial.slot;
        let sources = [
            self.sources[0],
            self.policy
                .original_candidate
                .and_then(crate::Lockfile::project)
                .unwrap_or(self.sources[1]),
        ];
        let witnesses =
            paths::source_children(sources, trial.output, parent, field, alias, &|side, key| {
                self.bindings(side, key)
            });
        self.violates(trial, Some(&witnesses), &mut rejection, None);
        rejection.map_or(Ok(()), Err)
    }

    /// Keep the installation's required modules on a newly adopted caller
    /// path when one concrete provider slot accounts for the entire change.
    pub(super) fn prefer_installed(&mut self, output: &Value, edge: &super::Dispute<'_>) -> bool {
        let Some(native) = self.policy.original_candidate else {
            return false;
        };
        let installed = native.project().expect("installed project");
        let before = self.sources[0];
        let key = edge.key;
        let only_slot = |doc: &Value| {
            graph::matching_snapshot_edges(
                &doc["snapshots"][key],
                &installed["snapshots"][key],
                |group, name, old, next| old == next || (group, name) == (edge.group, edge.name),
            )
        };
        if installed["snapshots"][key][edge.group][edge.name] != edge.refs[1]
            || !crate::resolve::ordinary::shared::same_artifact([before, installed], key, key)
            || !only_slot(before)
            || !only_slot(output)
        {
            return false;
        }
        let mut scratch = String::new();
        let Some((old, new)) = resolved(before, edge.name, edge.refs[0], &mut scratch)
            .zip(resolved(installed, edge.name, edge.refs[1], &mut scratch))
        else {
            return false;
        };
        if !crate::resolve::ordinary::shared::same_artifact([before, installed], old, new) {
            return false;
        }
        let docs = [before, installed];
        let roots = [old, new];
        let mut lost = |side: usize| {
            let other = 1 - side;
            let empty = Records::new();
            self.violates(
                Trial {
                    output: docs[other],
                    additions: (&empty, &empty),
                    source: Some(other),
                    slot: (key, edge.group, edge.name),
                    reference: edge.refs[other],
                    provider: roots[other],
                    comparison: Some((side, edge.refs[side])),
                },
                None,
                &mut None,
                Some(side),
            )
        };
        lost(1)
            && !lost(0)
            && super::super::locked_subtree::immutable_in_project(
                native,
                output,
                new,
                &mut HashSet::from([key]),
                |k| self.bindings(2, k) == native.project_peer_selection(k),
            )
            && origin::new_caller([before, installed, output], key, &|side, k| {
                self.bindings(side, k)
            })
    }

    fn violates(
        &mut self,
        trial: Trial<'_>,
        witnesses: Option<&[paths::Witness<'_, '_>]>,
        rejection: &mut Option<String>,
        required_from: Option<usize>,
    ) -> bool {
        let Trial {
            output,
            additions: (snapshots, packages),
            source,
            slot: (parent, field, alias),
            reference,
            provider,
            comparison,
        } = trial;
        let docs = [
            self.sources[0],
            self.policy
                .original_candidate
                .and_then(crate::Lockfile::project)
                .unwrap_or(self.sources[1]),
        ];
        let (prior, old_ref) = comparison
            .map(|(side, raw)| {
                (
                    if required_from.is_some() {
                        docs[side]
                    } else {
                        self.sources[side]
                    },
                    raw,
                )
            })
            .unwrap_or_else(|| {
                (
                    output,
                    output["snapshots"][parent][field][alias]
                        .as_str()
                        .expect("disputed reference"),
                )
            });
        let mut scratch = String::new();
        let Some(old) = resolved(prior, alias, old_ref, &mut scratch) else {
            return false;
        };
        let mut pending: Vec<_> = match witnesses {
            Some(pairs) => pairs.iter().map(|&p| (old, provider, Some(p))).collect(),
            None => vec![(old, provider, None)],
        };
        let target = |name: &str, raw: &str| {
            let key = combined_snapshot_key(output, snapshots, name, raw);
            snapshots
                .get_key_value(&key)
                .map(|(key, _)| key.as_str())
                .or_else(|| {
                    graph::section(output, "snapshots")?
                        .get_key_value(&key)
                        .map(|(key, _)| key.as_str())
                })
        };
        let mut seen = HashSet::new();
        while let Some((previous, key, witness)) = pending.pop() {
            if previous == key || !seen.insert((previous, key, witness)) {
                continue;
            }
            let body = snapshots.get(key).unwrap_or(&output["snapshots"][key]);
            let side = required_from.map_or_else(
                || {
                    source
                        .filter(|_| snapshots.contains_key(key))
                        .or_else(|| self.added_by.get(key).copied())
                        .unwrap_or(2)
                },
                |side| 1 - side,
            );
            let edge = |group: &str, name: &str| {
                if key == parent && group == field && name == alias {
                    Some(reference)
                } else {
                    body[group][name].as_str()
                }
            };
            let release = pin::package_key(key);
            let package = |r: &str| packages.get(r).unwrap_or(&output["packages"][r]);
            let publication = package(release);
            let previous_body = &prior["snapshots"][previous];
            if release == pin::package_key(previous)
                && patch::hash_in_key(previous) == patch::hash_in_key(key)
                && publication["resolution"]["integrity"].is_string()
            {
                for (name, range) in graph::section(publication, "peerDependencies")
                    .into_iter()
                    .flatten()
                {
                    let raw = graph::SNAPSHOT_GROUPS
                        .into_iter()
                        .find_map(|g| edge(g, name));
                    let earlier = graph::dependency(previous_body, name).map(|(_, raw)| raw);
                    if earlier == raw
                        || raw.is_some()
                            && publication["peerDependenciesMeta"][name]["optional"] == true
                    {
                        continue;
                    }
                    // Only a verified native binding can witness a recovered
                    // module. An existing required provider also has to survive.
                    if let Some(from) = required_from
                        && (raw.is_some()
                            || publication["peerDependenciesMeta"][name]["optional"] == true
                            || !graph::same_package(publication, &prior["packages"][release])
                            || from == 1
                                && earlier.is_none_or(|r| {
                                    !self.source_direct(prior, from, previous, name, r)
                                }))
                    {
                        continue;
                    }
                    let range = range.as_str().expect("validated peer declaration");
                    if let Some(raw) = raw {
                        let record = target(name, raw).map(|k| {
                            let r = pin::package_key(k);
                            (r, package(r))
                        });
                        let rejected = self.provider(name, raw, record).is_some_and(|provider| {
                            required_peers::accepts(provider, range, self.policy.matching)
                                == Some(false)
                                && !self.policy.rules.allows_binding(
                                    pin::package_identity(release, publication),
                                    name,
                                    Some(raw),
                                    provider.parsed().as_ref(),
                                )
                        });
                        if !rejected || !self.direct(output, side, key, name, raw) {
                            continue;
                        }
                    } else if self.policy.rules.allows_binding(
                        pin::package_identity(release, publication),
                        name,
                        None,
                        None,
                    ) || schema::is_v13(output)
                        && self
                            .roles(required_from.is_some(), side, key)
                            .and_then(|r| r.get(name))
                            .is_some_and(|binding| binding.below().is_some())
                    {
                        continue;
                    }
                    if witness.is_none_or(|sources| {
                        self.source_consensus(
                            sources.keys,
                            key,
                            name,
                            range,
                            publication,
                            raw.is_none(),
                        )
                    }) {
                        if let Some(w) = witness {
                            let [left, right] = [0, 1].map(|i| {
                                let (_, pin) =
                                    graph::dependency(&docs[i]["snapshots"][w.keys[i]], name)
                                        .expect("verified source binding");
                                pin::package_key(pin)
                            });
                            let selected = raw.map_or("no binding", pin::package_key);
                            *rejection = Some(format!(
                                "importer {} reaches {release} with peer {name} {range}. The candidate selects {selected}. Its two source paths select {left} and {right}",
                                w.importer
                            ));
                        }
                        return true;
                    }
                }
            }
            let mut follow = |group: Option<&str>, name: &str, old_raw: &str, raw: &str| {
                if old_raw == raw {
                    return;
                }
                let Some((prev, next)) =
                    resolved(prior, name, old_raw, &mut scratch).zip(target(name, raw))
                else {
                    return;
                };
                let sources = if let Some(pair) = witness {
                    let Some(next) = paths::children(
                        docs,
                        pair.keys,
                        group,
                        name,
                        &|side, key| self.bindings(side, key),
                        &mut scratch,
                    ) else {
                        return;
                    };
                    Some(paths::Witness { keys: next, ..pair })
                } else {
                    None
                };
                pending.push((prev, next, sources));
            };
            for (group, name, raw) in graph::dep_edges(previous_body) {
                if let Some(proposed) = edge(group, name) {
                    follow(
                        Some(group),
                        name,
                        raw.as_str().expect("validated dependency reference"),
                        proposed,
                    );
                }
            }
            if schema::is_v13(output) {
                let previous_side = comparison.map_or_else(
                    || self.added_by.get(previous).copied().unwrap_or(2),
                    |(side, _)| side,
                );
                for (name, binding) in self
                    .roles(required_from.is_some(), previous_side, previous)
                    .into_iter()
                    .flatten()
                {
                    if let Some(raw) = binding.below()
                        && let Some(proposed) = self
                            .roles(required_from.is_some(), side, key)
                            .and_then(|b| b.get(name))
                            .and_then(graph::PeerBinding::below)
                    {
                        follow(None, name, raw, proposed);
                    }
                }
            }
        }
        false
    }

    fn roles(
        &self,
        recorded: bool,
        side: usize,
        key: &str,
    ) -> Option<&'policy graph::InstancePeers> {
        if recorded {
            self.bindings(side, key)
        } else {
            (self.policy.bindings)(side, key)
        }
    }

    fn bindings(&self, side: usize, key: &str) -> Option<&'policy graph::InstancePeers> {
        if side == 1
            && let Some(lock) = self.policy.original_candidate
        {
            return lock.peer_selections(crate::DocumentKind::Project)?.get(key);
        }
        let origin = if side == 2 {
            self.added_by.get(key).copied().unwrap_or(2)
        } else {
            side
        };
        (self.policy.bindings)(origin, key)
    }

    fn provider<'a>(
        &'a self,
        name: &'a str,
        raw: &str,
        record: Option<(&'a str, &'a Value)>,
    ) -> Option<graph::PeerProvider<'a>> {
        Some(if let Some(path) = raw.strip_prefix("link:") {
            graph::PeerProvider::from_manifest(
                name,
                (self.policy.manifest)(&graph::linked_importer(".", path)),
            )
        } else {
            let (release, package) = record?;
            graph::PeerProvider::from_snapshot(name, release, package, |id| {
                (self.policy.manifest)(id)
            })
        })
    }

    fn source_direct(
        &mut self,
        doc: &Value,
        side: usize,
        key: &str,
        name: &str,
        raw: &str,
    ) -> bool {
        if side != 1 || self.original.is_none() {
            return self.direct(doc, side, key, name, raw);
        }
        if schema::is_v13(doc) {
            return self.bindings(side, key).and_then(|m| m.get(name))
                == Some(&graph::PeerBinding::Direct);
        }
        let merger = self.original.as_mut().expect("original candidate");
        verified_peer_binding(key, name, Some(raw), || {
            merger.recorded_bindings(0, key).map(|b| (*b).clone())
        })
        .ok()
            == Some(true)
    }

    fn source_consensus(
        &mut self,
        keys: [&str; 2],
        proposed: &str,
        name: &str,
        range: &str,
        publication: &Value,
        missing: bool,
    ) -> bool {
        let release = pin::package_key(proposed);
        let mut scratch = String::new();
        let mut optional_provider = None;
        for (side, key) in keys.into_iter().enumerate() {
            let doc = if side == 1 {
                self.policy
                    .original_candidate
                    .and_then(crate::Lockfile::project)
                    .unwrap_or(self.sources[side])
            } else {
                self.sources[side]
            };
            let meta = &doc["packages"][release];
            if pin::package_key(key) != release
                || patch::hash_in_key(key) != patch::hash_in_key(proposed)
                || !publication["resolution"]["integrity"].is_string()
                || !graph::same_package(publication, meta)
                || meta["peerDependencies"][name].as_str() != Some(range)
            {
                return false;
            }
            let Some((_, raw)) = graph::dependency(&doc["snapshots"][key], name) else {
                return false;
            };
            let record = resolved(doc, name, raw, &mut scratch).map(|k| {
                let release = pin::package_key(k);
                (release, &doc["packages"][release])
            });
            let optional = publication["peerDependenciesMeta"][name]["optional"] == true;
            if optional {
                let identity = required_peers::instance(doc, ".", name, raw, &mut scratch)
                    .map(|instance| (instance, record.map(|(_, pkg)| &pkg["resolution"])));
                if identity.is_none()
                    || optional_provider.is_some() && identity != optional_provider
                {
                    return false;
                }
                optional_provider = identity;
            }
            // Both incoming sources can bind the required peer even when one
            // already reports a range warning. Removing it would also remove
            // the package the consumer actually loads.
            let bound_required = missing && !optional;
            let qualifies = if bound_required {
                required_peers::instance(doc, ".", name, raw, &mut scratch).is_some()
            } else {
                self.provider(name, raw, record)
                    .and_then(|p| required_peers::accepts(p, range, self.policy.matching))
                    == Some(true)
            };
            if !qualifies || !self.source_direct(doc, side, key, name, raw) {
                return false;
            }
        }
        true
    }
}
