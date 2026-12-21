//! Ownership is reachability from importer snapshot edges, not workspace links.
use std::collections::{BTreeSet, HashMap, HashSet};

use petgraph::graph::{DiGraph, NodeIndex};

use super::{CondensedReachability, for_each_reference, reachable_snapshots_from, section};
use crate::{
    DocumentKind, Value,
    model::{
        pin::{self, SnapshotLocator},
        schema::resolve_snapshot_record,
    },
};

/// Visit the owners of the requested graph identities. Forward walks avoid
/// indexing an entire document for small or dense queries; reverse walks share
/// the edge lookup across many importers when only a few targets are disputed.
pub(crate) fn for_each_snapshot_owner<'doc, 'target>(
    document: &'doc Value,
    targets: &BTreeSet<&'target str>,
    mut visit: impl FnMut(&'target str, &'doc str),
) {
    let Some(importers) = section(document, "importers") else {
        return;
    };
    if targets.is_empty() || importers.is_empty() {
        return;
    }
    if !prefer_index(document, importers) {
        for (id, record) in importers {
            for key in reachable_snapshots_from(document, [(id, record)]) {
                if let Some(&target) = targets.get(key.into_str()) {
                    visit(target, id);
                }
            }
        }
        return;
    }
    SourceIndex::indexed(document).visit(targets, visit);
}

/// In addition to query cardinality, probe a few evenly spaced roots. A
/// shallow/disjoint graph may be cheaper to walk forward even with many roots.
/// The factor accounts for building and walking the extra reverse edge index.
fn prefer_index(document: &Value, importers: &serde_json::Map<String, Value>) -> bool {
    if importers.len() < 64 {
        return false;
    }
    let snapshots = section(document, "snapshots").map_or(0, serde_json::Map::len);
    const SAMPLES: usize = 4;
    let stride = importers.len().div_ceil(SAMPLES);
    let (visited, samples) = importers.iter().step_by(stride).fold(
        (0usize, 0usize),
        |(visited, samples), (id, record)| {
            (
                visited.saturating_add(reachable_snapshots_from(document, [(id, record)]).len()),
                samples + 1,
            )
        },
    );
    visited.saturating_mul(importers.len()) > snapshots.saturating_mul(samples).saturating_mul(4)
}

/// Resolve exactly the edges reachable from importer roots. The same typed
/// reference resolution as forward traversal determines graph identities.
fn record_edges<'doc>(
    snapshots: Option<&'doc serde_json::Map<String, Value>>,
    source: &str,
    key: &'doc str,
    record: &'doc Value,
    scratch: &mut String,
    ignored: &mut Vec<crate::ValidationIssue>,
    mut visit: impl FnMut(&'doc str, &'doc str),
) {
    for_each_reference(
        record,
        DocumentKind::Project,
        source,
        key,
        source == "importers",
        ignored,
        |_, name, reference, _| {
            if let Some((child, _)) = SnapshotLocator::from_raw(reference)
                .and_then(|locator| resolve_snapshot_record(name, locator, snapshots, scratch))
            {
                visit(name, child.into_str());
            }
        },
    );
    ignored.clear();
}

#[cfg(test)]
fn reverse_owners<'doc, 'target>(
    document: &'doc Value,
    targets: &BTreeSet<&'target str>,
    visit: impl FnMut(&'target str, &'doc str),
) {
    ReverseOwners::new(document).visit(targets, visit);
}

pub(crate) struct ReverseOwners<'doc> {
    document: &'doc Value,
    parents: HashMap<&'doc str, Vec<&'doc str>>,
    roots: HashMap<&'doc str, Vec<&'doc str>>,
    nodes: HashSet<&'doc str>,
    budget: usize,
}

impl<'doc> ReverseOwners<'doc> {
    pub(crate) fn parents_of(&self, key: &str) -> impl Iterator<Item = &'doc str> + '_ {
        self.parents.get(key).into_iter().flatten().copied()
    }

    pub(crate) fn importers_of(&self, key: &str) -> impl Iterator<Item = &'doc str> + '_ {
        self.roots.get(key).into_iter().flatten().copied()
    }

    pub(crate) fn with_selections(
        document: &'doc Value,
        selections: Option<&'doc super::PeerSelections>,
    ) -> Self {
        Self::from_roots(
            document,
            section(document, "importers"),
            |_, _| true,
            selections,
            None,
        )
    }

    /// Include callers in disconnected snapshot branches when deciding whether
    /// deleting a physical record would change any retained reference.
    pub(crate) fn including_orphans(
        document: &'doc Value,
        selections: Option<&'doc super::PeerSelections>,
    ) -> Self {
        Self::from_roots(
            document,
            section(document, "importers"),
            |_, _| true,
            selections,
            section(document, "snapshots"),
        )
    }

    fn new(document: &'doc Value) -> Self {
        Self::through(document, |_, _| true)
    }

    pub(crate) fn through(document: &'doc Value, include: impl Fn(&str, &str) -> bool) -> Self {
        Self::from_roots(
            document,
            section(document, "importers"),
            include,
            None,
            None,
        )
    }

    fn from_roots(
        document: &'doc Value,
        importers: Option<&'doc serde_json::Map<String, Value>>,
        include: impl Fn(&str, &str) -> bool,
        selections: Option<&'doc super::PeerSelections>,
        snapshot_roots: Option<&'doc serde_json::Map<String, Value>>,
    ) -> Self {
        let snapshots = section(document, "snapshots");
        let mut roots: HashMap<&str, Vec<&str>> = HashMap::new();
        let mut parents: HashMap<&str, Vec<&str>> = HashMap::new();
        let mut nodes = HashSet::new();
        let mut pending = Vec::new();
        let mut scratch = String::new();
        let mut ignored = Vec::new();
        let mut root_edges = 0usize;
        let mut edges = 0usize;
        if let Some(records) = snapshot_roots {
            for key in records.keys() {
                nodes.insert(key.as_str());
                pending.push(key.as_str());
            }
        }
        for (id, record) in importers.into_iter().flatten() {
            record_edges(
                snapshots,
                "importers",
                id,
                record,
                &mut scratch,
                &mut ignored,
                |_, child| {
                    roots.entry(child).or_default().push(id);
                    root_edges = root_edges.saturating_add(1);
                    if nodes.insert(child) {
                        pending.push(child);
                    }
                },
            );
        }
        while let Some(key) = pending.pop() {
            let record = &snapshots.expect("resolved snapshot map")[key];
            let mut add = |alias: &str, child: &'doc str| {
                if !include(key, alias) {
                    return;
                }
                parents.entry(child).or_default().push(key);
                edges = edges.saturating_add(1);
                if nodes.insert(child) {
                    pending.push(child);
                }
            };
            record_edges(
                snapshots,
                "snapshots",
                key,
                record,
                &mut scratch,
                &mut ignored,
                &mut add,
            );
            for (name, binding) in selections
                .and_then(|table| table.get(key))
                .into_iter()
                .flatten()
            {
                if let super::PeerBinding::Below(raw) = binding
                    && let Some((child, _)) = SnapshotLocator::from_raw(raw)
                        .and_then(|r| resolve_snapshot_record(name, r, snapshots, &mut scratch))
                {
                    add(name, child.into_str());
                }
            }
        }
        let words = importers.map_or(0, |roots| roots.len().div_ceil(u64::BITS as usize));
        let budget = nodes
            .len()
            .saturating_add(edges)
            .saturating_mul(words + 2)
            .saturating_add(root_edges);
        Self {
            document,
            parents,
            roots,
            nodes,
            budget,
        }
    }

    /// Find the nearest matching provider on every live path. A parent can
    /// supply itself. Disagreement or an unbound importer precludes a rewrite.
    pub(crate) fn agreed_provider(
        &self,
        key: &'doc str,
        name: &str,
        release: &str,
    ) -> Option<&'doc str> {
        let snapshots = section(self.document, "snapshots");
        let mut scratch = String::new();
        let mut resolve = |raw: &str| {
            let locator = SnapshotLocator::from_raw(raw)?;
            let (key, _) = resolve_snapshot_record(name, locator, snapshots, &mut scratch)?;
            (pin::package_key(key.into_str()) == release).then_some(key.into_str())
        };
        let mut selected = None;
        let mut agree =
            |candidate: &'doc str| (*selected.get_or_insert(candidate) == candidate).then_some(());
        let mut seen = HashSet::new();
        let mut pending = vec![key];
        while let Some(current) = pending.pop() {
            if !seen.insert(current) {
                continue;
            }
            for &id in self.roots.get(current).into_iter().flatten() {
                let importer = &self.document["importers"][id];
                let raw = super::DEPENDENCIES
                    .into_iter()
                    .find_map(|group| importer[group][name]["version"].as_str())?;
                agree(resolve(raw)?)?;
            }
            for &parent in self.parents.get(current).into_iter().flatten() {
                let record = &self.document["snapshots"][parent];
                let target = match super::dependency(record, name) {
                    Some((_, raw)) => resolve(raw),
                    None => (pin::package_key(parent) == release
                        && pin::package_parts(release).is_some_and(|p| p.0 == name))
                    .then_some(parent),
                };
                if let Some(candidate) = target {
                    agree(candidate)?;
                } else {
                    pending.push(parent);
                }
            }
        }
        selected
    }

    /// Compare bounded, sampled ancestor work for the actual requested
    /// targets with condensation and one propagation per importer word.
    /// The sampling work is capped by the estimated batched work and never
    /// traverses unrelated descendants or multiplies by every importer.
    fn prefers_batch(&self, document: &Value, targets: &BTreeSet<&str>) -> bool {
        let words = section(document, "importers")
            .map_or(0, |roots| roots.len().div_ceil(u64::BITS as usize));
        if targets.len() <= words + 2 {
            return false;
        }
        let stride = targets.len().div_ceil(4);
        let budget = self.budget / targets.len();
        let mut sampled_dense = false;
        let mut visited = HashSet::new();
        let mut pending = Vec::new();
        for &target in targets.iter().step_by(stride) {
            let mut work = 0usize;
            visited.clear();
            pending.clear();
            pending.push(target);
            while let Some(key) = pending.pop() {
                if !visited.insert(key) {
                    continue;
                }
                let parents = self.parents.get(key).map_or(&[][..], Vec::as_slice);
                let owners = self.roots.get(key).map_or(&[][..], Vec::as_slice);
                work = work
                    .saturating_add(1)
                    .saturating_add(parents.len())
                    .saturating_add(owners.len());
                if work > budget {
                    // One deep target can coexist with many independent leaves.
                    // The actual reverse walk still switches at its total budget.
                    if sampled_dense {
                        return true;
                    }
                    sampled_dense = true;
                    break;
                }
                pending.extend(parents.iter().copied());
            }
        }
        false
    }

    #[cfg(test)]
    fn visit<'target>(
        &self,
        targets: &BTreeSet<&'target str>,
        visit: impl FnMut(&'target str, &'doc str),
    ) {
        self.visit_budgeted(targets, self.budget, &Default::default(), visit);
    }

    fn visit_budgeted<'target>(
        &self,
        targets: &BTreeSet<&'target str>,
        budget: usize,
        batched: &std::cell::OnceCell<BatchedOwners<'doc>>,
        mut visit: impl FnMut(&'target str, &'doc str),
    ) {
        let mut visited = HashSet::new();
        let mut pending = Vec::new();
        let mut emitted = HashSet::new();
        let mut work = 0usize;
        for &target in targets {
            visited.clear();
            emitted.clear();
            pending.clear();
            pending.push(target);
            while let Some(key) = pending.pop() {
                if !visited.insert(key) {
                    continue;
                }
                let parents = self.parents.get(key).map_or(&[][..], Vec::as_slice);
                let owners = self.roots.get(key).map_or(&[][..], Vec::as_slice);
                work = work
                    .saturating_add(1)
                    .saturating_add(parents.len())
                    .saturating_add(owners.len());
                if work > budget {
                    // No owners of the current target have yet been emitted.
                    // Finish it and every later target via one batched traversal.
                    let remaining = targets.range(target..).copied().collect();
                    batched
                        .get_or_init(|| BatchedOwners::from_reverse(self.document, self))
                        .visit(&remaining, visit);
                    return;
                }
                emitted.extend(owners.iter().copied());
                pending.extend(parents.iter().copied());
            }
            for &id in &emitted {
                visit(target, id);
            }
        }
    }
}

/// Propagate importer membership through the condensed snapshot graph, one
/// word of importer identities at a time. This handles cycles without a
/// fixpoint loop and uses O(vertices + edges + importers) working memory.
#[cfg(test)]
fn batched_owners<'doc, 'target>(
    document: &'doc Value,
    targets: &BTreeSet<&'target str>,
    visit: impl FnMut(&'target str, &'doc str),
) {
    BatchedOwners::from_reverse(document, &ReverseOwners::new(document)).visit(targets, visit);
}

struct BatchedOwners<'doc> {
    nodes: HashMap<&'doc str, NodeIndex>,
    reachability: CondensedReachability,
    roots: Vec<(&'doc str, Vec<NodeIndex>)>,
}

impl<'doc> BatchedOwners<'doc> {
    fn from_reverse(_document: &'doc Value, reverse: &ReverseOwners<'doc>) -> Self {
        let mut graph = DiGraph::<(), ()>::new();
        let nodes: HashMap<_, _> = reverse
            .nodes
            .iter()
            .map(|&key| (key, graph.add_node(())))
            .collect();
        // Reuse the exact typed edges already resolved for the cost
        // estimate instead of traversing and resolving the document again.
        for (&child, parents) in &reverse.parents {
            for parent in parents {
                graph.add_edge(nodes[parent], nodes[child], ());
            }
        }
        let reachability = CondensedReachability::new(&graph);
        let mut roots: HashMap<&str, Vec<NodeIndex>> = HashMap::new();
        for (&child, owners) in &reverse.roots {
            for &id in owners {
                roots.entry(id).or_default().push(nodes[child]);
            }
        }
        let roots: Vec<_> = roots.into_iter().collect();
        Self {
            nodes,
            reachability,
            roots,
        }
    }

    fn visit<'target>(
        &self,
        targets: &BTreeSet<&'target str>,
        mut visit: impl FnMut(&'target str, &'doc str),
    ) {
        let reachability = &self.reachability;
        let targets: Vec<_> = targets
            .iter()
            .filter_map(|&key| {
                self.nodes
                    .get(key)
                    .map(|node| (key, reachability.component(*node)))
            })
            .collect();
        let mut masks = reachability.masks();
        for chunk in self.roots.chunks(u64::BITS as usize) {
            masks.fill(0);
            for (bit, (_, nodes)) in chunk.iter().enumerate() {
                for node in nodes {
                    masks[reachability.component(*node)] |= 1u64 << bit;
                }
            }
            reachability.propagate(&mut masks);
            for &(key, id) in &targets {
                let mut mask = masks[id];
                while mask != 0 {
                    let bit = mask.trailing_zeros() as usize;
                    visit(key, chunk[bit].0);
                    mask &= mask - 1;
                }
            }
        }
    }
}

/// Immutable sources may be queried repeatedly as adoption exposes new
/// disputes. Retain only the graph index, not ownership for unseen targets.
/// The staged graph continues to use the one-shot adaptive walk above.
pub(crate) struct SourceOwnership<'doc> {
    document: &'doc Value,
    selected_importers: Option<&'doc serde_json::Map<String, Value>>,
    index: Option<SourceIndex<'doc>>,
    queried: bool,
}

enum SourceIndex<'doc> {
    Forward(ForwardOwners<'doc>),
    Indexed {
        reverse: Box<ReverseOwners<'doc>>,
        batched: std::cell::OnceCell<BatchedOwners<'doc>>,
    },
}

impl<'doc> SourceIndex<'doc> {
    fn indexed(document: &'doc Value) -> Self {
        Self::Indexed {
            reverse: Box::new(ReverseOwners::new(document)),
            batched: Default::default(),
        }
    }

    fn visit<'target>(
        &self,
        targets: &BTreeSet<&'target str>,
        visit: impl FnMut(&'target str, &'doc str),
    ) {
        match self {
            Self::Forward(index) => index.visit(targets, visit),
            Self::Indexed { reverse, batched } => {
                if reverse.prefers_batch(reverse.document, targets) {
                    batched
                        .get_or_init(|| BatchedOwners::from_reverse(reverse.document, reverse))
                        .visit(targets, visit);
                } else {
                    reverse.visit_budgeted(targets, reverse.budget, batched, visit);
                }
            }
        }
    }
}

/// Preserve the actual first forward traversal, not an index of unreachable
/// records. Bound retained membership so heavily overlapping roots do not
/// multiply memory; a later query can use the shared reverse graph instead.
struct ForwardOwners<'doc>(Vec<(&'doc str, super::SnapshotSet<'doc>)>);

impl<'doc> ForwardOwners<'doc> {
    fn first<'target>(
        document: &'doc Value,
        targets: &BTreeSet<&'target str>,
        mut visit: impl FnMut(&'target str, &'doc str),
    ) -> Option<Self> {
        let mut retained = Some(Vec::new());
        let budget =
            section(document, "snapshots").map_or(0, |snapshots| snapshots.len().saturating_mul(4));
        let mut count = 0usize;
        for (id, record) in section(document, "importers").into_iter().flatten() {
            let keys = reachable_snapshots_from(document, [(id, record)]);
            for key in &keys {
                if let Some(&target) = targets.get(key.as_str()) {
                    visit(target, id);
                }
            }
            if let Some(roots) = &mut retained {
                count = count.saturating_add(keys.len());
                if count > budget {
                    retained = None;
                } else {
                    roots.push((id.as_str(), keys));
                }
            }
        }
        retained.map(Self)
    }

    fn visit<'target>(
        &self,
        targets: &BTreeSet<&'target str>,
        mut visit: impl FnMut(&'target str, &'doc str),
    ) {
        for (id, keys) in &self.0 {
            if keys.len() < targets.len() {
                for key in keys {
                    if let Some(&target) = targets.get(key.as_str()) {
                        visit(target, id);
                    }
                }
            } else {
                for &target in targets {
                    if keys.contains(target) {
                        visit(target, id);
                    }
                }
            }
        }
    }
}

impl<'doc> SourceOwnership<'doc> {
    pub(crate) fn new(document: &'doc Value) -> Self {
        Self {
            document,
            selected_importers: None,
            index: None,
            queried: false,
        }
    }

    /// A normalized v13 lock can select a provider only through a Below
    /// binding. Preserve that edge when checking the owners of a final graph.
    pub(crate) fn with_selections(
        document: &'doc Value,
        selections: Option<&'doc super::PeerSelections>,
    ) -> Self {
        let mut owners = Self::new(document);
        if let Some(selections) = selections {
            owners.index = Some(SourceIndex::Indexed {
                reverse: Box::new(ReverseOwners::with_selections(document, Some(selections))),
                batched: Default::default(),
            });
            owners.queried = true;
        }
        owners
    }

    /// Follow only edges selected from this source. Retained importer edges
    /// already run the target subtree and are outside the adoption.
    pub(crate) fn from_importers(
        document: &'doc Value,
        importers: &'doc serde_json::Map<String, Value>,
    ) -> Self {
        Self {
            selected_importers: Some(importers),
            ..Self::new(document)
        }
    }

    pub(crate) fn visit<'target>(
        &mut self,
        targets: &BTreeSet<&'target str>,
        visit: impl FnMut(&'target str, &'doc str),
    ) {
        if let Some(importers) = self.selected_importers {
            self.index
                .get_or_insert_with(|| SourceIndex::Indexed {
                    reverse: Box::new(ReverseOwners::from_roots(
                        self.document,
                        Some(importers),
                        |_, _| true,
                        None,
                        None,
                    )),
                    batched: Default::default(),
                })
                .visit(targets, visit);
            return;
        }
        // Large workspaces usually discover every disputed target in the
        // first pass. Preserve the existing transient, adaptive traversal
        // rather than retaining both source indexes on that common path.
        // Small workspaces can retain a bounded copy of what the first
        // forward walk actually reached, without indexing unrelated chains.
        if !self.queried {
            self.queried = true;
            if section(self.document, "importers").is_some_and(|roots| roots.len() >= 64) {
                for_each_snapshot_owner(self.document, targets, visit);
            } else {
                self.index =
                    ForwardOwners::first(self.document, targets, visit).map(SourceIndex::Forward);
            }
            return;
        }
        self.index
            .get_or_insert_with(|| SourceIndex::indexed(self.document))
            .visit(targets, visit);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeMap;

    #[test]
    fn first_source_query_retains_only_bounded_traversal_state() {
        let mut doc = json!({"importers":{".":{"dependencies":{"a":{"version":"1.0.0"}}}},
            "snapshots":{"a@1.0.0":{},"unused@1.0.0":{"dependencies":{"unused":"1.0.0"}}}});
        let mut index = SourceOwnership::new(&doc);
        let mut actual = BTreeSet::new();
        index.visit(&BTreeSet::from(["a@1.0.0"]), |_, id| {
            actual.insert(id);
        });
        assert_eq!(actual, BTreeSet::from(["."]));
        assert!(
            matches!(&index.index, Some(SourceIndex::Forward(ForwardOwners(roots))) if roots.len()==1 && roots[0].1.len()==1)
        );
        let mut owners_for = |targets| {
            let mut owners = BTreeSet::new();
            index.visit(&targets, |key, owner| {
                owners.insert((key, owner));
            });
            owners
        };
        assert_eq!(
            owners_for(BTreeSet::from(["a@1.0.0", "unused@1.0.0"])),
            BTreeSet::from([("a@1.0.0", ".")]),
        );
        assert!(owners_for(BTreeSet::from(["missing@1.0.0", "unused@1.0.0"])).is_empty());
        for n in 0..10 {
            doc["importers"][format!("app{n}")] = doc["importers"]["."].clone();
        }
        let mut index = SourceOwnership::new(&doc);
        let mut actual = BTreeSet::new();
        index.visit(&BTreeSet::from(["a@1.0.0"]), |_, id| {
            actual.insert(id);
        });
        assert_eq!(actual.len(), 11);
        assert!(index.index.is_none());
        actual.clear();
        index.visit(&BTreeSet::from(["a@1.0.0", "unused@1.0.0"]), |key, id| {
            actual.insert(id);
            assert_eq!(key, "a@1.0.0");
        });
        assert_eq!(actual.len(), 11);
        assert!(matches!(index.index, Some(SourceIndex::Indexed { .. })));
    }

    #[test]
    fn reverse_graph_contains_only_importer_reachable_records() {
        let doc = json!({"importers":{".":{"dependencies":{"a":{"version":"1.0.0"}}}},
            "snapshots":{"a@1.0.0":{"dependencies":{"b":"1.0.0"}},"b@1.0.0":{},
            "orphan@1.0.0":{"dependencies":{"a":"1.0.0","other":"1.0.0"}},"other@1.0.0":{}}});
        let index = ReverseOwners::new(&doc);
        assert_eq!(index.nodes, HashSet::from(["a@1.0.0", "b@1.0.0"]));
        assert!(!index.parents.contains_key("a@1.0.0"));
        assert_eq!(index.parents["b@1.0.0"], ["a@1.0.0"]);
        let mut owners = BTreeSet::new();
        index.visit(&BTreeSet::from(["b@1.0.0", "orphan@1.0.0"]), |key, root| {
            owners.insert((key, root));
        });
        assert_eq!(owners, BTreeSet::from([("b@1.0.0", ".")]));
    }

    fn oracle<'a>(doc: &'a Value, targets: &BTreeSet<&str>) -> BTreeMap<String, BTreeSet<&'a str>> {
        let mut result = BTreeMap::<String, BTreeSet<&str>>::new();
        for (id, record) in section(doc, "importers").into_iter().flatten() {
            for key in reachable_snapshots_from(doc, [(id, record)]) {
                if targets.contains(key.into_str()) {
                    result
                        .entry(key.into_str().to_owned())
                        .or_default()
                        .insert(id);
                }
            }
        }
        result
    }

    #[test]
    fn targeted_owners_match_forward_walk_in_sparse_and_dense_graphs() {
        // Deliberately use both valid and incomplete records, plus a named
        // reference that shadows a full alias, cycle, unreachable and external link.
        let mut document = json!({
            "importers": {},
            "snapshots": {
                "a@1.0.0": {"dependencies":{"b":"2.0.0", "alias":"real@1.0.0", "missing":"1.0.0"}},
                "b@2.0.0": {"optionalDependencies":{"a":"1.0.0","c":"3.0.0"}},
                "c@3.0.0": {"dependencies":{"x":"link:../elsewhere","bad":null}},
                "alias@real@1.0.0":{"dependencies":{"b":"2.0.0"}},
                "real@1.0.0":{"dependencies":{"different":"1.0.0"}},
                "different@1.0.0":{},
                "orphan@1.0.0":{}
            }
        });
        for index in 0..80 {
            let name = format!("app/{index}");
            let record = match index % 8 {
                0 => json!({
                    "dependencies":{"a":{"version":"1.0.0"}},
                    "optionalDependencies":{"b":{"version":"2.0.0"}},
                    "devDependencies":{"c":{"version":"3.0.0"}}
                }),
                1 => json!({"devDependencies":{"b":{"specifier":"2.0.0","version":"2.0.0"}}}),
                2 => json!({"optionalDependencies":{"c":{"specifier":"3.0.0","version":"3.0.0"}}}),
                3 => json!({"configDependencies":{"alias":{"version":"real@1.0.0"}}}),
                4 => json!({"packageManagerDependencies":{"alias":{"version":"real@1.0.0"}}}),
                5 => json!({"dependencies":{"other":{"version":"real@1.0.0"}}}),
                6 => json!({"dependencies":{"member":{"version":"link:../0"}}}),
                _ => json!({"dependencies":{"invalid":{"version":null}}}),
            };
            document["importers"][name] = record;
        }
        // The reverse closure shares the same record identities, including
        // references in partially assembled graphs where an unrelated edge
        // has not acquired a string pin yet.
        let impacted = super::super::affected_by(&document, |key| key == "b@2.0.0");
        assert_eq!(
            impacted,
            BTreeSet::from([
                "a@1.0.0".to_owned(),
                "b@2.0.0".to_owned(),
                "alias@real@1.0.0".to_owned()
            ])
        );
        let importers = section(&document, "importers").unwrap();
        assert!(prefer_index(&document, importers));
        let check = |document: &Value, targets: BTreeSet<&str>| {
            let expected = oracle(document, &targets);
            let mut actual = BTreeMap::<String, BTreeSet<&str>>::new();
            for_each_snapshot_owner(document, &targets, |key, id| {
                assert!(actual.entry(key.to_owned()).or_default().insert(id));
            });
            assert_eq!(actual, expected);
            actual.clear();
            reverse_owners(document, &targets, |key, id| {
                assert!(actual.entry(key.to_owned()).or_default().insert(id));
            });
            assert_eq!(actual, expected);
            actual.clear();
            batched_owners(document, &targets, |key, id| {
                assert!(actual.entry(key.to_owned()).or_default().insert(id));
            });
            assert_eq!(actual, expected);
            // An immutable index must answer late disputes with exactly
            // the same owners, regardless of the original query strategy.
            actual.clear();
            let mut index = SourceOwnership::new(document);
            for &target in &targets {
                index.visit(&BTreeSet::from([target]), |key, id| {
                    assert!(actual.entry(key.to_owned()).or_default().insert(id));
                });
            }
            assert_eq!(actual, expected);
            actual.clear();
            let mut index = SourceOwnership::new(document);
            let first = BTreeSet::from(["a@1.0.0"]);
            index.visit(&first, |key, id| {
                assert!(actual.entry(key.to_owned()).or_default().insert(id));
            });
            assert_eq!(actual, oracle(document, &first));
            for _ in 0..2 {
                actual.clear();
                index.visit(&targets, |key, id| {
                    assert!(actual.entry(key.to_owned()).or_default().insert(id));
                });
                assert_eq!(actual, expected);
            }
        };
        check(&document, BTreeSet::new());
        check(&document, BTreeSet::from(["a@1.0.0"]));
        check(
            &document,
            BTreeSet::from(["b@2.0.0", "real@1.0.0", "orphan@1.0.0", "missing@1.0.0"]),
        );
        check(
            &document,
            section(&document, "snapshots")
                .unwrap()
                .keys()
                .map(String::as_str)
                .chain([
                    "absent1", "absent2", "absent3", "absent4", "absent5", "absent6", "absent7",
                    "absent8", "absent9", "absent10", "absent11", "absent12", "absent13",
                    "absent14",
                ])
                .collect(),
        );
        check(&json!({}), BTreeSet::from(["a@1.0.0"]));
        check(&json!({"importers":{}}), BTreeSet::from(["a@1.0.0"]));
    }
}

#[cfg(test)]
mod generated {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;
    use std::collections::BTreeMap;

    proptest! {
        #[test]
        fn all_ownership_strategies_match_an_integer_graph_model(
            edges in prop::collection::vec((0usize..16, 0usize..16), 0..96),
            roots in prop::collection::vec(0usize..16, 1..145),
            query in prop::collection::btree_set(0usize..16, 1..16),
        ) {
            let mut doc = json!({"importers": {}, "snapshots": {}});
            for node in 0..16 {
                doc["snapshots"][format!("p{node}@1.0.0")] = json!({"dependencies":{}});
            }
            let mut adjacency = [const { BTreeSet::new() }; 16];
            for (from,to) in edges {
                adjacency[from].insert(to);
                doc["snapshots"][format!("p{from}@1.0.0")]["dependencies"][format!("p{to}")] = json!("1.0.0");
            }
            for (id,root) in roots.iter().enumerate() {
                doc["importers"][format!("w{id}")] = json!({"dependencies":{(format!("p{root}")):{"specifier":"*","version":"1.0.0"}}});
            }
            let targets: Vec<_> = query.iter().map(|node| format!("p{node}@1.0.0")).collect();
            let targets: BTreeSet<_> = targets.iter().map(String::as_str).collect();
            let mut actual = BTreeMap::<String,BTreeSet<String>>::new();
            reverse_owners(&doc, &targets, |target,id| {
                assert!(actual.entry(target.to_owned()).or_default().insert(id.to_owned()));
            });
            let mut expected = BTreeMap::<String,BTreeSet<String>>::new();
            for (id,root) in roots.into_iter().enumerate() {
                let mut reached = BTreeSet::new();
                let mut pending = vec![root];
                while let Some(node) = pending.pop() {
                    if reached.insert(node) {
                        pending.extend(adjacency[node].iter().copied());
                    }
                }
                for node in reached.intersection(&query) {
                    expected.entry(format!("p{node}@1.0.0")).or_default().insert(format!("w{id}"));
                }
            }
            prop_assert_eq!(&actual, &expected);
            actual.clear();
            batched_owners(&doc, &targets, |target,id| {
                assert!(actual.entry(target.to_owned()).or_default().insert(id.to_owned()));
            });
            prop_assert_eq!(&actual, &expected);
            actual.clear();
            for_each_snapshot_owner(&doc, &targets, |target,id| {
                assert!(actual.entry(target.to_owned()).or_default().insert(id.to_owned()));
            });
            prop_assert_eq!(actual, expected);
        }
    }

    #[test]
    fn targeted_work_selects_reverse_for_sparse_targets_and_batch_for_shared_ancestors() {
        let mut doc = json!({"importers":{},"snapshots":{}});
        // All roots share a chain, but only one owns independent leaf targets.
        for i in 0..640 {
            doc["importers"][format!("w{i}")]["dependencies"]["p0"] = json!({"version":"1.0.0"});
        }
        for i in 0..500 {
            let key = format!("p{i}@1.0.0");
            doc["snapshots"][key] = if i < 499 {
                json!({"dependencies":{format!("p{}",i+1):"1.0.0"}})
            } else {
                json!({})
            };
        }
        let sparse: Vec<_> = (0..20).map(|i| format!("zleaf{i}@1.0.0")).collect();
        for (i, key) in sparse.iter().enumerate() {
            doc["snapshots"][key] = json!({});
            doc["importers"]["w0"]["dependencies"][format!("zleaf{i}")] =
                json!({"version":"1.0.0"});
        }
        assert!(prefer_index(&doc, section(&doc, "importers").unwrap()));
        let sparse: BTreeSet<_> = sparse.iter().map(String::as_str).collect();
        let index = SourceIndex::indexed(&doc);
        let dense: Vec<_> = (450..500).map(|i| format!("p{i}@1.0.0")).collect();
        let dense: BTreeSet<_> = dense.iter().map(String::as_str).collect();
        let reverse = ReverseOwners::new(&doc);
        assert!(!reverse.prefers_batch(&doc, &sparse));
        assert!(reverse.prefers_batch(&doc, &dense));
        assert!(matches!(&index, SourceIndex::Indexed { batched, .. } if batched.get().is_none()));
        let mut mixed = sparse.clone();
        mixed.insert("p499@1.0.0");
        let mut owners = BTreeSet::new();
        index.visit(&mixed, |target, owner| {
            assert!(target == "p499@1.0.0" || owner == "w0");
            assert!(owners.insert((target, owner)));
        });
        assert_eq!(owners.len(), 640 + sparse.len());

        for (targets, expected_count) in [(&dense, 50 * 640), (&sparse, 20)] {
            let mut count = 0;
            index.visit(targets, |_, _| count += 1);
            assert_eq!(count, expected_count);
        }
        assert!(matches!(&index, SourceIndex::Indexed { batched, .. } if batched.get().is_some()));
    }

    #[test]
    fn switching_walks_preserves_each_owner_exactly_once() {
        let doc = json!({"importers":{".":{"dependencies":{"a":{"specifier":"1","version":"1.0.0"}}},
            "other":{"dependencies":{"b":{"specifier":"1","version":"1.0.0"}}}},
            "snapshots":{"a@1.0.0":{"dependencies":{"b":"1.0.0"}},"b@1.0.0":{}}});
        let targets = BTreeSet::from(["a@1.0.0", "b@1.0.0"]);
        let reverse = ReverseOwners::new(&doc);
        for budget in [0, 1, 2, usize::MAX] {
            let mut owners = BTreeSet::new();
            reverse.visit_budgeted(&targets, budget, &Default::default(), |target, owner| {
                assert!(owners.insert((target, owner)));
            });
            assert_eq!(
                owners,
                BTreeSet::from([("a@1.0.0", "."), ("b@1.0.0", "."), ("b@1.0.0", "other")])
            );
        }
    }

    #[test]
    fn disjoint_roots_do_not_allocate_a_reverse_index() {
        let mut doc = json!({"importers":{},"snapshots":{}});
        for node in 0..128 {
            doc["importers"][format!("w{node}")] =
                json!({"dependencies":{(format!("p{node}")):{"specifier":"*","version":"1.0.0"}}});
            doc["snapshots"][format!("p{node}@1.0.0")] = json!({});
        }
        assert!(!prefer_index(&doc, section(&doc, "importers").unwrap()));
        let mut owners = BTreeSet::new();
        for_each_snapshot_owner(&doc, &BTreeSet::from(["p7@1.0.0"]), |_, id| {
            owners.insert(id);
        });
        assert_eq!(owners, BTreeSet::from(["w7"]));
    }
}
