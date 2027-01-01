use super::{Dispute, PeerReconcileFailure, ProviderChoice};
use crate::{
    Value,
    model::{graph, pin, schema},
    resolve::AlignedOwner,
};
use std::{
    cell::OnceCell,
    collections::{BTreeMap, HashMap, HashSet},
};

mod alignment;
mod companions;
mod cycles;
mod merge;
mod retained;

/// A written dependency edge can lose an instance shared by another path.
type Slot = (String, &'static str, String);

#[derive(Default)]
pub(crate) struct SharedRootEdits {
    written: BTreeMap<Slot, String>,
    required: BTreeMap<Slot, String>,
    merge_excluded: Option<BTreeMap<Slot, Vec<String>>>,
    companions: companions::Companions,
}

impl SharedRootEdits {
    pub(super) fn has_installed_alternative(&self, choices: &[ProviderChoice]) -> bool {
        self.merge_excluded.is_none() && choices.iter().any(|choice| choice.native == Some(1))
    }

    pub(super) fn require(
        &self,
        edge: &Dispute<'_>,
        docs: [&Value; 3],
        choices: &mut Vec<ProviderChoice>,
    ) -> Result<(), PeerReconcileFailure> {
        if self.required.is_empty() {
            return Ok(());
        }
        let slot = (edge.key.to_owned(), edge.group, edge.name.to_owned());
        if let Some(required) = self.required.get(&slot) {
            let mut scratch = String::new();
            let mut matches = |doc: &Value, raw: &str| {
                resolve(doc, edge.name, raw, &mut scratch).is_some_and(|(key, _)| key == required)
            };
            let current = &docs[2]["snapshots"][edge.key][edge.group][edge.name];
            if choices.is_empty() && current.as_str().is_some_and(|raw| matches(docs[2], raw)) {
                return Ok(());
            }
            choices.retain(|choice| matches(docs[choice.native.unwrap_or(2)], &choice.reference));
            if choices.is_empty() {
                return Err(PeerReconcileFailure::new(
                    &["snapshots", edge.key, edge.group, edge.name],
                    "the peer choice would split a provider shared by independent dependency paths",
                ));
            }
        }
        Ok(())
    }

    pub(super) fn record(&mut self, writes: BTreeMap<Slot, String>) {
        for (slot, previous) in writes {
            self.written.entry(slot).or_insert(previous);
        }
    }

    /// A later fold may move both consumers to the prior provider. Constrain
    /// a write only if the assembled graph still breaks the shared instance.
    pub(crate) fn constrain_splits(&mut self, docs: [&Value; 3]) -> bool {
        self.constrain_writes(docs, &OnceCell::new())
    }

    fn constrain_writes<'a>(
        &mut self,
        docs: [&'a Value; 3],
        paths: &OnceCell<RootUses<'a>>,
    ) -> bool {
        let mut targets = Vec::new();
        let mut scratch = String::new();
        for (slot, previous) in std::mem::take(&mut self.written) {
            let (parent, group, alias) = &slot;
            let [Some(base_ref), Some(installed_ref), Some(selected_ref)] =
                docs.map(|doc| doc["snapshots"][parent][group][alias].as_str())
            else {
                continue;
            };
            if selected_ref == previous {
                continue;
            }
            let [Some(base), Some(installed), Some(prior), Some(selected)] = [
                (docs[0], base_ref),
                (docs[1], installed_ref),
                (docs[2], previous.as_str()),
                (docs[2], selected_ref),
            ]
            .map(|(doc, raw)| resolve(doc, alias, raw, &mut scratch).map(|(key, _)| key)) else {
                continue;
            };
            if prior != selected
                && ((prior == base && selected == installed)
                    || (prior == installed && selected == base))
            {
                targets.push((slot, [base, installed, prior]));
            }
        }
        if targets.is_empty() {
            return false;
        }
        let before = self.required.len();
        let paths = paths.get_or_init(|| RootUses::new(docs));
        for (slot, providers) in targets {
            if paths.shared(&slot.0, providers) || paths.splits_source_cycle(&slot.0, providers) {
                self.required
                    .entry(slot)
                    .or_insert_with(|| providers[2].to_owned());
            }
        }
        self.required.len() != before
    }
}

fn resolve<'a>(
    doc: &'a Value,
    alias: &str,
    reference: &str,
    scratch: &mut String,
) -> Option<(&'a str, &'a Value)> {
    let (key, body) = schema::resolve_snapshot_record(
        alias,
        pin::SnapshotLocator::from_raw(reference)?,
        graph::section(doc, "snapshots"),
        scratch,
    )?;
    Some((key.into_str(), body))
}

type Instances<'a> = [&'a str; 3];

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum Owner<'a> {
    Importer(&'a str),
    Snapshot(Instances<'a>),
}

/// Each node identifies the snapshots reached along the same importer path in
/// both inputs and the result. A root shared by several importers is walked once.
#[derive(Default)]
pub(super) struct RootUses<'a> {
    importers: HashMap<Instances<'a>, Vec<&'a str>>,
    parents: HashMap<Instances<'a>, Vec<Instances<'a>>>,
}

impl<'a> RootUses<'a> {
    pub(super) fn new(docs: [&'a Value; 3]) -> Self {
        let mut paths = Self::default();
        alignment::visit(docs, None, |owner, _, keys| {
            match owner {
                AlignedOwner::Importer(id, _) => paths.importers.entry(keys).or_default().push(id),
                AlignedOwner::Snapshot(parent) => {
                    paths.parents.entry(keys).or_default().push(parent)
                }
            }
            true
        });
        paths
    }

    /// A provider path through the reader itself cannot independently witness
    /// which instance the reader should load (and vice versa for the reader).
    fn branches_avoiding<'p>(
        &'p self,
        start: Instances<'p>,
        avoid: Instances<'_>,
        side: Option<usize>,
    ) -> HashMap<Owner<'p>, Vec<Instances<'p>>> {
        self.branches_matching(start, avoid, |keys| side.is_none_or(|i| keys[i] == keys[2]))
    }

    fn branches_matching<'p>(
        &'p self,
        start: Instances<'p>,
        avoid: Instances<'_>,
        matches: impl Fn(Instances<'p>) -> bool,
    ) -> HashMap<Owner<'p>, Vec<Instances<'p>>> {
        let mut branches = HashMap::<_, Vec<_>>::new();
        let mut pending = vec![start];
        let mut seen = HashSet::new();
        while let Some(keys) = pending.pop() {
            if !matches(keys) || !seen.insert(keys) {
                continue;
            }
            for id in self.importers.get(&keys).into_iter().flatten() {
                branches.entry(Owner::Importer(id)).or_default().push(keys);
            }
            for &parent in self.parents.get(&keys).into_iter().flatten() {
                if matches(parent) && (0..3).all(|i| parent[i] != avoid[i] && parent[i] != start[i])
                {
                    branches
                        .entry(Owner::Snapshot(parent))
                        .or_default()
                        .push(keys);
                    pending.push(parent);
                }
            }
        }
        branches
    }

    pub(super) fn original_parents(&self, installed: &str) -> Vec<&'a str> {
        self.parents
            .keys()
            .chain(self.importers.keys())
            .filter(|keys| keys[1] == installed && keys[2] == installed)
            .map(|keys| keys[0])
            .collect()
    }

    pub(super) fn on_adopted_root(&self, parents: Instances<'_>, consumers: Instances<'_>) -> bool {
        self.branches_avoiding(parents, consumers, Some(1))
            .into_iter()
            .any(|(owner, roots)| {
                matches!(owner, Owner::Importer(_)) && roots.iter().any(|r| r[0] != r[1])
            })
    }

    fn shared(&self, reader: &str, providers: Instances<'_>) -> bool {
        self.shared_when(reader, providers, None, |_, _, _| true)
    }
    fn shared_from(
        &self,
        reader: &str,
        providers: Instances<'_>,
        side: usize,
        adopted: &HashMap<&str, Vec<&str>>,
    ) -> bool {
        self.shared_when(
            reader,
            providers,
            Some(side),
            |owner, reader_root, supplier_root| match owner {
                Owner::Importer(_) => {
                    reader_root[side] != reader_root[1 - side]
                        || supplier_root[side] != supplier_root[1 - side]
                }
                Owner::Snapshot(keys) => adopted.contains_key(keys[2]),
            },
        )
    }
    fn shared_when(
        &self,
        reader: &str,
        providers: Instances<'_>,
        side: Option<usize>,
        eligible: impl Fn(Owner<'_>, Instances<'_>, Instances<'_>) -> bool,
    ) -> bool {
        if providers.contains(&reader) {
            return false;
        }
        let consumers = self.branches_avoiding([reader; 3], providers, side);
        let suppliers = self.branches_avoiding(providers, [reader; 3], side);
        suppliers.into_iter().any(|(owner, suppliers)| {
            let Some(readers) = consumers.get(&owner) else {
                return false;
            };
            suppliers.iter().any(|supplier| {
                // The owner's direct provider has its own pin and hook evidence.
                // Only a second consumer path witnesses an independently loaded copy.
                (0..3).all(|i| supplier[i] != providers[i])
                    && readers.iter().any(|reader| {
                        (0..3).all(|i| reader[i] != supplier[i])
                            && eligible(owner, *reader, *supplier)
                    })
            })
        })
    }
}
