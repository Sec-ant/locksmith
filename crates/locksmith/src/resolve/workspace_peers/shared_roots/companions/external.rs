//! A changed importer can restore the binding already supplied to every caller
//! of its reader, including callers in an otherwise unchanged workspace.
use super::{Plan, root};
use crate::{
    DocumentKind, Lockfile,
    model::{graph, pin},
    resolve::locked_subtree::{DirectBindings, resolved, verified_subtree},
};
use std::{
    cell::OnceCell,
    collections::{BTreeSet, HashSet},
};

impl Plan {
    pub(super) fn external_projection(
        &self,
        [accepted, native, other, ancestor]: [&Lockfile; 4],
        reader: &str,
        owners: &BTreeSet<&str>,
    ) -> Option<Lockfile> {
        if !self.has_external_owner(owners)
            || !verified_subtree(accepted, other, reader, &mut HashSet::new())
        {
            return None;
        }
        let [before, source, base] =
            [accepted, native, ancestor].map(|lock| lock.project().expect("merge project"));
        let release = pin::package_key(reader);
        let mut scratch = String::new();
        let scopes = OnceCell::new();
        let mut bindings = DirectBindings::new([Some(accepted), Some(native), None]);
        let authorized = |name: &str, old: &str, new: &str, scratch: &mut String| {
            self.0.iter().all(|(id, roots)| {
                roots.iter().any(|pin| {
                    pin.alias == name
                        && pin.provider == new
                        && base["importers"][id][pin.group][name]["specifier"]
                            == source["importers"][id][pin.group][name]["specifier"]
                        && root(base, id, pin.group, name, scratch) == Some(old)
                        && root(before, id, pin.group, name, scratch) == Some(old)
                })
            }) && scopes
                .get_or_init(|| {
                    [accepted, native].map(|lock| {
                        graph::ReverseOwners::with_selections(
                            lock.project().expect("merge project"),
                            lock.peer_selections(DocumentKind::Project),
                        )
                    })
                })
                .iter()
                .all(|owners| {
                    owners.agreed_provider(reader, name, pin::package_key(new)) == Some(new)
                })
        };
        let mut changed = false;
        let witnessed = graph::matching_snapshot_edges(
            &before["snapshots"][reader],
            &source["snapshots"][reader],
            |_, name, from, to| {
                changed |= from != to;
                from == to
                    || graph::declares_peer(source, &source["packages"][release], name)
                        && bindings.matches(0, reader, name, from)
                        && bindings.matches(1, reader, name, to)
                        && resolved(before, name, from, &mut scratch)
                            .zip(resolved(source, name, to, &mut scratch))
                            .is_some_and(|(old, new)| authorized(name, old, new, &mut scratch))
            },
        );
        if !changed || !witnessed {
            return None;
        }

        // Change only the authorized reader in the comparison graph. Each other
        // workspace keeps its original importer record and every other snapshot.
        let mut expected = accepted.clone();
        expected
            .document_mut(DocumentKind::Project)
            .expect("accepted project")["snapshots"][reader] = source["snapshots"][reader].clone();
        let mut unchanged = HashSet::new();
        let mut checked = HashSet::new();
        for &id in owners.iter().filter(|id| !self.0.contains_key(**id)) {
            let importer = &before["importers"][id];
            let mut reaches_change = false;
            for (group, alias, raw) in graph::references(
                importer,
                DocumentKind::Project,
                "importers",
                id,
                true,
                &mut Vec::new(),
            ) {
                let Some(key) = resolved(before, alias, raw, &mut scratch)
                    .filter(|k| !verified_subtree(accepted, &expected, k, &mut unchanged))
                else {
                    continue;
                };
                reaches_change = true;
                if source["importers"][id][group][alias]["specifier"]
                    != importer[group][alias]["specifier"]
                    || root(source, id, group, alias, &mut scratch) != Some(key)
                    || !verified_subtree(native, &expected, key, &mut checked)
                {
                    return None;
                }
            }
            reaches_change.then_some(())?;
        }
        Some(expected)
    }
}
