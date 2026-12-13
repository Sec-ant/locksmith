//! Peer identities in normalized snapshots, shared by merge and v13 serialization.
use crate::{
    Value,
    model::{graph, pin, schema},
};
use std::{
    cell::OnceCell,
    collections::{BTreeSet, HashMap, HashSet},
};

pub(crate) fn peer_names<'a>(package: &'a Value, snapshot: &'a Value) -> BTreeSet<&'a str> {
    let mut names: BTreeSet<&'a str> = package
        .get("peerDependencies")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(n, _)| n.as_str())
        .collect();
    // A bound optional peer may have only an optional flag, no range.
    names.extend(
        schema::section(package, "peerDependenciesMeta")
            .into_iter()
            .flatten()
            .map(|(name, _)| name.as_str())
            .filter(|name| graph::dependency(snapshot, name).is_some()),
    );
    names.extend(super::transitive(snapshot));
    names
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
            let peers = peer_names(metadata, record);
            for name in peers {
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
