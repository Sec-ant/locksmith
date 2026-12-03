//! Select locked importer witnesses and restrict merge retries to providers involved in a conflict.
use super::{MergeContext, peer_names};
use crate::{
    LockfileError, Value, model::error::missing, model::graph, model::patch, model::pin,
    model::schema,
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[derive(Default)]
pub(super) struct Preferences {
    importers: BTreeMap<String, BTreeSet<String>>,
    snapshots: BTreeSet<String>,
}

pub(super) fn dependency<'a>(doc: &'a Value, id: &str, name: &str) -> Option<&'a str> {
    let importer = doc.get("importers")?.get(id)?;
    schema::DEPENDENCY_GROUPS
        .iter()
        .find_map(|g| importer.get(*g)?.get(name)?.get("version")?.as_str())
}

/// Two otherwise eligible aliases identify different instances of the same consumer.
pub(crate) struct ConflictingAliases {
    importer: String,
    name: String,
}

impl From<ConflictingAliases> for LockfileError {
    fn from(conflict: ConflictingAliases) -> Self {
        missing(
            &["importers", &conflict.importer, &conflict.name],
            "importer aliases witness different peer bindings",
        )
    }
}

/// Search a declaration in source priority order. Other names may witness its
/// binding only when all eligible inputs lack a direct match and their aliases agree.
pub(crate) fn importer_witness<T, const N: usize>(
    (source, key): (&Value, &str),
    mut inputs: [Option<(usize, &Value)>; N],
    id: &str,
    name: &str,
    mut evidence: impl FnMut(usize, &str) -> Option<T>,
) -> Result<Option<(String, T)>, ConflictingAliases> {
    let locator = pin::package_key(key);
    let patch = patch::hash_in_key(key);
    let mut candidate = |side, other: &Value, declaration: &str, reference: &str| {
        let release = pin::package_key(reference);
        if release != locator
            && locator
                .strip_prefix(declaration)
                .and_then(|v| v.strip_prefix('@'))
                != Some(release)
        {
            return None;
        }
        let snapshots = graph::section(other, "snapshots");
        let snapshot = graph::snapshot_key(declaration, reference, snapshots);
        if pin::package_key(&snapshot) != locator
            || patch::hash_in_key(&snapshot) != patch
            || !snapshots.is_some_and(|s| s.contains_key(&snapshot))
            || !ordinary_edges_match(source, key, other, &snapshot, true)
        {
            return None;
        }
        let bindings = evidence(side, &snapshot)?;
        Some((snapshot, bindings))
    };
    let package = &source["packages"][locator];
    for input in &mut inputs {
        let Some((side, other)) = *input else {
            continue;
        };
        if !other["packages"]
            .get(locator)
            .is_some_and(|entry| graph::same_package(package, entry))
        {
            *input = None;
            continue;
        }
        if let Some(witness) =
            dependency(other, id, name).and_then(|r| candidate(side, other, name, r))
        {
            return Ok(Some(witness));
        }
    }

    let mut witness = None;
    for (side, other) in inputs.into_iter().flatten() {
        let importer = &other["importers"][id];
        for group in schema::DEPENDENCY_GROUPS {
            for (declaration, entry) in graph::section(importer, group).into_iter().flatten() {
                if declaration != name
                    && let Some(reference) = entry["version"].as_str()
                    && let Some(found) = candidate(side, other, declaration, reference)
                {
                    if witness
                        .as_ref()
                        .is_some_and(|(previous, _)| previous != &found.0)
                    {
                        return Err(ConflictingAliases {
                            importer: id.to_owned(),
                            name: name.to_owned(),
                        });
                    }
                    witness.get_or_insert(found);
                }
            }
        }
    }
    Ok(witness)
}

pub(super) fn ordinary_edges_match(
    doc: &Value,
    key: &str,
    other: &Value,
    candidate: &str,
    preserve_versions: bool,
) -> bool {
    children_match(
        doc,
        key,
        other,
        candidate,
        |_| true,
        |name, left, right| {
            !preserve_versions || corresponding_children([doc, other], name, left, right).is_some()
        },
    )
}

/// A witness body can keep pointing into the selected source graph when all
/// its ordinary edges address the same snapshots there.
pub(crate) fn same_ordinary_targets(
    doc: &Value,
    source: &str,
    other: &Value,
    witness: &str,
) -> bool {
    children_match(
        doc,
        source,
        other,
        witness,
        |_| true,
        |name, a, b| {
            corresponding_children([doc, other], name, a, b)
                .is_some_and(|(left, right)| left == right)
        },
    )
}

/// Check the ordinary artifacts and edges before taking a whole peer instance
/// from another input. An optional peer can change the shape of that instance.
pub(crate) fn ordinary_closure_matches(
    doc: &Value,
    key: &str,
    other: &Value,
    witness: &str,
    changed_peer: impl Fn(&str) -> bool,
) -> bool {
    let mut pending = vec![(key.to_owned(), witness.to_owned())];
    let mut seen = HashSet::new();
    while let Some(pair) = pending.pop() {
        if !seen.insert(pair.clone()) {
            continue;
        }
        let (left, right) = pair;
        if !graph::same_package(
            &doc["packages"][pin::package_key(&left)],
            &other["packages"][pin::package_key(&right)],
        ) || !children_match(doc, &left, other, &right, &changed_peer, |name, a, b| {
            let Some(children) = corresponding_children([doc, other], name, a, b) else {
                return false;
            };
            if !a.starts_with("link:") {
                pending.push(children);
            }
            true
        }) {
            return false;
        }
    }
    true
}

fn corresponding_children(
    [doc, other]: [&Value; 2],
    name: &str,
    left: &str,
    right: &str,
) -> Option<(String, String)> {
    if left.starts_with("link:") || right.starts_with("link:") {
        return (left == right).then(|| (left.into(), right.into()));
    }
    let a = graph::snapshot_key(name, left, graph::section(doc, "snapshots"));
    let b = graph::snapshot_key(name, right, graph::section(other, "snapshots"));
    (pin::package_key(&a) == pin::package_key(&b)
        && patch::hash_in_key(&a) == patch::hash_in_key(&b))
    .then_some((a, b))
}

fn children_match(
    doc: &Value,
    key: &str,
    other: &Value,
    candidate: &str,
    ignore_peer: impl Fn(&str) -> bool,
    mut matches: impl FnMut(&str, &str, &str) -> bool,
) -> bool {
    let package = &doc["packages"][pin::package_key(key)];
    if package.get("resolution") != other["packages"][pin::package_key(candidate)].get("resolution")
    {
        return false;
    }
    let current = &doc["snapshots"][key];
    let candidate = &other["snapshots"][candidate];
    let compare =
        |name: &str| package["peerDependencies"].get(name).is_none() || !ignore_peer(name);
    for group in ["dependencies", "optionalDependencies"] {
        for (name, value) in graph::section(current, group).into_iter().flatten() {
            if compare(name)
                && !value
                    .as_str()
                    .zip(candidate[group][name].as_str())
                    .is_some_and(|(a, b)| matches(name, a, b))
            {
                return false;
            }
        }
        if graph::section(candidate, group)
            .into_iter()
            .flatten()
            .any(|(n, _)| compare(n) && current[group].get(n).is_none())
        {
            return false;
        }
    }
    true
}

impl Preferences {
    pub(super) fn contains(&self, id: &str, name: &str) -> bool {
        self.importers
            .get(id)
            .is_some_and(|deps| deps.contains(name))
    }

    pub(super) fn snapshot(&self, key: &str) -> bool {
        self.snapshots.contains(pin::package_key(key))
    }

    // Trace the failed release back to the importer edges that selected it.
    // Allocate the reverse edges only after an unsuccessful merge.
    fn consumers(
        &mut self,
        key: &str,
        docs: [&Value; 3],
        target: usize,
        other: usize,
    ) -> (Vec<(String, String)>, bool) {
        let mut roots = Vec::new();
        let mut changed = false;
        for doc in [docs[target], docs[other]] {
            let Some(records) = graph::section(doc, "snapshots") else {
                continue;
            };
            let mut incoming: HashMap<&str, Vec<&str>> = HashMap::new();
            let mut queue = Vec::new();
            for (parent, body) in records {
                let parent = pin::package_key(parent);
                if parent == pin::package_key(key) {
                    queue.push(parent);
                }
                for group in ["dependencies", "optionalDependencies"] {
                    for (name, dep) in graph::section(body, group).into_iter().flatten() {
                        if let Some(version) = dep.as_str().filter(|v| !v.starts_with("link:")) {
                            let child = graph::snapshot_key(name, version, Some(records));
                            if let Some((child, _)) = records.get_key_value(&child) {
                                incoming
                                    .entry(pin::package_key(child))
                                    .or_default()
                                    .push(parent);
                            }
                        }
                    }
                }
            }
            let mut seen = HashSet::new();
            while let Some(package) = queue.pop() {
                if seen.insert(package) {
                    queue.extend(incoming.get(package).into_iter().flatten().copied());
                    changed |= self.snapshots.insert(package.into());
                }
            }
            for (id, importer) in graph::section(doc, "importers").into_iter().flatten() {
                for group in schema::DEPENDENCY_GROUPS {
                    for (name, dep) in graph::section(importer, group).into_iter().flatten() {
                        if let Some(version) = dep["version"].as_str()
                            && seen.contains(pin::package_key(&graph::snapshot_key(
                                name,
                                version,
                                Some(records),
                            )))
                        {
                            roots.push((id.clone(), name.clone()));
                        }
                    }
                }
            }
        }
        (roots, changed)
    }

    pub(super) fn extend(
        &mut self,
        error: &LockfileError,
        docs: [&Value; 3],
        ctx: &MergeContext<'_>,
    ) -> bool {
        let LockfileError::ResolutionRequired { path, .. } = error else {
            return false;
        };
        let target = ctx.target.index();
        let other = ctx.target.other_index();
        if docs[target] == docs[other] && ctx.configurations[target] == ctx.configurations[other] {
            return false;
        }
        let (mut pending, mut changed) = match path.as_slice() {
            [section, id, name, sub, key, ..] if section == "importers" && sub == "snapshots" => {
                let (mut roots, changed) = self.consumers(key, docs, target, other);
                roots.push((id.clone(), name.clone()));
                (roots, changed)
            }
            [section, id, group, name]
                if section == "importers"
                    && schema::DEPENDENCY_GROUPS.contains(&group.as_str()) =>
            {
                (vec![(id.clone(), name.clone())], false)
            }
            [section, id, name, ..] if section == "importers" && ctx.manifests.contains_key(id) => {
                (vec![(id.clone(), name.clone())], false)
            }
            [section, key, ..] if matches!(section.as_str(), "packages" | "snapshots") => {
                let locator = pin::package_key(key);
                if let (Some(a), Some(b)) = (
                    docs[target]["packages"][locator].get("resolution"),
                    docs[other]["packages"][locator].get("resolution"),
                ) && a != b
                {
                    return false;
                }
                // A matching release on the other branch can already contain
                // the final declarations. Try it before switching its consumers.
                if docs[other]["packages"].get(locator).is_some()
                    && self.snapshots.insert(locator.to_owned())
                {
                    return true;
                }
                self.consumers(key, docs, target, other)
            }
            _ => return false,
        };
        let mut visited = BTreeSet::new();
        while let Some((id, name)) = pending.pop() {
            if !visited.insert((id.clone(), name.clone())) {
                continue;
            }
            let keys = docs.map(|doc| {
                let reference = dependency(doc, &id, &name)?;
                Some(graph::snapshot_key(
                    &name,
                    reference,
                    graph::section(doc, "snapshots"),
                ))
            });
            let old = keys[target].as_deref();
            let available = if let Some(new) = keys[other].as_deref() {
                old.is_none_or(|old| {
                    pin::package_key(old) != pin::package_key(new)
                        || ordinary_edges_match(docs[target], old, docs[other], new, false)
                })
            } else {
                old.is_some_and(|key| docs[other]["packages"].get(pin::package_key(key)).is_some())
            };
            if available {
                changed |= self
                    .importers
                    .entry(id.clone())
                    .or_default()
                    .insert(name.clone());
            }
            for (side, key) in keys.iter().enumerate() {
                let Some(key) = key else {
                    continue;
                };
                for provider in peer_names(docs[side], key) {
                    if dependency(docs[side], &id, &provider).is_some() {
                        pending.push((id.clone(), provider));
                    } else if id != "."
                        && ctx.configuration.resolution.workspace_root_peers
                        && dependency(docs[side], ".", &provider).is_some()
                    {
                        pending.push((".".into(), provider));
                    }
                }
            }
        }
        changed
    }
}
