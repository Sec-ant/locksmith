//! A retained package and a workspace it loads can observe the same native instance.
use super::Roots;
use crate::WorkspaceConfig;
use crate::resolve::locked_subtree::{
    importers::{ImporterReference, matches_importer_closures, restore_importer_closures},
    paths::matches_paths,
};

pub(crate) struct LinkedConsumers {
    roots: Roots,
    slots: Roots,
    observed: HashSet<String>,
}
use crate::{
    Lockfile,
    model::{pin, workspace_links},
    resolve::locked_subtree::{
        paths::{Graph, Node},
        resolved, verified_subtree,
    },
};
use std::collections::{HashMap, HashSet};

pub(super) fn shared_consumers(
    roots: &Roots,
    [base, native]: [&Lockfile; 2],
) -> Option<LinkedConsumers> {
    let [old, source] = [base, native].map(|l| l.project().expect("checked project"));
    let br = |key: &str| base.project_peer_selection(key);
    let cr = |key: &str| native.project_peer_selection(key);
    let b = Graph::new(old, &br);
    let c = Graph::new(source, &cr);
    let mut pending = Vec::new();
    let mut scratch = String::new();
    for (id, group, alias) in roots {
        let keys = [old, source].map(|d| {
            d["importers"][id][*group][alias]["version"]
                .as_str()
                .and_then(|r| resolved(d, alias, r, &mut scratch))
        });
        pending.push(((Node::Snapshot(keys[0]?), Node::Snapshot(keys[1]?)), None));
    }
    let mut seen = HashSet::new();
    let mut direct = HashSet::new();
    let mut pairs = HashMap::<_, HashSet<usize>>::new();
    let mut slots = HashMap::new();
    while let Some(((before, current), which)) = pending.pop() {
        if !seen.insert((before, current, which)) {
            continue;
        }
        if let (Node::Snapshot(a), Node::Snapshot(n)) = (before, current)
            && a != n
        {
            if pin::package_parts(a).map(|x| x.0) != pin::package_parts(n).map(|x| x.0) {
                continue;
            }
            if let Some(slot) = which {
                pairs.entry((a, n)).or_default().insert(slot);
            } else {
                direct.insert((a, n));
            }
        }
        c.edges(current, |group, alias, r| {
            let Some(raw) = b.raw(before, group, alias) else {
                return;
            };
            let Some(a) = b.resolve(before, alias, raw, &mut scratch) else {
                return;
            };
            let Some(n) = c.resolve(current, alias, r, &mut scratch) else {
                return;
            };
            let next = match (a, n) {
                (Node::Importer(i), Node::Importer(j))
                    if i == j && workspace_links::same_link_target(raw, r) =>
                {
                    None
                }
                (Node::Snapshot(_), Node::Snapshot(_)) => {
                    if let Node::Importer(id) = current {
                        let Some(g) = group else {
                            return;
                        };
                        if g == "devDependencies" {
                            return;
                        }
                        let num = slots.len();
                        Some(
                            *slots
                                .entry((id.to_owned(), g, alias.to_owned()))
                                .or_insert(num),
                        )
                    } else {
                        which
                    }
                }
                _ => return,
            };
            pending.push(((a, n), next));
        });
    }
    let wanted: HashSet<_> = direct
        .iter()
        .filter_map(|p| pairs.get(p))
        .flatten()
        .copied()
        .collect();
    let eligible: Roots = slots
        .into_iter()
        .filter_map(|(slot, id)| wanted.contains(&id).then_some(slot))
        .collect();
    if eligible.is_empty() {
        return None;
    }
    let observed = direct
        .into_iter()
        .filter(|p| pairs.contains_key(p))
        .flat_map(|(a, b)| [a.to_owned(), b.to_owned()])
        .collect();
    Some(LinkedConsumers {
        roots: roots.clone(),
        slots: eligible,
        observed,
    })
}

impl LinkedConsumers {
    pub(crate) fn matches(&self, source: &Lockfile, target: &Lockfile) -> bool {
        matches_importer_closures(&self.roots, source, target)
    }
    pub(crate) fn restore(
        &self,
        [base, native]: [&Lockfile; 2],
        approved: &Lockfile,
        previous: &Lockfile,
        config: &WorkspaceConfig,
    ) -> Option<Lockfile> {
        let [old, source, output] =
            [base, native, previous].map(|l| l.project().expect("checked project"));
        let mut scratch = String::new();
        let mut expanded = self.roots.clone();
        let mut verified = HashSet::new();
        let mut kept = HashSet::new();
        for slot @ (id, g, alias) in &self.slots {
            let raw = output["importers"][id][*g][alias]["version"].as_str()?;
            let key = resolved(output, alias, raw, &mut scratch)?;
            let installed = source["importers"][id][*g][alias]["version"]
                .as_str()
                .and_then(|r| resolved(source, alias, r, &mut scratch));
            if installed == Some(key) && verified_subtree(native, previous, installed?, &mut kept) {
                continue;
            }
            let original = old["importers"][id][*g][alias]["version"]
                .as_str()
                .and_then(|r| resolved(old, alias, r, &mut scratch));
            if original != Some(key) || !verified_subtree(base, previous, key, &mut verified) {
                return None;
            }
            expanded.insert(slot.clone());
        }

        if expanded.len() == self.roots.len() {
            return None;
        }
        let restored = restore_importer_closures(
            &expanded,
            ImporterReference::FromSource,
            native,
            approved,
            previous,
            config,
        )?;
        let observed = self.observed.iter().map(String::as_str).collect();
        (matches_paths(native, &restored, &observed) && matches_paths(&restored, native, &observed))
            .then_some(restored)
    }
}
