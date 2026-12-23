//! Keep an exclusively adopted installation's complete consumer records together
//! when no one-at-a-time peer substitution preserves its descendant requirements.
use super::{Dispute, LocalEdit, local::sibling};
use crate::{
    DocumentKind, Lockfile, Value, WorkspaceConfig,
    model::{graph, pin, schema},
    resolve::{
        WorkspaceProjects,
        locked_subtree::{matching_children, resolved},
        required_peers,
    },
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

pub(super) fn restore(
    [result, native, other]: [&Lockfile; 3],
    (owners, paths): (&BTreeSet<&str>, &graph::ReverseOwners<'_>),
    conflicts: &[Dispute<'_>],
    side: usize,
    config: &WorkspaceConfig,
    projects: &WorkspaceProjects<'_>,
) -> Option<Vec<LocalEdit>> {
    let [doc, source] = [result, native].map(|lock| lock.project().expect("project graph"));
    let witnessed = |key: &str| {
        let release = pin::package_key(key);
        let package = &doc["packages"][release];
        package["resolution"]["integrity"].is_string()
            && source["packages"].get(release) == Some(package)
            && result.same_project_peers(native, key)
    };
    if !owners
        .iter()
        .all(|&p| witnessed(p) && doc["snapshots"][p] == source["snapshots"][p])
    {
        return None;
    }
    let mut edits = BTreeMap::<_, Vec<_>>::new();
    let mut scratch = String::new();
    for peer in conflicts {
        let raw = peer.refs[side];
        if doc["snapshots"][peer.key][peer.group][peer.name] == raw {
            continue;
        }
        let mut inside = false;
        let mut outside = false;
        let choice = sibling(doc, paths, peer.key, peer.name, |parent| {
            if owners.contains(parent) {
                inside = true;
            } else {
                outside = true;
            }
        });
        if !inside {
            continue;
        }
        let Some(selected) = choice else { continue };
        if outside {
            continue;
        }
        if resolved(source, peer.name, raw, &mut scratch) != Some(selected)
            || resolved(doc, peer.name, raw, &mut scratch) != Some(selected)
            || !witnessed(selected)
            || doc["snapshots"][selected] != source["snapshots"][selected]
        {
            return None;
        }
        edits
            .entry(peer.key)
            .or_default()
            .push((peer.group, peer.name, raw));
    }
    // The disputed edge that identified these ordinary owners contributes
    // at least one edit. Its selected instance is already live in this graph.
    let targets: BTreeSet<_> = edits.keys().copied().collect();
    let owned =
        graph::ReverseOwners::with_selections(doc, result.peer_selections(DocumentKind::Project));
    let mut adopted = source_adoption([result, native, other], &owned);
    if !targets
        .iter()
        .chain(owners)
        .all(|key| adopted(key, &|_, _| false).is_some())
    {
        return None;
    }
    let mut staged = result.clone();
    let output = staged
        .document_mut(DocumentKind::Project)
        .expect("project graph");
    let mut plan = Vec::new();
    for (key, choices) in edits {
        if !witnessed(key) {
            return None;
        }
        let record = &mut output["snapshots"][key];
        for (group, name, raw) in choices {
            record[group][name] = raw.into();
            plan.push((key.to_owned(), group, name.to_owned(), raw.to_owned()));
        }
        if record != &source["snapshots"][key] {
            return None;
        }
    }
    required_peers::preserves_adopted_group([result, native, &staged], &targets, config, projects)
        .then_some(plan)
}

#[derive(Default)]
struct RootOrigins<'a> {
    foreign: bool,
    retained_by: Vec<&'a str>,
}

type RootWitness<'a> = dyn Fn(&str, &str) -> bool + 'a;

/// Trace every owning importer slot through the same concrete source path.
/// A root retained from both branches needs evidence from its own importer.
pub(super) fn source_adoption<'a>(
    [result, native, alternative]: [&'a Lockfile; 3],
    parents: &'a graph::ReverseOwners<'a>,
) -> impl FnMut(&str, &RootWitness<'_>) -> Option<BTreeSet<&'a str>> + 'a {
    let [doc, source, other] =
        [result, native, alternative].map(|lock| lock.project().expect("project graph"));
    let mut roots = HashMap::new();
    let mut scratch = String::new();
    for (id, importer) in graph::section(doc, "importers").into_iter().flatten() {
        for group in schema::DEPENDENCY_GROUPS {
            for (alias, entry) in graph::section(importer, group).into_iter().flatten() {
                let Some(key) = entry["version"]
                    .as_str()
                    .and_then(|v| resolved(doc, alias, v, &mut scratch))
                else {
                    continue;
                };
                let mut selects = |lock: &Value| {
                    lock["importers"][id][group][alias]["version"]
                        .as_str()
                        .and_then(|v| resolved(lock, alias, v, &mut scratch))
                        == Some(key)
                };
                let origin = roots.entry(key).or_insert_with(RootOrigins::default);
                if !selects(source) {
                    origin.foreign = true;
                } else if selects(other) {
                    origin.retained_by.push(id.as_str());
                }
            }
        }
    }
    let mut matched = HashMap::new();
    move |target, attests| {
        let mut pending = vec![target];
        let mut seen = HashSet::new();
        let mut witnessed = BTreeSet::new();
        while let Some(current) = pending.pop() {
            if !seen.insert(current) {
                continue;
            }
            if let Some((&root, origin)) = roots.get_key_value(current) {
                if origin.foreign || !origin.retained_by.iter().all(|id| attests(id, root)) {
                    return None;
                }
                let closure = matched.entry(root).or_insert_with(|| {
                    let mut stack = vec![root];
                    let mut covered = HashSet::new();
                    let mut visited = HashSet::new();
                    while let Some(parent) = stack.pop() {
                        let release = pin::package_key(parent);
                        if visited.insert(parent)
                            && doc["packages"][release] == source["packages"][release]
                            && result.same_adopted_path_peers(native, parent)
                        {
                            covered.insert(parent);
                            matching_children(source, doc, parent, &mut scratch, |child| {
                                stack.push(child)
                            });
                        }
                    }
                    covered
                });
                if !closure.contains(target) {
                    return None;
                }
                witnessed.extend(parents.importers_of(root));
            }
            pending.extend(parents.parents_of(current));
        }
        (!witnessed.is_empty()).then_some(witnessed)
    }
}
