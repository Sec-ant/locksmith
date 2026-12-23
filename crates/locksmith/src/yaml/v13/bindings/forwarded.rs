use super::{Binding, Table};
use crate::{
    Value,
    model::{graph, pin, schema},
};
use std::collections::HashSet;

#[derive(Clone, Copy)]
pub(super) struct Snapshot<'a> {
    doc: &'a Value,
    table: &'a Table,
    key: &'a str,
}

impl<'a> Snapshot<'a> {
    pub(super) fn new(doc: &'a Value, table: &'a Table, key: &'a str) -> Self {
        Self { doc, table, key }
    }

    fn role(self, name: &str) -> Option<&'a Binding> {
        self.table.get(self.key)?.get(name)
    }

    // A Below binding can be independent of the children. Count only
    // ordinary paths that lead through recorded Below roles to a Direct reader.
    fn forwarded(self, name: &str) -> Option<&'a str> {
        let snapshots = schema::section(self.doc, "snapshots")?;
        let mut pending = vec![self.key];
        let mut seen = HashSet::new();
        let mut scratch = String::new();
        let mut selected = None;
        let mut direct = false;
        while let Some(key) = pending.pop() {
            if !seen.insert(key) {
                continue;
            }
            for (_, alias, raw) in graph::dep_edges(&snapshots[key]) {
                if self.table.get(key).and_then(|p| p.get(alias)) == Some(&Binding::Direct) {
                    continue;
                }
                let Some((child, body)) = raw
                    .as_str()
                    .and_then(pin::SnapshotLocator::from_raw)
                    .and_then(|r| {
                        schema::resolve_snapshot_record(alias, r, Some(snapshots), &mut scratch)
                    })
                else {
                    continue;
                };
                let child = child.into_str();
                let raw = match self.table.get(child).and_then(|p| p.get(name)) {
                    Some(Binding::Direct) => {
                        direct = true;
                        graph::dependency(body, name)?.1
                    }
                    Some(Binding::Below(raw)) => {
                        pending.push(child);
                        raw.as_str()
                    }
                    None => continue,
                };
                if *selected.get_or_insert(raw) != raw {
                    return None;
                }
            }
        }
        selected.filter(|_| direct)
    }

    // A flat key records the provider release. Its concrete variant can
    // follow the assembled child when every source witnessed that forwarding.
    pub(super) fn forwarded_choice<'s>(
        self,
        name: &str,
        wanted: &str,
        sources: [Option<Snapshot<'s>>; 3],
    ) -> Option<&'s Binding> {
        let actual = self.forwarded(name)?;
        if actual == wanted || pin::package_key(actual) != pin::package_key(wanted) {
            return None;
        }
        let mut choice = None;
        for source in sources.into_iter().flatten() {
            let binding = source.role(name)?;
            let raw = binding.below()?;
            if source.forwarded(name) != Some(raw) {
                return None;
            }
            if raw == actual {
                choice = Some(binding);
            }
        }
        choice
    }

    // Different variants forwarded by the same ordinary subtree do not
    // change which child that subtree actually loads.
    pub(super) fn matches_path(self, other: Self) -> bool {
        self.doc["settings"]["dedupePeers"] == true
            && other.doc["settings"]["dedupePeers"] == true
            && self
                .table
                .get(self.key)
                .zip(other.table.get(other.key))
                .is_some_and(|(a, b)| {
                    a.len() == b.len()
                        && a.iter().all(|(name, left)| {
                            b.get(name).is_some_and(|right| {
                                left == right
                                    || left.below().zip(right.below()).is_some_and(|(x, y)| {
                                        pin::package_key(x) == pin::package_key(y)
                                            && self.forwarded(name) == Some(x)
                                            && other.forwarded(name) == Some(y)
                                    })
                            })
                        })
                })
    }
}
