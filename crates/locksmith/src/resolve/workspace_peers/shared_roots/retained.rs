//! Restore a retained importer root when its shared descendant moved with a different root.
use super::{Instances, Owner, RootUses, SharedRootEdits, Slot};
use crate::{
    Lockfile, Value, WorkspaceConfig,
    model::{graph, patch, pin, schema},
    resolve::locked_subtree::{
        importers::{ImporterReference, restore_importer_closures},
        resolved,
    },
};
use std::{
    cell::OnceCell,
    collections::{BTreeSet, HashSet},
};

mod links;

type Roots = BTreeSet<Slot>;

impl SharedRootEdits {
    pub(crate) fn retained_splits(locks: [&Lockfile; 3]) -> Roots {
        let docs = locks.map(|lock| lock.project().expect("converged project"));
        let mut roots = Roots::new();
        if std::ptr::eq(docs[1], docs[2]) {
            return roots;
        }
        let adopted = OnceCell::new();
        let paths = OnceCell::new();
        let mut scratch = String::new();
        for edge in super::super::instance_disputes(
            docs[2],
            [docs[0], docs[1]],
            &mut Default::default(),
            super::super::DisputeScope::All,
        ) {
            let raw = &docs[2]["snapshots"][edge.key][edge.group][edge.name];
            if raw != edge.refs[0] || !*adopted.get_or_init(|| has_adopted_root(docs)) {
                continue;
            }
            let [prior, installed] = edge.refs;
            let Some((a, b)) = resolved(docs[0], edge.name, prior, &mut scratch)
                .zip(resolved(docs[1], edge.name, installed, &mut scratch))
                .filter(|&(a, b)| {
                    a != b && resolved(docs[2], edge.name, prior, &mut scratch) == Some(a)
                })
            else {
                continue;
            };
            paths.get_or_init(|| RootUses::new(docs)).retained_roots(
                docs,
                edge.key,
                [a, b],
                &mut roots,
            );
        }
        roots
    }

    pub(crate) fn linked_consumers(
        roots: &Roots,
        inputs: [&Lockfile; 2],
    ) -> Option<links::LinkedConsumers> {
        links::shared_consumers(roots, inputs)
    }

    pub(crate) fn restore_retained(
        roots: &Roots,
        native: &Lockfile,
        approved: &Lockfile,
        previous: &Lockfile,
        config: &WorkspaceConfig,
    ) -> Option<Lockfile> {
        restore_importer_closures(
            roots,
            ImporterReference::Keep,
            native,
            approved,
            previous,
            config,
        )
    }
}

fn has_adopted_root(docs: [&Value; 3]) -> bool {
    graph::section(docs[2], "importers")
        .into_iter()
        .flatten()
        .any(|(id, root)| {
            schema::DEPENDENCY_GROUPS.into_iter().any(|g| {
                graph::section(root, g)
                    .into_iter()
                    .flatten()
                    .any(|(name, p)| {
                        let a = docs[0]["importers"][id][g][name]["version"].as_str();
                        let c = p["version"].as_str();
                        a.zip(c).is_some_and(|(a, c)| {
                            a != c
                                && docs[1]["importers"][id][g][name]["version"] == c
                                && pin::package_key(a) != pin::package_key(c)
                        })
                    })
            })
        })
}

impl RootUses<'_> {
    fn retained_roots(&self, docs: [&Value; 3], reader: &str, start: [&str; 2], roots: &mut Roots) {
        let mut pending = vec![start];
        let mut seen = HashSet::from([start]);
        let mut scratch = String::new();
        while let Some([a, b]) = pending.pop() {
            for (group, name, raw) in graph::dep_edges(&docs[2]["snapshots"][a]) {
                let old = raw.as_str().expect("validated dependency");
                let Some(new) = docs[1]["snapshots"][b][group][name]
                    .as_str()
                    .filter(|_| docs[0]["snapshots"][a][group][name] == old)
                else {
                    continue;
                };
                let Some((prev, next)) = resolved(docs[0], name, old, &mut scratch).zip(resolved(
                    docs[1],
                    name,
                    new,
                    &mut scratch,
                )) else {
                    continue;
                };
                if prev == next
                    || resolved(docs[2], name, old, &mut scratch) != Some(prev)
                    || pin::package_key(prev) != pin::package_key(next)
                    || patch::hash_in_key(prev) != patch::hash_in_key(next)
                    || !seen.insert([prev, next])
                {
                    continue;
                }
                let suppliers = [prev, next, next];
                if !suppliers.contains(&reader)
                    && (self.parents.contains_key(&suppliers)
                        || self.importers.contains_key(&suppliers))
                {
                    self.add_native_roots(docs, reader, suppliers, roots);
                }
                pending.push([prev, next]);
            }
        }
    }

    fn add_native_roots(
        &self,
        docs: [&Value; 3],
        reader: &str,
        providers: Instances<'_>,
        roots: &mut Roots,
    ) {
        let readers =
            self.branches_matching([reader; 3], providers, |[a, b, out]| a == b && b == out);
        let mut scratch = String::new();
        for (owner, adopted) in self.branches_avoiding(providers, [reader; 3], Some(1)) {
            let Owner::Importer(id) = owner else {
                continue;
            };
            for r in readers.get(&owner).into_iter().flatten().filter(|r| {
                adopted.iter().any(|s| {
                    pin::package_key(s[0]) != pin::package_key(s[1])
                        && (0..3).all(|i| r[i] != s[i] && providers[i] != s[i])
                })
            }) {
                for group in schema::DEPENDENCY_GROUPS {
                    for (alias, entry) in graph::section(&docs[2]["importers"][id], group)
                        .into_iter()
                        .flatten()
                    {
                        if [0, 1]
                            .into_iter()
                            .all(|i| docs[i]["importers"][id][group][alias] == *entry)
                            && entry["version"].as_str().is_some_and(|raw| {
                                docs.into_iter()
                                    .all(|d| resolved(d, alias, raw, &mut scratch) == Some(r[0]))
                            })
                        {
                            roots.insert((id.to_owned(), group, alias.clone()));
                        }
                    }
                }
            }
        }
    }
}
