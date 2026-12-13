//! Shared release and workspace-link indexes for the input lockfiles.
use std::{cell::OnceCell, collections::HashMap, rc::Rc};

use crate::{LinkedPeerEncoding, Value, model::graph, model::pin};

use super::{Merger, identity::link_peer_id};

pub(super) type WorkspaceLinks = HashMap<String, HashMap<String, Option<String>>>;

type ReleaseCandidates<'a> =
    HashMap<pin::PackageKey<&'a str>, Vec<(pin::SnapshotKey<&'a str>, &'a Value)>>;

pub(crate) struct PeerIndex<'a> {
    pub(super) documents: [Option<&'a Value>; 4],
    candidates: OnceCell<ReleaseCandidates<'a>>,
    links: [OnceCell<WorkspaceLinks>; 4],
    cyclic: [OnceCell<std::collections::HashSet<&'a str>>; 4],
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

    pub(super) fn cyclic(&self, side: usize, doc: &'a Value, name: &str) -> bool {
        self.cyclic[side]
            .get_or_init(|| {
                let records = graph::section(doc, "snapshots").into_iter().flatten();
                pin::cyclic_peer_names(records.flat_map(|(key, record)| {
                    let package = pin::package_key(key);
                    let from = pin::package_parts(package).map_or(package, |p| p.0);
                    let tokens = pin::context_tokens(key);
                    super::peer_names(&doc["packages"][package], record)
                        .into_iter()
                        .filter(move |&n| {
                            tokens
                                .as_ref()
                                .is_none_or(|list| list.iter().any(|&(peer, _)| peer == n))
                        })
                        .map(move |n| (from, n))
                }))
            })
            .contains(name)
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
