//! The expanded graph loses two facts. An ordinary alias and a direct peer
//! can share a suffix token, and a flattened transitive peer can select any
//! instance of its provider. Keep both decisions with the parsed lockfile.
use super::{Binding, Peers, Result, Table, entries};
use crate::yaml::source::Source;
use crate::{
    Conflict, ConflictKind, DocumentKind, LockfileError, Value,
    model::{
        graph,
        merge_context::{ThreeWay, choose},
        pin, schema,
    },
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::Arc,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Bindings(BTreeMap<DocumentKind, Arc<Table>>);

impl Bindings {
    pub(crate) fn from_source(source: &Source) -> Self {
        Self(
            source
                .v13
                .iter()
                .map(|(&kind, hints)| (kind, hints.bindings.clone()))
                .collect(),
        )
    }

    pub(in crate::yaml) fn insert(&mut self, kind: DocumentKind, hints: super::Hints) {
        self.0.insert(kind, hints.bindings);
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

    pub(crate) fn same_snapshot(&self, other: &Self, kind: DocumentKind, key: &str) -> bool {
        self.table(kind).and_then(|table| table.get(key))
            == other.table(kind).and_then(|table| table.get(key))
    }

    pub(crate) fn same_document(&self, other: &Self, kind: DocumentKind, doc: &Value) -> bool {
        self.0
            .get(&kind)
            .zip(other.0.get(&kind))
            .is_some_and(|(a, b)| Arc::ptr_eq(a, b))
            || entries(doc, "snapshots").all(|(key, _)| self.same_snapshot(other, kind, key))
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

    pub(crate) fn rekey(&mut self, kind: DocumentKind, doc: &mut Value) -> Result<()> {
        if let Some(bindings) = super::write::rekey(doc, self.table(kind))? {
            self.0.insert(kind, Arc::new(bindings));
        }
        Ok(())
    }

    pub(crate) fn merge(
        &mut self,
        kind: DocumentKind,
        doc: &Value,
        inputs: [(Option<&Value>, &Self); 3],
    ) -> Result<()> {
        let output = self.0.entry(kind).or_default();
        let tables = inputs.map(|(_, peers)| peers.table(kind));
        let aligned = inputs.map(|(original, bindings)| {
            original
                .filter(|_| bindings.table(kind).is_some_and(|t| !t.is_empty()))
                .map(|original| origins(doc, original))
                .unwrap_or_default()
        });
        for (key, _) in entries(doc, "snapshots") {
            let source_keys = std::array::from_fn::<_, 3, _>(|i| {
                let source = inputs[i].0?;
                let candidate = aligned[i]
                    .get(key.as_str())
                    .copied()
                    .flatten()
                    .filter(|prior| pin::package_key(prior) == pin::package_key(key))
                    .unwrap_or(key);
                source["snapshots"].get(candidate).map(|_| candidate)
            });
            let [base, ours, theirs] = source_keys.map(|k| k.is_some());
            if !ours || !theirs {
                continue;
            }
            let records = std::array::from_fn::<_, 3, _>(|i| tables[i]?.get(source_keys[i]?));
            if records[1] == records[2] && output.get(key) == records[1] {
                continue;
            }
            let names = records
                .iter()
                .flatten()
                .flat_map(|p| p.keys())
                .collect::<BTreeSet<_>>();
            let mut merged = Peers::new();
            for name in names {
                let [b, o, t] = records.map(|p| p.and_then(|p| p.get(name)));
                // Distinguish a new consumer from an existing one with an
                // unbound peer. Two additions must agree on every binding.
                match choose(base.then_some(b), Some(o), Some(t)) {
                    ThreeWay::Agreed(Some(Some(binding))) => {
                        merged.insert(name.clone(), binding.clone());
                    }
                    ThreeWay::Agreed(_) => {}
                    ThreeWay::Conflict => {
                        let value = |binding: &Binding| match binding {
                            Binding::Direct => Value::String("direct".into()),
                            Binding::Below(pin) => serde_json::json!({"below":true,"version":pin}),
                        };
                        return Err(LockfileError::Conflicts(vec![Conflict {
                            document: kind,
                            path: vec![
                                "snapshots".into(),
                                key.clone(),
                                "peerDependencies".into(),
                                name.clone(),
                            ],
                            kind: ConflictKind::BothChanged,
                            base: b.map(value),
                            ours: o.map(value),
                            theirs: t.map(value),
                        }]));
                    }
                }
            }
            if merged.is_empty() {
                Arc::make_mut(output).remove(key);
            } else if output.get(key) != Some(&merged) {
                Arc::make_mut(output).insert(key.clone(), merged);
            }
        }
        Ok(())
    }
}

// A peer edit can change the key of its consumer. Match instances by
// importer and dependency alias through the two graphs, including cycles.
// A shared instance reached from different original keys loses its unique
// origin. Propagate that loss once instead of expanding every possible path.
fn origins<'a>(doc: &'a Value, original: &'a Value) -> HashMap<&'a str, Option<&'a str>> {
    let mut origins = HashMap::<&str, Option<&str>>::new();
    let mut scratch = String::new();
    let mut work = Vec::new();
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
        let previous = &original["importers"][id];
        for group in graph::DEPENDENCIES {
            for (name, pin) in entries(project, group) {
                let Some(key) = pin["version"]
                    .as_str()
                    .and_then(|raw| target(doc, name, raw))
                else {
                    continue;
                };
                if let Some(from) = graph::DEPENDENCIES
                    .iter()
                    .find_map(|&g| previous[g][name]["version"].as_str())
                    .and_then(|raw| target(original, name, raw))
                {
                    work.push((key, Some(from)));
                }
            }
        }
    }
    while let Some((key, mut from)) = work.pop() {
        if let Some(&seen) = origins.get(key) {
            if seen == from || seen.is_none() {
                continue;
            }
            from = None;
        }
        origins.insert(key, from);
        for (_, name, version) in graph::dep_edges(&doc["snapshots"][key]) {
            if let Some(child) = version.as_str().and_then(|raw| target(doc, name, raw)) {
                let prior = from
                    .and_then(|k| graph::dependency(&original["snapshots"][k], name))
                    .and_then(|(_, raw)| target(original, name, raw));
                if from.is_none() || prior.is_some() {
                    work.push((child, prior));
                }
            }
        }
    }
    origins
}
