//! Reconcile existing dependency instances, preserving their package identity.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    rc::Rc,
};

use crate::{LinkedPeerEncoding, Value, model::graph};

mod bindings;
mod context;
mod exact;
mod identity;
mod index;
mod providers;
pub(crate) mod range;
mod rebind;
mod rules;
mod three_way;

pub(crate) use bindings::optional_requirement;
use bindings::{BindingGraph, Bindings, ConstructedBindings};
pub(crate) use exact::same_binding;
pub(crate) use identity::{
    context as explicit_bindings, matches_bindings, root_provider, token_matches,
};
pub(crate) use index::PeerIndex;
use index::WorkspaceLinks;
pub(crate) use providers::{
    BindingName, alias_version_order, bound_reference, canonical_binding, canonical_providers,
    file_alias_needs_witness, importer_providers, importer_providers_from, importer_scope,
    peer_provider_subset, snapshot_binding,
};
pub(crate) use rebind::same_releases;

struct Origin {
    side: usize,
    original: String,
    bindings: Rc<BTreeMap<String, String>>,
}

struct SavedRecord {
    key: String,
    body: Option<Value>,
    origin: Option<Origin>,
}

type Triple = (String, String, String);
type BindingCandidates = BTreeMap<String, BTreeSet<String>>;

pub(crate) struct Merger<'a> {
    documents: [Option<&'a Value>; 4],
    cache: HashMap<Triple, Option<String>>,
    active: HashSet<Triple>,
    rebinding: HashSet<String>,
    generated: BTreeMap<String, Value>,
    bindings: HashMap<(usize, String), Option<Bindings>>,
    misses: HashMap<(usize, String), HashSet<Vec<Option<String>>>>,
    constructed: HashMap<(usize, String), ConstructedBindings>,
    binding_graphs: [BindingGraph<'a>; 4],
    index: Rc<PeerIndex<'a>>,
    preferred_sources: Option<[usize; 4]>,
    dedupe_peers: bool,
    linked_peer_encoding: Option<LinkedPeerEncoding>,
    origins: HashMap<String, Origin>,
    previous_bindings: HashMap<String, Rc<BTreeMap<String, String>>>,
    provisional: Option<Vec<SavedRecord>>,
}

impl<'a> Merger<'a> {
    pub fn new([base, ours, theirs]: [Option<&'a Value>; 3]) -> Self {
        Self::with_index(PeerIndex::new([base, ours, theirs, None]))
    }

    pub(crate) fn from_locks(
        kind: crate::DocumentKind,
        locks: [Option<&'a crate::Lockfile>; 3],
    ) -> Self {
        let mut merger = Self::new(locks.map(|lock| lock.and_then(|l| l.document(kind))));
        merger.use_selections(locks.map(|lock| lock.and_then(|l| l.peer_selections(kind))));
        merger
    }

    pub(crate) fn with_index(index: Rc<PeerIndex<'a>>) -> Self {
        let documents = index.documents;
        Self {
            preferred_sources: None,
            dedupe_peers: false,
            linked_peer_encoding: None,
            documents,
            index,
            bindings: HashMap::new(),
            misses: HashMap::new(),
            constructed: HashMap::new(),
            binding_graphs: Default::default(),
            cache: HashMap::new(),
            active: HashSet::new(),
            rebinding: HashSet::new(),
            generated: BTreeMap::new(),
            origins: HashMap::new(),
            previous_bindings: HashMap::new(),
            provisional: None,
        }
    }

    pub(crate) fn use_selections(
        &mut self,
        tables: [Option<&'a crate::model::graph::PeerSelections>; 3],
    ) {
        for (graph, table) in self.binding_graphs.iter_mut().zip(tables) {
            graph.selections = table;
        }
    }

    pub(crate) fn selected_peers(
        &self,
        side: usize,
        key: &str,
    ) -> Option<graph::SelectedPeers<'a>> {
        let table = self.binding_graphs[side].selections?;
        Some(graph::SelectedPeers {
            snapshot: self.documents[side]?["snapshots"].get(key)?,
            bindings: table.get(key),
        })
    }

    pub(crate) fn origin_side(&self, key: &str) -> Option<usize> {
        self.origins.get(key).map(|origin| origin.side)
    }

    /// Recover v13 peer selections from the bindings recorded while rebuilding
    /// each instance, preserving Direct/Below roles already present in the
    /// output. Only keys whose bindings were resolved have an origin entry.
    pub(crate) fn selection_updates(
        &self,
        doc: &Value,
        current: Option<&graph::PeerSelections>,
    ) -> graph::PeerSelections {
        let Some(snapshots) = graph::section(doc, "snapshots") else {
            return graph::PeerSelections::new();
        };
        let mut table = graph::PeerSelections::new();
        for (key, origin) in &self.origins {
            let Some(snapshot) = snapshots.get(key) else {
                continue;
            };
            let existing = current.and_then(|table| table.get(key));
            let mut peers = existing.cloned().unwrap_or_default();
            for (name, value) in origin.bindings.iter() {
                let binding = match existing.and_then(|peers| peers.get(name)) {
                    Some(graph::PeerBinding::Below(_)) => graph::PeerBinding::Below(value.clone()),
                    Some(graph::PeerBinding::Direct) => graph::PeerBinding::Direct,
                    None if graph::transitive(snapshot).any(|peer| peer == name) => {
                        graph::PeerBinding::Below(value.clone())
                    }
                    None if graph::dependency(snapshot, name).is_some() => {
                        graph::PeerBinding::Direct
                    }
                    None => continue,
                };
                peers.insert(name.clone(), binding);
            }
            table.extend((!peers.is_empty()).then_some((key.clone(), peers)));
        }
        table
    }

    pub(crate) fn has_generated(&self, key: &str) -> bool {
        self.generated.contains_key(key)
    }

    pub(crate) fn rebound_snapshot(&self, key: &str) -> Option<(usize, &Value)> {
        let body = self.generated.get(key)?;
        Some((
            self.origin_side(key).expect("rebound instance origin"),
            body,
        ))
    }

    pub(crate) fn take_generated(&mut self) -> BTreeMap<String, Value> {
        std::mem::take(&mut self.generated)
    }

    pub(crate) fn into_generated(self) -> BTreeMap<String, Value> {
        self.generated
    }

    pub(crate) fn into_rebound_records(self) -> impl Iterator<Item = (String, (usize, Value))> {
        self.generated.into_iter().map(move |(key, record)| {
            let side = self.origins[&key].side;
            (key, (side, record))
        })
    }

    pub(crate) fn origin_key<'k>(&'k self, key: &'k str) -> &'k str {
        self.origins.get(key).map_or(key, |origin| &origin.original)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn selection_updates_preserve_roles_and_skip_unrelated_bindings() {
        let doc = json!({
            "lockfileVersion": "13.0",
            "packages": {},
            "snapshots": {
                "parent@1.0.0(widget@1.0.0)": {
                    "dependencies": {"child": "1.0.0"},
                    "transitivePeerDependencies": ["widget"]
                },
                "new@1.0.0": {
                    "dependencies": {"engine": "2.0.0"},
                    "transitivePeerDependencies": ["widget"]
                },
                "child@1.0.0": {"dependencies": {"engine": "2.0.0"}},
                "engine@2.0.0": {}
            }
        });
        let current = graph::PeerSelections::from([(
            "parent@1.0.0(widget@1.0.0)".to_owned(),
            graph::InstancePeers::from([
                (
                    "widget".to_owned(),
                    graph::PeerBinding::Below("1.0.0(engine@1.0.0)".to_owned()),
                ),
                ("engine".to_owned(), graph::PeerBinding::Direct),
            ]),
        )]);
        let mut merger = Merger::new([Some(&doc), None, None]);
        merger.record_context(
            0,
            "missing@1.0.0",
            "missing@1.0.0",
            BTreeMap::from([("engine".to_owned(), "2.0.0".to_owned())]),
        );
        merger.record_context(
            0,
            "parent@1.0.0(widget@1.0.0)",
            "parent@1.0.0(widget@1.0.0)",
            BTreeMap::from([
                ("widget".to_owned(), "1.0.0(engine@2.0.0)".to_owned()),
                ("engine".to_owned(), "2.0.0".to_owned()),
                ("unused".to_owned(), "9.0.0".to_owned()),
            ]),
        );
        merger.record_context(
            0,
            "new@1.0.0",
            "new@1.0.0",
            BTreeMap::from([
                ("widget".to_owned(), "1.0.0(engine@2.0.0)".to_owned()),
                ("engine".to_owned(), "2.0.0".to_owned()),
                ("unused".to_owned(), "9.0.0".to_owned()),
            ]),
        );
        merger.record_context(0, "engine@2.0.0", "engine@2.0.0", BTreeMap::new());
        let updates = merger.selection_updates(&doc, Some(&current));
        assert_eq!(
            updates["parent@1.0.0(widget@1.0.0)"]["widget"],
            graph::PeerBinding::Below("1.0.0(engine@2.0.0)".to_owned())
        );
        assert_eq!(
            updates["parent@1.0.0(widget@1.0.0)"]["engine"],
            graph::PeerBinding::Direct
        );
        assert_eq!(
            updates["new@1.0.0"]["widget"],
            graph::PeerBinding::Below("1.0.0(engine@2.0.0)".to_owned())
        );
        assert_eq!(updates["new@1.0.0"]["engine"], graph::PeerBinding::Direct);
        assert!(!updates.contains_key("missing@1.0.0"));
        assert!(!updates.contains_key("engine@2.0.0"));
    }
}
