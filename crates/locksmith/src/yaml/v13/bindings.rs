//! The expanded graph loses two facts. An ordinary alias and a direct peer
//! can share a suffix token, and a flattened transitive peer can select any
//! instance of its provider. Keep both decisions with the parsed lockfile.
use super::{Binding, Peers, Result, Table, entries};
use crate::yaml::source::Source;
use crate::{
    Conflict, ConflictKind, DocumentKind, LockfileError, Value,
    model::{
        graph, manifest,
        merge_context::{ThreeWay, choose},
        pin, schema,
    },
};
use indexmap::IndexSet;
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    sync::Arc,
};
mod forwarded;
use forwarded::Snapshot;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Bindings(BTreeMap<DocumentKind, Arc<Table>>);

fn assign(table: &mut Arc<Table>, key: &str, peers: Option<Peers>) {
    let table = Arc::make_mut(table);
    if let Some(peers) = peers {
        table.insert(key.to_owned(), peers);
    } else {
        table.remove(key);
    }
}

impl Bindings {
    pub(crate) fn from_sources(sources: &[Arc<Source>]) -> Self {
        Self(
            sources
                .iter()
                .flat_map(|source| &source.v13)
                .map(|(&kind, hints)| (kind, hints.bindings.clone()))
                .collect(),
        )
    }

    pub(crate) fn inherit(&mut self, kind: DocumentKind, source: &Self) {
        let Some(table) = source.0.get(&kind) else {
            return;
        };
        let current = self.0.entry(kind).or_insert_with(|| table.clone());
        if !Arc::ptr_eq(current, table) {
            for (key, peers) in table.iter() {
                if !current.contains_key(key) {
                    Arc::make_mut(current).insert(key.clone(), peers.clone());
                }
            }
        }
    }

    // Adopting a snapshot also adopts its peer assignments. No entry in
    // the chosen source means that the instance has no bound peers.
    pub(crate) fn adopt<'a>(
        &mut self,
        kind: DocumentKind,
        source: &Self,
        keys: impl IntoIterator<Item = &'a String>,
    ) {
        let Some(source) = source.0.get(&kind) else {
            return;
        };
        let current = self.0.entry(kind).or_default();
        for key in keys {
            let selected = source.get(key);
            if current.get(key) == selected {
                continue;
            }
            assign(current, key, selected.cloned());
        }
    }

    pub(crate) fn same_snapshot(&self, other: &Self, kind: DocumentKind, key: &str) -> bool {
        self.table(kind).and_then(|table| table.get(key))
            == other.table(kind).and_then(|table| table.get(key))
    }

    pub(crate) fn same_forwarded_roles(
        &self,
        other: &Self,
        kind: DocumentKind,
        key: &str,
        docs: [&Value; 2],
    ) -> bool {
        self.table(kind)
            .zip(other.table(kind))
            .is_some_and(|(left, right)| {
                Snapshot::new(docs[0], left, key).matches_path(Snapshot::new(docs[1], right, key))
            })
    }

    pub(crate) fn same_document(&self, other: &Self, kind: DocumentKind, doc: &Value) -> bool {
        self.0
            .get(&kind)
            .zip(other.0.get(&kind))
            .is_some_and(|(a, b)| Arc::ptr_eq(a, b))
            || entries(doc, "snapshots").all(|(key, _)| self.same_snapshot(other, kind, key))
    }

    pub(crate) fn restore(&mut self, kind: DocumentKind, restored: Table) {
        if !restored.is_empty() {
            Arc::make_mut(self.0.entry(kind).or_default()).extend(restored);
        }
    }

    pub(crate) fn apply(
        &mut self,
        kind: DocumentKind,
        updates: impl IntoIterator<Item = (String, Option<Peers>)>,
    ) {
        for (key, selection) in updates {
            let current = self.0.entry(kind).or_default();
            if current.get(&key) != selection.as_ref() {
                assign(current, &key, selection);
            }
        }
    }

    pub(crate) fn table(&self, kind: DocumentKind) -> Option<&Table> {
        self.0.get(&kind).map(Arc::as_ref)
    }

    pub(crate) fn matches(&self, kind: DocumentKind, doc: &Value, source: &Source) -> bool {
        let Some(expected) = self.0.get(&kind) else {
            return true;
        };
        let Some(actual) = source.v13.get(&kind) else {
            return false;
        };
        Arc::ptr_eq(expected, &actual.bindings)
            || expected.iter().all(|(key, peers)| {
                doc["snapshots"].get(key).is_none() || actual.bindings.get(key) == Some(peers)
            })
    }

    pub(crate) fn rekey(
        &mut self,
        kind: DocumentKind,
        doc: &mut Value,
        patch_policy: crate::model::patch::RangePolicy,
        duplicate: fn(&str) -> LockfileError,
    ) -> Result<()> {
        if let Some(bindings) =
            super::write::rekey(doc, self.table(kind), patch_policy, duplicate, None)?
        {
            self.0.insert(kind, Arc::new(bindings));
        }
        Ok(())
    }

    pub(crate) fn repair_project(
        &mut self,
        doc: &mut Value,
        source: &Source,
        patch_policy: crate::model::patch::RangePolicy,
    ) -> Result<()> {
        let kind = DocumentKind::Project;
        let hints = &source.v13[&kind];
        if let Some(bindings) = super::write::rekey(
            doc,
            self.table(kind),
            patch_policy,
            super::duplicate_snapshot,
            Some(&hints.inferred),
        )? {
            self.0.insert(kind, Arc::new(bindings));
        }
        Ok(())
    }

    pub(crate) fn merge(
        &mut self,
        kind: DocumentKind,
        doc: &Value,
        inputs: [(Option<&Value>, &Self); 3],
        assembled: bool,
    ) -> Result<bool> {
        let output = self.0.entry(kind).or_default();
        let tables = inputs.map(|(_, peers)| peers.table(kind));
        if tables.iter().flatten().all(|t| t.is_empty()) {
            return Ok(false);
        }
        let sources = inputs.map(|(source, _)| source);
        let unbound = Table::new();
        let mut selected_keys = HashSet::new();
        let mut changed = false;
        let paths = origins(doc, sources);
        let detached = entries(doc, "snapshots").map(|(key, _)| (key.as_str(), None));
        for (key, path) in paths.into_iter().map(|(k, p)| (k, Some(p))).chain(detached) {
            if path.is_none() && selected_keys.contains(key) {
                continue;
            }
            let path = path.unwrap_or_default();
            let source_keys = std::array::from_fn::<_, 3, _>(|i| {
                let candidate = path[i].unwrap_or(key);
                sources[i]?["snapshots"].get(candidate).map(|_| candidate)
            });
            let [base, ours, theirs] = source_keys.map(|k| k.is_some());
            if !ours || !theirs {
                continue;
            }
            let seen = !selected_keys.insert(key);
            let records = std::array::from_fn::<_, 3, _>(|i| tables[i]?.get(source_keys[i]?));
            let previous = output.get(key);
            if records[1] == records[2] && previous == records[1] {
                continue;
            }
            let names = records
                .iter()
                .flatten()
                .copied()
                .chain(previous)
                .flat_map(|p| p.keys())
                .collect::<BTreeSet<_>>();
            let mut merged = Peers::new();
            for name in names {
                let [b, o, t] = records.map(|p| p.and_then(|p| p.get(name)));
                // Missing consumer and present consumer with an unbound
                // peer must differ when both sides add the consumer.
                let decision = choose(base.then_some(b), Some(o), Some(t));
                let mut selected = match decision {
                    ThreeWay::Agreed(x) => x.flatten(),
                    ThreeWay::Conflict => return Err(disagreement(kind, key, name, [b, o, t])),
                };
                if assembled {
                    match selected {
                        Some(Binding::Direct)
                            if graph::dependency(&doc["snapshots"][key], name).is_none()
                                && unbound_in_matching_sources(kind, doc, &inputs, key, name) =>
                        {
                            // The resolver adopted a complete, unbound source instance.
                            selected = None;
                        }
                        Some(Binding::Below(raw)) if doc["settings"]["dedupePeers"] == true => {
                            let origins = std::array::from_fn::<_, 3, _>(|i| {
                                Some(Snapshot::new(
                                    sources[i]?,
                                    tables[i].unwrap_or(&unbound),
                                    source_keys[i]?,
                                ))
                            });
                            if let Some(binding) =
                                Snapshot::new(doc, output, key).forwarded_choice(name, raw, origins)
                            {
                                selected = Some(binding);
                            }
                        }
                        _ => {}
                    }
                }
                let old = previous.and_then(|p| p.get(name));
                if seen && old != selected {
                    return Err(disagreement(kind, key, name, [b, old, selected]));
                }
                if let Some(binding) = selected {
                    merged.insert(name.clone(), binding.clone());
                }
            }
            if previous != (!merged.is_empty()).then_some(&merged) {
                changed = true;
                assign(output, key, (!merged.is_empty()).then_some(merged));
            }
        }
        Ok(changed)
    }
}

// A missing direct edge alone cannot distinguish an unbound peer from a
// Below assignment. Check the wire roles of the matching source records.
fn unbound_in_matching_sources(
    kind: DocumentKind,
    doc: &Value,
    inputs: &[(Option<&Value>, &Bindings); 3],
    key: &str,
    name: &str,
) -> bool {
    let release = pin::package_key(key);
    let mut matching = inputs
        .iter()
        .filter(|(source, _)| {
            source.is_some_and(|source| {
                source["snapshots"].get(key) == doc["snapshots"].get(key)
                    && graph::same_package(&source["packages"][release], &doc["packages"][release])
            })
        })
        .peekable();
    matching.peek().is_some()
        && matching.all(|(_, bindings)| {
            bindings
                .table(kind)
                .is_some_and(|table| table.get(key).and_then(|peers| peers.get(name)).is_none())
        })
}

fn disagreement(
    kind: DocumentKind,
    key: &str,
    name: &str,
    alternatives: [Option<&Binding>; 3],
) -> LockfileError {
    let [base, ours, theirs] = alternatives.map(|p| {
        p.map(|binding| match binding {
            Binding::Direct => Value::String("direct".into()),
            Binding::Below(pin) => serde_json::json!({"below":true,"version":pin}),
        })
    });
    LockfileError::Conflicts(vec![Conflict {
        document: kind,
        path: vec![
            "snapshots".into(),
            key.into(),
            "peerDependencies".into(),
            name.into(),
        ],
        kind: ConflictKind::BothChanged,
        base,
        ours,
        theirs,
    }])
}

type Origins<'a> = [Option<&'a str>; 3];

// Release upgrades preserve the identity of an alias path. A change of
// package name or a move to a different directory or URL starts a new path.
fn same_consumer(old: &str, new: &str) -> bool {
    let old = pin::package_key(old);
    let new = pin::package_key(new);
    if old == new {
        return true;
    }
    pin::package_parts(old)
        .zip(pin::package_parts(new))
        .is_some_and(|((a, x), (b, y))| {
            a == b && manifest::npm_version_valid(x) && manifest::npm_version_valid(y)
        })
}

// A peer edit can change the key of its consumer. Walk importer and
// dependency aliases in lockstep, keeping all distinct combinations of
// origins for each result. Memoizing these tuples also terminates cycles.
fn origins<'a>(
    doc: &'a Value,
    sources: [Option<&'a Value>; 3],
) -> IndexSet<(&'a str, Origins<'a>)> {
    let mut paths = IndexSet::new();
    let mut scratch = String::new();
    let mut target = |source: &'a Value, alias: &str, raw: &str| {
        let locator = pin::SnapshotLocator::from_raw(raw)?;
        let (key, _) = schema::resolve_snapshot_record(
            alias,
            locator,
            schema::section(source, "snapshots"),
            &mut scratch,
        )?;
        Some(key.into_str())
    };
    for (id, project) in entries(doc, "importers") {
        for group in graph::DEPENDENCIES {
            for (name, pin) in entries(project, group) {
                if let Some(key) = pin["version"]
                    .as_str()
                    .and_then(|raw| target(doc, name, raw))
                {
                    let prior = sources.map(|original| {
                        let original = original?;
                        let p = &original["importers"][id];
                        let raw = graph::DEPENDENCIES
                            .iter()
                            .find_map(|&g| p[g][name]["version"].as_str())?;
                        target(original, name, raw).filter(|old| same_consumer(old, key))
                    });
                    paths.insert((key, prior));
                }
            }
        }
    }
    let mut cursor = 0;
    while let Some(&(key, from)) = paths.get_index(cursor) {
        cursor += 1;
        for (_, name, version) in graph::dep_edges(&doc["snapshots"][key]) {
            if let Some(child) = version.as_str().and_then(|raw| target(doc, name, raw)) {
                let prior = std::array::from_fn(|i| {
                    let original = sources[i]?;
                    let (_, raw) = graph::dependency(&original["snapshots"][from[i]?], name)?;
                    target(original, name, raw).filter(|old| same_consumer(old, child))
                });
                paths.insert((child, prior));
            }
        }
    }
    paths
}
