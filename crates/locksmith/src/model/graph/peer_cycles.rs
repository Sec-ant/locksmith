//! Peer identities in normalized snapshots, shared by merge and v13 serialization.
use crate::{
    Value,
    model::{graph, pin, schema},
};
use std::{
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
};

// The expanded graph alone cannot distinguish two aliases of one provider
// or identify a flattened transitive provider. v13 records these selections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PeerBinding {
    Direct,
    Below(String),
}

impl PeerBinding {
    pub(crate) fn below(&self) -> Option<&str> {
        match self {
            Self::Direct => None,
            Self::Below(reference) => Some(reference),
        }
    }
}

pub(crate) type InstancePeers = BTreeMap<String, PeerBinding>;
pub(crate) type PeerSelections = BTreeMap<String, InstancePeers>;

pub(crate) fn declares_peer(doc: &Value, package: &Value, name: &str) -> bool {
    package["peerDependencies"].get(name).is_some()
        || (package["peerDependenciesMeta"].get(name).is_some() && schema::is_v13(doc))
}

pub(crate) fn direct_peer_names<'a>(
    doc: &Value,
    package: &'a Value,
    snapshot: &'a Value,
) -> impl Iterator<Item = &'a str> {
    let ranges = schema::section(package, "peerDependencies");
    let declared = ranges.into_iter().flat_map(|r| r.keys());
    // Optional v13 peers can have a binding but no declared range.
    let without_range = schema::section(package, "peerDependenciesMeta")
        .filter(|_| schema::is_v13(doc))
        .into_iter()
        .flat_map(|m| m.keys())
        .filter(move |name| {
            ranges.is_none_or(|r| !r.contains_key(*name))
                && graph::dependency(snapshot, name).is_some()
        });
    declared.chain(without_range).map(String::as_str)
}

pub(crate) fn peer_names<'a>(
    doc: &Value,
    package: &'a Value,
    snapshot: &'a Value,
) -> BTreeSet<&'a str> {
    direct_peer_names(doc, package, snapshot)
        .chain(super::transitive(snapshot))
        .collect()
}

// pnpm flattens a peer on a name cycle for every consumer. When an
// alias closes a cycle only between concrete providers, flatten just the
// bindings inside that component, as in the v13 decoder.
struct Cycles<'a> {
    names: HashMap<&'a str, usize>,
    bindings: HashSet<(&'a str, &'a str, &'a str)>,
}

impl<'a> Cycles<'a> {
    fn new(doc: &'a Value) -> Self {
        let snapshots = graph::section(doc, "snapshots");
        let mut scratch = String::new();
        let mut edges = Vec::new();
        let mut names = Vec::new();
        let mut has_alias = false;
        for (key, record) in snapshots.into_iter().flatten() {
            let package = pin::package_key(key);
            let from = pin::package_parts(package).map_or(package, |p| p.0);
            let tokens = pin::context_tokens(key);
            let metadata = &doc["packages"][package];
            // A declaration without a provider does not close a name cycle,
            // even when the suffix is hashed and cannot be inspected.
            let bound = direct_peer_names(doc, metadata, record)
                .filter(|name| graph::dependency(record, name).is_some());
            for name in bound.chain(super::transitive(record)) {
                let provider = graph::dependency(record, name)
                    .and_then(|(_, value)| pin::SnapshotLocator::from_raw(value))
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
                    has_alias |= actual != name;
                    edges.push((key.as_str(), name, target));
                }
            }
        }
        let names = pin::peer_cycles(names.into_iter());
        let mut bindings = HashSet::new();
        if has_alias || !names.is_empty() {
            let components = pin::peer_cycles(edges.iter().map(|&(from, _, to)| (from, to)));
            for (from, name, to) in edges {
                if components
                    .get(from)
                    .is_some_and(|id| Some(id) == components.get(to))
                {
                    bindings.insert((from, name, to));
                }
            }
        }
        Self { names, bindings }
    }
}

#[derive(Default)]
pub(crate) struct PeerCycles<'a>(OnceCell<Cycles<'a>>);

impl<'a> PeerCycles<'a> {
    pub(crate) fn name(&self, doc: &'a Value, name: &str) -> bool {
        self.0
            .get_or_init(|| Cycles::new(doc))
            .names
            .contains_key(name)
    }

    pub(crate) fn binding(&self, doc: &'a Value, key: &str, name: &str, provider: &str) -> bool {
        self.0
            .get_or_init(|| Cycles::new(doc))
            .bindings
            .contains(&(key, name, provider))
    }

    pub(crate) fn flattens(&self, doc: &'a Value, key: &str, name: &str, provider: &str) -> bool {
        provider.contains('(') && (self.name(doc, name) || self.binding(doc, key, name, provider))
    }
}
