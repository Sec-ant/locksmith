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
    pub(super) peer_sources: super::assembly::PeerSources,
    pub(super) shared_roots: super::SharedRootEdits,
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

/// How the caller uses the ordinary dependency pins of an importer witness.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum WitnessUse {
    /// The full snapshot may be adopted, so its ordinary children must select the same releases.
    AdoptSnapshot,
    /// Borrow peer bindings while keeping the selected ordinary graph and its release pins.
    ProjectBindings,
    /// Confirm an indirect provider change on this exact importer edge.
    DirectBindings,
}

/// Search a declaration in source priority order. Other names may witness its
/// binding only when all eligible inputs lack a direct match and their aliases agree.
/// The caller determines whether the selected ordinary graph is retained or adopted.
pub(crate) fn importer_witness<T, const N: usize>(
    (source, key): (&Value, &str),
    mut inputs: [Option<(usize, &Value)>; N],
    id: &str,
    name: &str,
    usage: WitnessUse,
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
            || !children_match(source, key, other, &snapshot, |name, left, right| {
                graph::matching_child_instances([source, other], name, left, right).is_some()
                    || (usage != WitnessUse::AdoptSnapshot
                        && source["packages"][locator]["resolution"]["integrity"].is_string()
                        && can_keep_child([source, other], name, left, right))
            })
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

    if usage == WitnessUse::DirectBindings {
        return Ok(None);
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

// Different registry releases can witness the parent's bindings when the
// caller retains the old child and separately proves any changed peers.
fn can_keep_child([source, candidate]: [&Value; 2], name: &str, left: &str, right: &str) -> bool {
    let old = graph::snapshot_key(name, left, graph::section(source, "snapshots"));
    let new = graph::snapshot_key(name, right, graph::section(candidate, "snapshots"));
    source["snapshots"].get(&old).is_some()
        && candidate["snapshots"].get(&new).is_some()
        && source["packages"][pin::package_key(&old)]["resolution"]["integrity"].is_string()
        && patch::hash_in_key(&old) == patch::hash_in_key(&new)
        && crate::RegistryRequest::manifest(&old)
            .zip(crate::RegistryRequest::manifest(&new))
            .is_some_and(|(a, b)| a.name() == b.name())
}

pub(super) fn ordinary_edges_match(
    doc: &Value,
    key: &str,
    other: &Value,
    candidate: &str,
    preserve_versions: bool,
) -> bool {
    if doc["packages"][pin::package_key(key)].get("resolution")
        != other["packages"][pin::package_key(candidate)].get("resolution")
    {
        return false;
    }
    children_match(doc, key, other, candidate, |name, left, right| {
        !preserve_versions
            || graph::matching_child_instances([doc, other], name, left, right).is_some()
    })
}

fn children_match(
    doc: &Value,
    key: &str,
    other: &Value,
    candidate: &str,
    mut matches: impl FnMut(&str, &str, &str) -> bool,
) -> bool {
    let package = &doc["packages"][pin::package_key(key)];
    let current = &doc["snapshots"][key];
    let candidate = &other["snapshots"][candidate];
    let compare = |name: &str| package["peerDependencies"].get(name).is_none();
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

/// Retry inputs are immutable within a resolution pass. Build the reverse
/// release graph once on demand instead of rescanning every snapshot per retry.
#[derive(Default)]
pub(super) struct ConsumerIndex<'a> {
    present: HashSet<&'a str>,
    incoming: HashMap<&'a str, Vec<&'a str>>,
    roots: Vec<(String, &'a str, &'a str)>,
}

impl<'a> ConsumerIndex<'a> {
    fn new(doc: &'a Value) -> Self {
        let mut result = Self::default();
        let Some(records) = graph::section(doc, "snapshots") else {
            return result;
        };
        for (parent, body) in records {
            let parent = pin::package_key(parent);
            result.present.insert(parent);
            for group in ["dependencies", "optionalDependencies"] {
                for (name, dep) in graph::section(body, group).into_iter().flatten() {
                    if let Some(version) = dep.as_str().filter(|v| !v.starts_with("link:")) {
                        let child = graph::snapshot_key(name, version, Some(records));
                        if let Some((child, _)) = records.get_key_value(&child) {
                            result
                                .incoming
                                .entry(pin::package_key(child))
                                .or_default()
                                .push(parent);
                        }
                    }
                }
            }
        }
        for (id, importer) in graph::section(doc, "importers").into_iter().flatten() {
            for group in schema::DEPENDENCY_GROUPS {
                for (name, dep) in graph::section(importer, group).into_iter().flatten() {
                    if let Some(version) = dep["version"].as_str() {
                        let key = graph::snapshot_key(name, version, Some(records));
                        result
                            .roots
                            .push((pin::package_key(&key).to_owned(), id, name));
                    }
                }
            }
        }
        result
    }
}

impl Preferences {
    /// Migration's target is the baseline. Seed the opposite source only
    /// for requested importer edges, including when a retry restarts selection.
    pub(super) fn initial(bootstrap: &super::Bootstrap<'_>) -> Self {
        let mut preferences = Self::default();
        if let super::Bootstrap::Migration(requested) = bootstrap {
            for (id, name) in *requested {
                preferences
                    .importers
                    .entry(id.clone())
                    .or_default()
                    .insert(name.clone());
            }
        }
        preferences
    }

    pub(super) fn preferred_importer(&self, id: &str, name: &str, other: usize) -> Option<usize> {
        self.shared_roots
            .importer_side(id, name)
            .or_else(|| self.contains(id, name).then_some(other))
    }

    pub(super) fn contains(&self, id: &str, name: &str) -> bool {
        self.importers
            .get(id)
            .is_some_and(|deps| deps.contains(name))
    }

    pub(super) fn snapshot(&self, key: &str) -> bool {
        self.snapshots.contains(pin::package_key(key))
    }

    // Trace the failed release back to the importer edges that selected it.
    fn consumers(
        &mut self,
        key: &str,
        indices: &[ConsumerIndex<'_>; 2],
    ) -> (Vec<(String, String)>, bool) {
        let mut roots = Vec::new();
        let mut changed = false;
        for index in indices {
            let Some(&package) = index.present.get(pin::package_key(key)) else {
                continue;
            };
            let mut queue = vec![package];
            let mut seen = HashSet::new();
            while let Some(package) = queue.pop() {
                if seen.insert(package) {
                    queue.extend(index.incoming.get(package).into_iter().flatten().copied());
                    changed |= self.snapshots.insert(package.into());
                }
            }
            roots.extend(
                index
                    .roots
                    .iter()
                    .filter(|(package, _, _)| seen.contains(package.as_str()))
                    .map(|(_, id, name)| ((*id).to_owned(), (*name).to_owned())),
            );
        }
        (roots, changed)
    }

    pub(super) fn extend<'a>(
        &mut self,
        error: &LockfileError,
        docs: [&'a Value; 3],
        ctx: &MergeContext<'_>,
        retry_indices: &std::cell::OnceCell<[ConsumerIndex<'a>; 2]>,
    ) -> bool {
        let LockfileError::ResolutionRequired { path, .. } = error else {
            return false;
        };
        let target = ctx.target.index();
        let other = ctx.target.other_index();
        if docs[target] == docs[other] && ctx.configurations[target] == ctx.configurations[other] {
            return false;
        }
        let indices =
            || retry_indices.get_or_init(|| [docs[target], docs[other]].map(ConsumerIndex::new));
        let (mut pending, mut changed) = match path.as_slice() {
            [section, id, name, sub, key, ..] if section == "importers" && sub == "snapshots" => {
                let (mut roots, changed) = self.consumers(key, indices());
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
                self.consumers(key, indices())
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

#[cfg(test)]
mod consumer_index_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cached_reverse_release_index_preserves_cycles_and_root_order() {
        let left = json!({
            "snapshots":{
                "a@1.0.0":{"dependencies":{"b":"1.0.0"}},
                "b@1.0.0":{"optionalDependencies":{"c":"1.0.0"}},
                "c@1.0.0":{"dependencies":{"a":"1.0.0"}},
                "d@1.0.0":{"dependencies":{"c":"2.0.0"}},
                "other@1.0.0":{}
            },
            "importers":{
                ".":{"dependencies":{"a":{"version":"1.0.0"},"other":{"version":"1.0.0"}}},
                "app":{"devDependencies":{"alias":{"version":"b@1.0.0"},"d":{"version":"1.0.0"},"incomplete":{"specifier":"*"}}}
            }
        });
        let right = json!({
            "snapshots":{"c@1.0.0":{},"e@1.0.0":{"dependencies":{"c":"1.0.0"}}},
            "importers":{"app":{"optionalDependencies":{"e":{"version":"1.0.0"}}}}
        });
        let indices = [ConsumerIndex::new(&left), ConsumerIndex::new(&right)];
        let mut preferences = Preferences::default();
        let expected = [(".", "a"), ("app", "alias"), ("app", "e")]
            .map(|(id, name)| (id.to_owned(), name.to_owned()));
        for changed in [true, false] {
            let (roots, actual) = preferences.consumers("c@1.0.0", &indices);
            assert_eq!(roots, expected);
            assert_eq!(actual, changed);
            assert!(
                ["a@1.0.0", "b@1.0.0", "c@1.0.0", "e@1.0.0"]
                    .into_iter()
                    .all(|key| preferences.snapshot(key))
            );
            assert!(!preferences.snapshot("d@1.0.0"));
        }
        assert_eq!(
            preferences.consumers("missing@1.0.0", &indices),
            (Vec::new(), false)
        );
        assert!(ConsumerIndex::new(&Value::Null).present.is_empty());
    }
}
