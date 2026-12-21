//! Copy complete approved importer subtrees while protecting every independent caller.
use super::{resolved, verified_subtree};
use crate::{
    DocumentKind, Lockfile, WorkspaceConfig,
    model::{graph, pin},
};
use std::collections::{BTreeSet, HashSet};

pub(in crate::resolve) type ImporterSlots = BTreeSet<(String, &'static str, String)>;

#[derive(Clone, Copy)]
pub(in crate::resolve) enum ImporterReference {
    Keep,
    FromSource,
}

pub(in crate::resolve) fn restore_importer_closures(
    roots: &ImporterSlots,
    reference: ImporterReference,
    native: &Lockfile,
    approved: &Lockfile,
    previous: &Lockfile,
    config: &WorkspaceConfig,
) -> Option<Lockfile> {
    if roots.is_empty() {
        return None;
    }
    let source = native.project().expect("installed project");
    let output = previous.project().expect("converged project");
    let kind = DocumentKind::Project;
    let mut donor = HashSet::new();
    let mut prior = HashSet::new();
    let mut edits = Vec::new();
    let mut scratch = String::new();
    for (id, group, alias) in roots {
        let raw = source["importers"][id][*group][alias]["version"].as_str()?;
        let key = resolved(source, alias, raw, &mut scratch)?;
        let old = match reference {
            ImporterReference::Keep => {
                let old = resolved(output, alias, raw, &mut scratch)?;
                if old != key {
                    return None;
                }
                old
            }
            ImporterReference::FromSource => {
                let entry = &output["importers"][id][*group][alias];
                if entry["specifier"] != source["importers"][id][*group][alias]["specifier"] {
                    return None;
                }
                edits.push((id, *group, alias, raw));
                resolved(output, alias, entry["version"].as_str()?, &mut scratch)?
            }
        };
        if !verified_subtree(native, approved, key, &mut donor)
            || !verified_subtree(previous, previous, old, &mut prior)
        {
            return None;
        }
    }
    let mut staged = previous.clone();
    let mut changed = Vec::new();
    {
        let doc = staged.document_mut(kind).expect("converged project");
        for key in donor {
            let pkg = pin::package_key(key);
            if let Some(existing) = doc["packages"].get(pkg) {
                if !graph::same_package(existing, &source["packages"][pkg]) {
                    return None;
                }
            } else {
                doc["packages"][pkg] = source["packages"][pkg].clone();
            }
            if doc["snapshots"].get(key) != source["snapshots"].get(key)
                || !native.same_project_peers(previous, key)
            {
                doc["snapshots"][key] = source["snapshots"][key].clone();
                changed.push(key.to_owned());
            }
        }
        for (id, group, alias, raw) in edits {
            doc["importers"][id][group][alias]["version"] = raw.into();
        }
        graph::prune_scoped(doc, kind, output, Some(config)).ok()?;
    }
    staged.adopt_project_peers(native, &changed);
    staged.checked_project_with_config(Some(config)).ok()?;
    let after = staged.project().expect("staged project");
    if !matches_importer_closures(roots, native, &staged) {
        return None;
    }
    let mut external = HashSet::new();
    for (id, project) in graph::section(output, "importers").into_iter().flatten() {
        for (group, alias, raw) in
            graph::references(project, kind, "importers", id, true, &mut Vec::new())
        {
            if matches!(reference, ImporterReference::FromSource)
                && roots.contains(&(id.clone(), group, alias.to_owned()))
            {
                continue;
            }
            let old = resolved(output, alias, raw, &mut scratch);
            if old != resolved(after, alias, raw, &mut scratch) {
                return None;
            }
            if let Some(key) = old
                && !roots.contains(&(id.clone(), group, alias.to_owned()))
                && !verified_subtree(previous, &staged, key, &mut external)
            {
                return None;
            }
        }
    }
    // An original orphan may also reference a record in the restored component.
    for key in graph::section(output, "snapshots")
        .into_iter()
        .flatten()
        .map(|(key, _)| key.as_str())
    {
        if !prior.contains(key) && !verified_subtree(previous, &staged, key, &mut external) {
            return None;
        }
    }
    Some(staged)
}

/// Check the complete source instance at every selected importer slot, including
/// the runtime dependencies of any workspace reached through a link.
pub(in crate::resolve) fn matches_importer_closures(
    roots: &ImporterSlots,
    native: &Lockfile,
    target: &Lockfile,
) -> bool {
    let source = native.project().expect("installed project");
    let checked = target.project().expect("checked project");
    let mut seen = HashSet::new();
    let mut scratch = String::new();
    roots.iter().all(|(id, group, alias)| {
        let key = source["importers"][id][*group][alias]["version"]
            .as_str()
            .and_then(|r| resolved(source, alias, r, &mut scratch));
        key.is_some_and(|k| {
            checked["importers"][id][*group][alias]["version"]
                .as_str()
                .and_then(|r| resolved(checked, alias, r, &mut scratch))
                == Some(k)
                && verified_subtree(native, target, k, &mut seen)
        })
    }) && linked_subtrees(native, target, &mut seen)
}

/// A workspace link loads the target importer's runtime dependencies.
fn linked_subtrees<'a>(
    source: &'a Lockfile,
    target: &Lockfile,
    records: &mut HashSet<&'a str>,
) -> bool {
    let old = source.project().expect("source project");
    let new = target.project().expect("target project");
    let links = [old, new].map(|d| graph::LinkedProjects::new(d.get("importers")));
    let mut scanned = HashSet::new();
    let mut importers = HashSet::new();
    let mut pending = Vec::new();
    let mut scratch = String::new();
    loop {
        for &key in records.iter() {
            if !scanned.insert(key) {
                continue;
            }
            let raw = graph::dep_edges(&old["snapshots"][key]).filter_map(|(_, _, v)| v.as_str());
            let below = source
                .project_peer_selection(key)
                .into_iter()
                .flatten()
                .filter_map(|(_, p)| match p {
                    graph::PeerBinding::Below(v) => Some(v.as_str()),
                    _ => None,
                });
            pending.extend(
                raw.chain(below)
                    .filter_map(|v| v.strip_prefix("link:"))
                    .map(|v| (".".to_owned(), v)),
            );
        }
        if pending.is_empty() {
            return true;
        }
        while let Some((from, path)) = pending.pop() {
            let ids = links.each_ref().map(|l| l.resolve(&from, path));
            if ids[0] != ids[1] {
                return false;
            }
            let id = &ids[0];
            if !importers.insert(id.clone()) {
                continue;
            }
            let project = old["importers"].get(id);
            let other = new["importers"].get(id);
            if ["dependencies", "optionalDependencies", "dependenciesMeta"]
                .into_iter()
                .any(|group| project.and_then(|p| p.get(group)) != other.and_then(|p| p.get(group)))
                || project.is_some() != other.is_some()
            {
                return false;
            }
            let Some(project) = project else {
                continue;
            };
            for (_, name, raw) in graph::references(
                project,
                DocumentKind::Project,
                "importers",
                id,
                false,
                &mut Vec::new(),
            ) {
                if let Some(path) = raw.strip_prefix("link:") {
                    pending.push((id.clone(), path));
                    continue;
                }
                let first = resolved(old, name, raw, &mut scratch);
                if first != resolved(new, name, raw, &mut scratch)
                    || first.is_some_and(|key| !verified_subtree(source, target, key, records))
                {
                    return false;
                }
            }
        }
    }
}
