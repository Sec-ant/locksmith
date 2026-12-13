//! The expanded graph loses two facts. An ordinary alias and a direct peer
//! can share a suffix token, and a flattened transitive peer can select any
//! instance of its provider. Keep both decisions with the parsed lockfile.
use super::{Result, entries};
use crate::yaml::source::Source;
use crate::{
    Conflict, ConflictKind, DocumentKind, LockfileError, Value,
    model::merge_context::{ThreeWay, choose},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Binding {
    Direct,
    Below(String),
}

pub(super) type Peers = BTreeMap<String, Binding>;
pub(super) type Table = BTreeMap<String, Peers>;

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

    pub(super) fn table(&self, kind: DocumentKind) -> Option<&Table> {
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
        let Some(output) = self.0.get_mut(&kind) else {
            return Ok(());
        };
        let tables = inputs.map(|(_, peers)| peers.table(kind));
        for (key, _) in entries(doc, "snapshots") {
            // A snapshot supplied by only one side keeps that side's bindings.
            // A missing record differs from a retained record with no binding.
            let [base, ours, theirs] =
                inputs.map(|(doc, _)| doc.is_some_and(|d| d["snapshots"].get(key).is_some()));
            if !ours || !theirs {
                continue;
            }
            let records = tables.map(|table| table.and_then(|t| t.get(key)));
            if records[1] == records[2] {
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
                let selection = if !base && o != t {
                    ThreeWay::Conflict
                } else {
                    choose(b, o, t)
                };
                match selection {
                    ThreeWay::Agreed(Some(binding)) => {
                        merged.insert(name.clone(), binding.clone());
                    }
                    ThreeWay::Agreed(None) => {}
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
            if output.get(key) != Some(&merged) {
                if merged.is_empty() {
                    Arc::make_mut(output).remove(key);
                } else {
                    Arc::make_mut(output).insert(key.clone(), merged);
                }
            }
        }
        Ok(())
    }
}
