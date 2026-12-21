//! Restore one native ordinary component observed through retained and newly adopted readers.
use super::super::{Contexts, inherited::ChildWitness, instance, registry_instance};
use crate::{
    Conflict, DocumentKind, Lockfile, LockfileError, Value, WorkspaceConfig,
    model::{graph, pin},
    resolve::locked_subtree::{adopted_paths, immutable_subtree, paths::matches_paths},
};
use std::collections::{BTreeSet, HashSet};

pub(crate) fn installed_component(
    [base, native]: [&Lockfile; 2],
    assembled: &Lockfile,
    conflicts: &[Conflict],
    retained: &[String],
    excluded: [&BTreeSet<String>; 2],
    config: &WorkspaceConfig,
) -> Result<Option<Lockfile>, LockfileError> {
    let [old, source, out] = [base, native, assembled].map(|l| l.project().expect("project graph"));
    let mut contexts = Contexts::new([base, native]);
    let mut common = HashSet::new();
    let mut certified = HashSet::new();
    let mut adopted_owners = HashSet::new();
    let mut anchors = HashSet::new();
    let paths = std::cell::OnceCell::new();
    let parents = std::cell::OnceCell::new();
    for key in conflicts
        .iter()
        .map(|c| c.path[1].as_str())
        .chain(retained.iter().map(String::as_str))
    {
        if !super::same_artifact([old, source], key, key) || !base.same_project_peers(native, key) {
            continue;
        }
        for (group, alias, before) in graph::dep_edges(&old["snapshots"][key]) {
            let Some(after) = source["snapshots"][key][group][alias].as_str() else {
                continue;
            };
            if before == after
                || !contexts.ordinary_edge(0, key, alias)
                || !contexts.ordinary_edge(1, key, alias)
            {
                continue;
            }
            let Some((b, c)) = before
                .as_str()
                .and_then(|r| instance(old, alias, r))
                .zip(instance(source, alias, after))
            else {
                continue;
            };
            if registry_instance(old, b, config)
                .zip(registry_instance(source, c, config))
                .is_none_or(|((a, _), (b, _))| a != b)
                || contexts.keeps_unbound_transitives(key, b, c, |sibling| {
                    immutable_subtree(base, native, sibling, &mut common)
                }) != Some(ChildWitness::RestoresPeer)
            {
                continue;
            }
            let paths = paths.get_or_init(|| adopted_paths(old, source, out));
            let parents = parents.get_or_init(|| {
                graph::ReverseOwners::with_selections(
                    source,
                    native.peer_selections(DocumentKind::Project),
                )
            });
            let unresolved = conflicts.iter().any(|c| c.path[1] == key);
            let mut witnesses = parents
                .parents_of(key)
                .filter(|owner| paths.contains_key(owner))
                .filter(|owner| {
                    new_caller_needs([source, out], owner, key, (group, alias, c), unresolved)
                })
                .peekable();
            if witnesses.peek().is_none() {
                continue;
            }
            adopted_owners.extend(witnesses);
            let mut retained_readers = parents
                .parents_of(key)
                .filter(|parent| {
                    super::same_artifact([old, source], parent, parent)
                        && same_reader_edge([old, source], parent, key)
                        && [old, source].into_iter().zip([b, c]).all(|(d, target)| {
                            graph::dependency(&d["snapshots"][parent], alias)
                                .and_then(|(_, r)| instance(d, alias, r))
                                == Some(target)
                        })
                })
                .peekable();
            if retained_readers.peek().is_none() {
                return Err(crate::model::error::missing(
                    &["snapshots", key, group, alias],
                    "the newly adopted caller shares this ordinary dependency with another reader in its installation",
                ));
            }
            anchors.extend(retained_readers);
            certified.insert(key);
        }
    }
    if anchors.is_empty()
        || conflicts
            .iter()
            .any(|c| !certified.contains(c.path[1].as_str()))
    {
        return Ok(None);
    }
    restore(
        [base, native],
        assembled,
        &anchors,
        &adopted_owners,
        &certified,
        excluded,
        config,
    )
    .map(Some)
}

fn restore(
    [base, native]: [&Lockfile; 2],
    assembled: &Lockfile,
    anchors: &HashSet<&str>,
    adopted_owners: &HashSet<&str>,
    certified: &HashSet<&str>,
    excluded: [&BTreeSet<String>; 2],
    config: &WorkspaceConfig,
) -> Result<Lockfile, LockfileError> {
    let old = base.project().expect("original project");
    let source = native.project().expect("installed project");
    let failure = || {
        crate::model::error::missing(
            &[
                "snapshots",
                certified.iter().min().expect("certified reader"),
            ],
            "the installed ordinary dependency component would change an independently owned instance",
        )
    };
    let mut donor = HashSet::new();
    let mut previous = HashSet::new();
    for root in anchors {
        if !immutable_subtree(native, native, root, &mut donor)
            || !immutable_subtree(base, base, root, &mut previous)
        {
            return Err(failure());
        }
    }
    if donor.iter().any(|key| excluded[1].contains(*key))
        || previous.iter().any(|key| excluded[0].contains(*key))
    {
        return Err(failure());
    }
    native.checked_project_with_config(Some(config))?;
    let mut trial = assembled.clone();
    let kind = DocumentKind::Project;
    let mut changed = Vec::new();
    {
        let doc = trial.document_mut(kind).expect("assembled project");
        for &key in &donor {
            let pkg = pin::package_key(key);
            if doc["packages"]
                .get(pkg)
                .is_some_and(|body| !graph::same_package(body, &source["packages"][pkg]))
            {
                return Err(failure());
            }
            if doc["packages"].get(pkg).is_none() {
                doc["packages"][pkg] = source["packages"][pkg].clone();
            }
            if doc["snapshots"].get(key) != source["snapshots"].get(key)
                || !native.same_project_peers(assembled, key)
            {
                if let Some(existing) = doc["snapshots"].get(key)
                    && !(graph::same_snapshot(existing, &old["snapshots"][key])
                        && assembled.same_project_peers(base, key))
                {
                    return Err(failure());
                }
                doc["snapshots"][key] = source["snapshots"][key].clone();
                changed.push(key.to_owned());
            }
        }
    }
    trial.adopt_project_peers(native, &changed);
    let mut verified = HashSet::new();
    if !anchors
        .iter()
        .chain(adopted_owners)
        .all(|key| immutable_subtree(native, &trial, key, &mut verified))
    {
        return Err(failure());
    }
    if !matches_paths(&trial, base, anchors) {
        return Err(failure());
    }
    donor.extend(previous);
    if !matches_paths(native, &trial, &donor) || !matches_paths(&trial, native, &donor) {
        return Err(failure());
    }
    Ok(trial)
}

/// The owning parent reaches the disputed reader through the same concrete slot.
fn same_reader_edge([a, b]: [&Value; 2], parent: &str, reader: &str) -> bool {
    graph::dep_edges(&a["snapshots"][parent]).any(|(group, alias, raw)| {
        raw.as_str().and_then(|r| instance(a, alias, r)) == Some(reader)
            && selected(b, parent, group, alias) == Some(reader)
    })
}

fn selected<'a>(doc: &'a Value, parent: &str, group: &str, alias: &str) -> Option<&'a str> {
    instance(doc, alias, doc["snapshots"][parent][group][alias].as_str()?)
}

/// An adopted caller uses two different direct dependencies that share one instance.
/// The installed assignment becomes relevant only if those paths conflict or split.
fn new_caller_needs(
    [native, out]: [&Value; 2],
    parent: &str,
    reader: &str,
    (group, alias, target): (&str, &str, &str),
    unresolved: bool,
) -> bool {
    if !same_reader_edge([native, out], parent, reader) {
        return false;
    }
    let reader_target = selected(out, reader, group, alias);
    graph::dep_edges(&native["snapshots"][parent]).any(|(g, n, raw)| {
        let Some(sibling) = raw.as_str().and_then(|r| instance(native, n, r)) else {
            return false;
        };
        if sibling == reader {
            return false;
        }
        let Some((child_group, r)) = graph::dependency(&native["snapshots"][sibling], alias) else {
            return false;
        };
        instance(native, alias, r) == Some(target)
            && (unresolved
                || selected(out, parent, g, n).and_then(|k| selected(out, k, child_group, alias))
                    != reader_target)
    })
}
