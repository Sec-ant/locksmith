use std::collections::{BTreeMap, HashSet, btree_map::Entry};
use std::rc::Rc;

use super::Providers;
use crate::{
    Value,
    model::{graph, pin},
    peer,
};

/// A root can bind an adapter whose own peer comes from the importer. Follow
/// differing instances of the same locked release until the two layouts
/// witness an importer version change, retaining the provider's local peers.
pub(super) fn changes(
    peers: &mut peer::Merger<'_>,
    docs: [&Value; 2],
    side: usize,
    previous: &[Providers; 2],
    selected: &Providers,
    [original, observed]: [&Rc<Providers>; 2],
) -> Option<BTreeMap<String, (String, String)>> {
    let other = 1 - side;
    let [source, witness] = [docs[side], docs[other]];
    if !original.iter().any(|(name, old)| {
        observed
            .get(name)
            .is_some_and(|new| old != new && pin::package_key(old) == pin::package_key(new))
    }) {
        return None;
    }
    let mut changes = BTreeMap::new();
    let mut pending = vec![(original.clone(), observed.clone(), None)];
    let mut visited = HashSet::new();
    while let Some((before, after, implicit_provider)) = pending.pop() {
        for (name, old) in before.iter() {
            let Some(new) = after.get(name).filter(|new| *new != old) else {
                continue;
            };
            // A provider pinned by the importer already has its own root
            // projection. An implicit adapter can instead share the root's
            // peer when both source installations record that assignment.
            if (!original.contains_key(name)
                || implicit_provider == Some(true)
                    && original.get(name) == Some(old)
                    && observed.get(name) == Some(new))
                && let Some(from) = previous[side].get(name)
                && let Some(to) = selected.get(name)
                && previous[other].get(name) == Some(to)
                && pin::package_key(from) != pin::package_key(to)
                && graph::matching_child_instances([source; 2], name, from, old).is_some()
                && graph::matching_child_instances([witness; 2], name, to, new).is_some()
            {
                match changes.entry(name.clone()) {
                    Entry::Vacant(entry) => {
                        entry.insert((old.clone(), new.clone()));
                    }
                    Entry::Occupied(entry) => {
                        let (a, b) = entry.get();
                        if a != old || b != new {
                            return None;
                        }
                    }
                }
                continue;
            }
            let Some((left, right)) =
                graph::matching_child_instances([source, witness], name, old, new)
            else {
                continue;
            };
            let implicit_provider =
                implicit_provider.unwrap_or_else(|| !selected.contains_key(name));
            if !visited.insert((left.clone(), right.clone(), implicit_provider))
                || !graph::same_package(
                    &source["packages"][pin::package_key(&left)],
                    &witness["packages"][pin::package_key(&right)],
                )
            {
                continue;
            }
            if let (Some(a), Some(b)) = (
                peers.recorded_bindings(side, &left),
                peers.recorded_bindings(other, &right),
            ) {
                pending.push((a, b, Some(implicit_provider)));
            }
        }
    }
    (!changes.is_empty()).then_some(changes)
}
