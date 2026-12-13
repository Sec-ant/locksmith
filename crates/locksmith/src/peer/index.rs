//! Shared release and workspace-link indexes for the input lockfiles.
use std::{cell::OnceCell, collections::HashMap, rc::Rc};

use crate::{LinkedPeerEncoding, Value, model::graph, model::pin, model::schema};

use super::{Merger, identity::link_peer_id};

pub(super) type WorkspaceLinks = HashMap<String, HashMap<String, Option<String>>>;

type ReleaseCandidates<'a> =
    HashMap<pin::PackageKey<&'a str>, Vec<(pin::SnapshotKey<&'a str>, &'a Value)>>;

// pnpm flattens a peer on a name cycle for every consumer. When an
// alias closes a cycle only between concrete providers, flatten just the
// bindings inside that component, as in the v13 decoder.
struct PeerCycles<'a> {
    names: HashMap<&'a str, usize>,
    bindings: std::collections::HashSet<(&'a str, &'a str, &'a str)>,
    aliases: std::collections::HashSet<(&'a str, &'a str)>,
}

impl<'a> PeerCycles<'a> {
    fn new(doc: &'a Value) -> Self {
        let snapshots = graph::section(doc, "snapshots");
        let mut scratch = String::new();
        let mut edges = Vec::new();
        let mut names = Vec::new();
        let mut aliases = std::collections::HashSet::new();
        for (key, record) in snapshots.into_iter().flatten() {
            let package = pin::package_key(key);
            let from = pin::package_parts(package).map_or(package, |p| p.0);
            let tokens = pin::context_tokens(key);
            let metadata = &doc["packages"][package];
            let mut peers = super::peer_names(metadata, record);
            // A bound optional peer may have only an optional flag, no range.
            peers.extend(
                schema::section(metadata, "peerDependenciesMeta")
                    .into_iter()
                    .flatten()
                    .map(|(name, _)| name.as_str())
                    .filter(|name| graph::dependency(record, name).is_some()),
            );
            for name in peers {
                let provider = ["dependencies", "optionalDependencies"]
                    .into_iter()
                    .find_map(|g| record[g][name].as_str())
                    .and_then(pin::SnapshotLocator::from_raw)
                    .and_then(|r| schema::resolve_snapshot_record(name, r, snapshots, &mut scratch))
                    .map(|(key, _)| key.into_str());
                let actual = provider.and_then(pin::package_parts).map_or(name, |p| p.0);
                if tokens
                    .as_ref()
                    .is_some_and(|list| !list.iter().any(|&(peer, _)| peer == actual))
                {
                    continue;
                }
                names.push((from, name));
                if let Some(target) = provider {
                    if actual != name {
                        aliases.insert((package, actual));
                    }
                    edges.push((key.as_str(), name, target));
                }
            }
        }
        let mut bindings = std::collections::HashSet::new();
        if !aliases.is_empty() {
            let components = pin::peer_cycles(edges.iter().map(|&(from, _, to)| (from, to)));
            for (from, name, to) in edges {
                if components
                    .get(from)
                    .is_some_and(|id| Some(id) == components.get(to))
                {
                    let consumer = pin::package_parts(pin::package_key(from))
                        .expect("snapshot key")
                        .0;
                    bindings.insert((consumer, name, to));
                    bindings.insert((consumer, name, pin::package_key(to)));
                }
            }
        }
        Self {
            names: pin::peer_cycles(names.into_iter()),
            bindings,
            aliases,
        }
    }
}

pub(crate) struct PeerIndex<'a> {
    pub(super) documents: [Option<&'a Value>; 4],
    candidates: OnceCell<ReleaseCandidates<'a>>,
    links: [OnceCell<WorkspaceLinks>; 4],
    cyclic: [OnceCell<PeerCycles<'a>>; 4],
}

impl<'a> PeerIndex<'a> {
    pub(crate) fn new(documents: [Option<&'a Value>; 4]) -> Rc<Self> {
        Rc::new(Self {
            documents,
            candidates: OnceCell::new(),
            links: Default::default(),
            cyclic: Default::default(),
        })
    }

    fn candidates(&self) -> &ReleaseCandidates<'a> {
        self.candidates.get_or_init(|| {
            let mut candidates = ReleaseCandidates::new();
            for document in self.documents.into_iter().flatten() {
                for (key, body) in graph::section(document, "snapshots").into_iter().flatten() {
                    let snapshot = pin::SnapshotKey::from_record(key);
                    candidates
                        .entry(snapshot.package())
                        .or_default()
                        .push((snapshot, body));
                }
            }
            candidates
        })
    }

    pub(super) fn cyclic(&self, side: usize, key: &str, name: &str, provider: &str) -> bool {
        let cycles = |i: usize| {
            self.cyclic[i].get_or_init(|| PeerCycles::new(self.documents[i].expect("peer source")))
        };
        if cycles(side).names.contains_key(name) {
            return true;
        }
        // The selected provider can come from a different input than the consumer.
        let consumer = pin::package_parts(pin::package_key(key))
            .expect("snapshot key")
            .0;
        let exact = self
            .documents
            .iter()
            .flatten()
            .any(|doc| doc["snapshots"].get(provider).is_some());
        // When both versions change, a newly composed provider has no exact
        // input instance. Use the cycle witnessed for that provider release.
        let selected = if exact {
            provider
        } else {
            pin::package_key(provider)
        };
        self.documents.iter().enumerate().any(|(i, doc)| {
            doc.is_some_and(|d| d["packages"].get(pin::package_key(provider)).is_some())
                && (cycles(i).bindings.contains(&(consumer, name, selected))
                    || (!exact && cycles(i).aliases.contains(&(selected, consumer))))
        })
    }

    pub(super) fn links(&self, side: usize) -> &WorkspaceLinks {
        self.links[side].get_or_init(|| {
            let mut links = WorkspaceLinks::new();
            for (_, body) in self.documents[side]
                .and_then(|doc| graph::section(doc, "snapshots"))
                .into_iter()
                .flatten()
            {
                for group in ["dependencies", "optionalDependencies"] {
                    for (name, value) in graph::section(body, group).into_iter().flatten() {
                        let Some(reference) = pin::SnapshotReference::from_record(value) else {
                            continue;
                        };
                        let Some(path) = reference.link_path() else {
                            continue;
                        };
                        for encoding in [LinkedPeerEncoding::Filename, LinkedPeerEncoding::Path] {
                            links
                                .entry(name.clone())
                                .or_default()
                                .entry(link_peer_id(path, encoding))
                                .and_modify(|old| {
                                    if old.as_deref() != Some(reference.as_str()) {
                                        *old = None;
                                    }
                                })
                                .or_insert_with(|| Some(reference.as_str().into()));
                        }
                    }
                }
            }
            links
        })
    }
}

impl<'a> Merger<'a> {
    pub(crate) fn has_release(&self, key: &str) -> bool {
        self.has_release_typed(pin::PackageKey::from_record(key))
    }

    pub(crate) fn has_release_typed(&self, key: pin::PackageKey<&str>) -> bool {
        self.release_candidates(key).is_some()
    }

    pub(super) fn release_candidates(
        &self,
        key: pin::PackageKey<&str>,
    ) -> Option<&[(pin::SnapshotKey<&'a str>, &'a Value)]> {
        self.index.candidates().get(key.as_str()).map(Vec::as_slice)
    }

    pub(crate) fn locked_instances_typed<'b>(
        &'b self,
        side: usize,
        release: pin::PackageKey<&str>,
    ) -> impl Iterator<Item = pin::SnapshotKey<&'a str>> + 'b + use<'a, 'b> {
        let snapshots = self.documents[side].and_then(|d| graph::section(d, "snapshots"));
        self.release_candidates(release)
            .into_iter()
            .flatten()
            .filter_map(move |&(key, record)| {
                snapshots?
                    .get(key.as_str())
                    .filter(|v| std::ptr::eq(*v, record))
                    .map(|_| key)
            })
    }

    pub(crate) fn locked_instances(
        &self,
        side: usize,
        release: &str,
    ) -> impl Iterator<Item = &'a str> + '_ {
        self.locked_instances_typed(side, pin::PackageKey::from_record(release))
            .map(pin::SnapshotKey::into_str)
    }

    pub(crate) fn typed_snapshot_key(
        &self,
        name: &str,
        reference: pin::SnapshotLocator<'_>,
    ) -> pin::SnapshotKey<String> {
        self.resolve_snapshot_key(name, reference.as_str())
    }

    pub(crate) fn snapshot_key(&self, name: &str, reference: &str) -> String {
        self.resolve_snapshot_key(name, reference).into_string()
    }

    fn resolve_snapshot_key(&self, name: &str, reference: &str) -> pin::SnapshotKey<String> {
        let exists = |key: &str| {
            self.has_generated(key)
                || self
                    .documents
                    .iter()
                    .flatten()
                    .any(|doc| doc["snapshots"].get(key).is_some())
        };
        pin::SnapshotKey::resolve(name, reference, exists)
    }
}

#[cfg(test)]
mod identity_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn release_index_separates_instances_and_uses_their_recorded_source() {
        let base = json!({"snapshots":{
            "provider@1.0.0(host@1.0.0)":{},
            "provider@1.0.0(host@2.0.0)":{}
        }});
        let donor = json!({"snapshots":{
            "provider@1.0.0(host@2.0.0)":{},
            "provider@1.0.0(patch_hash=abc)(host@3.0.0)":{}
        }});
        let merger = Merger::new([Some(&base), Some(&donor), None]);
        let release = pin::PackageKey::from_record("provider@1.0.0");
        assert!(merger.has_release_typed(release));
        assert!(!merger.has_release_typed(pin::PackageKey::from_record("provider@2.0.0")));
        for (side, expected) in [
            (
                0,
                ["provider@1.0.0(host@1.0.0)", "provider@1.0.0(host@2.0.0)"],
            ),
            (
                1,
                [
                    "provider@1.0.0(host@2.0.0)",
                    "provider@1.0.0(patch_hash=abc)(host@3.0.0)",
                ],
            ),
        ] {
            assert_eq!(
                merger
                    .locked_instances_typed(side, release)
                    .map(pin::SnapshotKey::into_str)
                    .collect::<Vec<_>>(),
                expected
            );
        }
        let locator = pin::SnapshotLocator::from_raw("provider@1.0.0(host@2.0.0)").unwrap();
        assert_eq!(
            merger.typed_snapshot_key("alias", locator).as_str(),
            locator.as_str()
        );
    }
}
