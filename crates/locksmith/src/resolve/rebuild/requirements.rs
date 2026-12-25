//! Track inherited peer requirements and the evidence for their providers.
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use serde_json::Map;

use super::super::{PeerChanges, PeerRequirements};
use crate::{
    LockfileError, PeerVersionMatching, Value, model::error::missing, model::graph,
    model::patch::hash_in_key, model::pin::package_key, peer,
};

pub(super) const EDGES: [&str; 2] = ["dependencies", "optionalDependencies"];
pub(super) type Scope = BTreeMap<String, String>;
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Requirement {
    pub(super) optional: bool,
    pub(super) bindings: ProviderEvidence,
}
pub(super) type Requirements = BTreeMap<String, BTreeMap<String, Requirement>>;

#[derive(Clone, PartialEq, Eq)]
pub(super) enum ProviderEvidence {
    Unknown,
    Shared(ProviderBinding),
    Competing(Vec<ProviderBinding>),
}

impl ProviderEvidence {
    fn bindings(&self) -> &[ProviderBinding] {
        match self {
            Self::Unknown => &[],
            Self::Shared(binding) => std::slice::from_ref(binding),
            Self::Competing(bindings) => bindings,
        }
    }

    fn join(&self, other: &Self) -> Self {
        if self == other {
            return self.clone();
        }
        if matches!(self, Self::Unknown) || matches!(other, Self::Unknown) {
            return Self::Unknown;
        }
        if let (Self::Shared(a), Self::Shared(b)) = (self, other)
            && let Some(binding) = a.common(b)
        {
            return Self::Shared(binding);
        }
        let mut bindings = self.bindings().to_vec();
        for incoming in other.bindings() {
            if let Some((existing, merged)) = bindings
                .iter_mut()
                .find_map(|binding| binding.common(incoming).map(|merged| (binding, merged)))
            {
                *existing = merged;
            } else {
                bindings.push(incoming.clone());
            }
        }
        if bindings.len() == 1 {
            Self::Shared(bindings.pop().expect("one shared provider"))
        } else {
            bindings.sort_unstable_by(|a, b| a.reference().cmp(b.reference()));
            Self::Competing(bindings)
        }
    }
}

/// A flattened peer identity proves a release, not a concrete dependency
/// instance. Keep that evidence when descendants use distinct peer contexts.
#[derive(Clone, PartialEq, Eq)]
pub(super) enum ProviderBinding {
    Instance(String),
    Release(String),
}

impl ProviderBinding {
    fn new(reference: &str) -> Self {
        if reference.starts_with("link:") || reference.contains('(') {
            Self::Instance(reference.into())
        } else {
            Self::Release(reference.into())
        }
    }

    pub(super) fn reference(&self) -> &str {
        match self {
            Self::Instance(value) | Self::Release(value) => value,
        }
    }

    fn common(&self, other: &Self) -> Option<Self> {
        if self == other {
            return Some(self.clone());
        }
        let a = self.reference();
        let b = other.reference();
        (!a.starts_with("link:")
            && !b.starts_with("link:")
            && package_key(a) == package_key(b)
            && hash_in_key(a) == hash_in_key(b))
        .then(|| {
            Self::Release(hash_in_key(a).map_or_else(
                || package_key(a).into(),
                |patch| format!("{}(patch_hash={patch})", package_key(a)),
            ))
        })
    }
}

pub(super) fn references(body: &Value) -> impl Iterator<Item = (&str, &str, &str)> {
    EDGES.into_iter().flat_map(move |group| {
        graph::section(body, group)
            .into_iter()
            .flatten()
            .map(move |(name, value)| {
                (
                    group,
                    name.as_str(),
                    value.as_str().expect("selected dependency reference"),
                )
            })
    })
}

impl super::PeerRoles<'_> {
    pub(super) fn providers(&self, body: &Value) -> Scope {
        let scope = references(body)
            .filter(|(_, name, value)| self.nested_provider(name, value))
            .map(|(_, name, value)| (name.to_owned(), value.to_owned()))
            .collect();
        match peer::canonical_providers(&scope) {
            Cow::Borrowed(_) => scope,
            Cow::Owned(canonical) => canonical,
        }
    }
}

/// Only a newly introduced, competing provider needs range selection. Existing
/// bindings can reflect a permissive installation policy and remain evidence.
pub(super) fn select_provider(
    key: &str,
    name: &str,
    candidates: &[ProviderBinding],
    snapshots: &Map<String, Value>,
    roles: &super::PeerRoles<'_>,
    required: &Requirements,
    mode: PeerVersionMatching,
) -> Option<ProviderBinding> {
    let mut pending = vec![key.to_owned()];
    let mut seen = HashSet::new();
    let mut ranges = BTreeSet::new();
    while let Some(key) = pending.pop() {
        if !seen.insert(key.clone()) {
            continue;
        }
        let package = &roles.packages[package_key(&key)];
        if roles.direct(&key, name)
            && let Some(range) = package
                .get("peerDependencies")
                .and_then(|peers| peers.get(name))
                .and_then(Value::as_str)
        {
            ranges.insert(range);
        }
        let body = &snapshots[&key];
        if references(body).any(|(_, edge, value)| {
            peer::canonical_binding(edge, value).0 == name && !roles.direct(&key, edge)
        }) {
            continue;
        }
        for (_, dependency, reference) in references(body) {
            if reference.starts_with("link:") || roles.direct(&key, dependency) {
                continue;
            }
            let child = graph::snapshot_key(dependency, reference, Some(snapshots));
            if required
                .get(&child)
                .is_some_and(|needs| needs.contains_key(name))
                || roles.direct(&child, name)
                || snapshots[&child]["transitivePeerDependencies"]
                    .as_array()
                    .is_some_and(|names| names.iter().any(|n| n == name))
            {
                pending.push(child);
            }
        }
    }
    if ranges.is_empty() {
        return None;
    }
    let ranges: Vec<_> = ranges
        .into_iter()
        .map(|range| peer::range::PeerRange::new(range, mode))
        .collect();
    let mut compatible = candidates.iter().filter(|binding| {
        package_key(peer::canonical_binding(name, binding.reference()).1)
            .parse::<node_semver::Version>()
            .is_ok_and(|version| ranges.iter().all(|range| range.accepts(&version)))
    });
    let first = compatible.next()?;
    compatible.next().is_none().then(|| first.clone())
}

fn retired_requirements(
    supplied: &PeerRequirements,
    snapshots: &Map<String, Value>,
    roles: &super::PeerRoles<'_>,
    parents: &HashMap<String, Vec<(&str, &str)>>,
) -> PeerRequirements {
    let names: BTreeSet<_> = supplied.values().flatten().collect();
    let mut retired = PeerRequirements::new();
    for name in names {
        // Find consumers still requiring an enclosing provider. Reverse
        // propagation stops at an ordinary local provider or the package itself.
        let mut required: BTreeSet<&str> = snapshots
            .keys()
            .filter(|key| roles.direct(key, name))
            .map(String::as_str)
            .collect();
        let mut pending: Vec<_> = required.iter().copied().collect();
        while let Some(child) = pending.pop() {
            for (parent, dependency) in parents.get(child).into_iter().flatten() {
                if roles.direct(parent, dependency)
                    || package_key(parent)
                        .rsplit_once('@')
                        .is_some_and(|(own, _)| own == name)
                    // A declared alias can supply a peer to the children while
                    // pnpm still forwards its real name in this snapshot's identity.
                    || graph::dependency(&snapshots[*parent], name).is_some()
                {
                    continue;
                }
                if required.insert(parent) {
                    pending.push(parent);
                }
            }
        }
        let mut pending: Vec<_> = supplied
            .iter()
            .filter(|(_, names)| names.contains(name))
            .map(|(key, _)| key.as_str())
            .collect();
        let mut seen = BTreeSet::new();
        while let Some(key) = pending.pop() {
            if required.contains(key) || !seen.insert(key) {
                continue;
            }
            retired.entry(key.into()).or_default().insert(name.clone());
            for (parent, dependency) in parents.get(key).into_iter().flatten() {
                if !roles.direct(parent, dependency) {
                    pending.push(parent);
                }
            }
        }
    }
    retired
}

pub(super) struct Propagation {
    pub(super) required: Requirements,
    pub(super) affected: PeerRequirements,
    pub(super) retired: PeerRequirements,
}

fn initial_requirements(
    additions: &PeerRequirements,
    unresolved: &PeerRequirements,
    snapshots: &Map<String, Value>,
    doc: &Value,
    peers: &mut peer::Merger<'_>,
    source: &impl Fn(&str) -> Option<usize>,
    roles: &super::PeerRoles<'_>,
) -> Result<Requirements, LockfileError> {
    let mut required = Requirements::new();
    for (key, names) in additions {
        let side = peers
            .origin_side(key)
            .or_else(|| source(key))
            .ok_or_else(|| missing(&["snapshots", key], "missing deferred peer origin"))?;
        let bindings = if names.iter().all(|name| {
            roles.direct(key, name) && references(&snapshots[key]).any(|(_, edge, _)| edge == name)
        }) {
            BTreeMap::new()
        } else {
            peers
                .resolution_context(side, key, &roles.providers(&snapshots[key]))
                .ok_or_else(|| {
                    missing(
                        &["snapshots", key],
                        "deferred peer bindings cannot be reconstructed",
                    )
                })?
        };
        let entries = required.entry(key.clone()).or_default();
        for name in names {
            let Some(optional) = peer::optional_requirement(key, name, snapshots, doc) else {
                // Ordinary edge selection can remove the last consumer of an
                // unresolved transitive peer from the borrowed snapshot.
                continue;
            };
            let repaired = graph::dependency(&snapshots[key], name)
                .filter(|_| roles.direct(key, name))
                .map(|(_, reference)| reference);
            entries.insert(
                name.clone(),
                Requirement {
                    optional,
                    bindings: repaired
                        .or_else(|| bindings.get(name).map(String::as_str))
                        .filter(|_| {
                            !unresolved
                                .get(key)
                                .is_some_and(|names| names.contains(name))
                        })
                        .map_or(ProviderEvidence::Unknown, |value| {
                            ProviderEvidence::Shared(ProviderBinding::new(value))
                        }),
                },
            );
        }
    }
    Ok(required)
}

pub(super) fn propagate(
    changes: PeerChanges,
    snapshots: &Map<String, Value>,
    doc: &Value,
    peers: &mut peer::Merger<'_>,
    source: &impl Fn(&str) -> Option<usize>,
    roles: &super::PeerRoles<'_>,
) -> Result<Propagation, LockfileError> {
    let PeerChanges {
        required: additions,
        mut affected,
        mut previous,
        unresolved,
        supplied,
    } = changes;
    let mut required = initial_requirements(
        &additions,
        &unresolved,
        snapshots,
        doc,
        peers,
        source,
        roles,
    )?;
    let mut parents: HashMap<String, Vec<(&str, &str)>> = HashMap::new();
    for (key, body) in snapshots {
        for (_, name, value) in references(body).filter(|(_, _, value)| !value.starts_with("link:"))
        {
            parents
                .entry(graph::snapshot_key(name, value, Some(snapshots)))
                .or_default()
                .push((key, name));
        }
    }
    for (key, names) in additions {
        affected.entry(key).or_default().extend(names);
    }
    let retired = retired_requirements(&supplied, snapshots, roles, &parents);
    for (key, names) in &retired {
        affected
            .entry(key.clone())
            .or_default()
            .extend(names.iter().cloned());
        if let Some(requirements) = required.get_mut(key) {
            requirements.retain(|name, _| !names.contains(name));
        }
    }
    // New requirements also change existing descendants that consume those
    // providers. Keep their identities and edges in the same propagation pass.
    // A changed provider reaches a descendant through any edge unless a nearer
    // ordinary provider shadows it there. Consumers of a name are found
    // structurally rather than from pnpm's optional transitive declaration.
    let interest: Vec<String> = affected
        .values()
        .flatten()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut shadows: HashMap<&str, BTreeSet<usize>> = HashMap::new();
    let mut masks: HashMap<&str, BTreeSet<usize>> = HashMap::new();
    let index: HashMap<&str, usize> = interest
        .iter()
        .enumerate()
        .map(|(i, name)| (name.as_str(), i))
        .collect();
    if !interest.is_empty() {
        let keys: Vec<&str> = snapshots.keys().map(String::as_str).collect();
        shadows.reserve(keys.len());
        masks.reserve(keys.len());
        for &key in &keys {
            let body = &snapshots[key];
            let package = &roles.packages[package_key(key)];
            let shadow: BTreeSet<usize> = roles
                .local_provider_names(key, body)
                .iter()
                .filter_map(|name| index.get(name.as_str()).copied())
                .collect();
            shadows.insert(key, shadow);
            let mut mask = BTreeSet::new();
            let mut expose = |name: &str| {
                if let Some(&i) = index.get(name) {
                    mask.insert(i);
                }
            };
            for name in graph::direct_peer_names(doc, package, body) {
                expose(name);
            }
            for name in graph::transitive(body) {
                expose(name);
            }
            for name in roles.exposed.get(key).into_iter().flatten() {
                expose(name);
            }
            for name in required.get(key).into_iter().flat_map(|needs| needs.keys()) {
                expose(name);
            }
            if key.contains('(')
                && let Some(tokens) = peer::explicit_bindings(key)
            {
                for name in tokens.keys() {
                    expose(name);
                }
            }
            masks.insert(key, mask);
        }
        // Expose a descendant's peer names to every ancestor that can observe
        // them, stopping where that ancestor supplies its own ordinary provider.
        let mut queue: VecDeque<&str> = keys.iter().copied().collect();
        let mut queued: HashSet<&str> = keys.iter().copied().collect();
        while let Some(child) = queue.pop_front() {
            queued.remove(child);
            let mask = masks[child].clone();
            if mask.is_empty() {
                continue;
            }
            for (parent, _) in parents.get(child).into_iter().flatten() {
                let parent = *parent;
                let shadow = &shadows[parent];
                let entry = masks.get_mut(parent).expect("snapshot parent");
                let before = entry.len();
                entry.extend(mask.iter().copied().filter(|i| !shadow.contains(i)));
                if entry.len() != before && queued.insert(parent) {
                    queue.push_back(parent);
                }
            }
        }
        // Drop seed names that no snapshot below the root can observe. An
        // unrelated root provider must not mark its consumers through an
        // upward parent edge.
        for (key, names) in affected.iter_mut() {
            if let Some(old) = previous.get(key) {
                names.retain(|name| {
                    old.get(name).is_none()
                        || index.get(name.as_str()).is_some_and(|i| {
                            masks.get(key.as_str()).is_some_and(|mask| mask.contains(i))
                        })
                });
            }
        }
        affected.retain(|_, names| !names.is_empty());
    }
    let mut queue: VecDeque<_> = affected.keys().cloned().collect();
    let mut queued: HashSet<_> = queue.iter().cloned().collect();
    while let Some(child) = queue.pop_front() {
        queued.remove(&child);
        let needs = required.get(&child).cloned().unwrap_or_default();
        let child_context = affected[&child].clone();
        for (parent, dependency) in parents.get(&child).into_iter().flatten() {
            let body = &snapshots[*parent];
            let local = (!needs.is_empty()).then(|| roles.providers(body));
            let shadows = roles.local_provider_names(parent, body);
            let context: BTreeSet<String> = child_context
                .iter()
                .filter(|name| {
                    previous
                        .get(&child)
                        .and_then(|values| values.get(*name))
                        .is_none()
                        || !shadows.contains(*name)
                })
                .cloned()
                .collect();
            let inherited = !roles.direct(parent, dependency);
            let node = required.entry((*parent).into()).or_default();
            let mut changed = false;
            for (name, evidence) in needs.iter().filter(|(name, _)| {
                inherited
                    && local
                        .as_ref()
                        .is_none_or(|local| !local.contains_key(*name))
            }) {
                if let Some(existing) = node.get_mut(name) {
                    let merged = Requirement {
                        optional: existing.optional && evidence.optional,
                        bindings: existing.bindings.join(&evidence.bindings),
                    };
                    changed |= *existing != merged;
                    *existing = merged;
                } else {
                    node.insert(name.clone(), evidence.clone());
                    changed = true;
                }
            }
            if !context.is_empty() || changed {
                let node = affected.entry((*parent).into()).or_default();
                let before = node.len();
                node.extend(context.iter().cloned());
                changed |= node.len() != before;
                if let Some(values) = previous.get(&child).cloned() {
                    let parent_values = previous.entry((*parent).to_owned()).or_default();
                    for (name, old) in values {
                        if context.contains(&name) {
                            let retained = parent_values.entry(name).or_default();
                            let before = retained.len();
                            retained.extend(old);
                            changed |= retained.len() != before;
                        }
                    }
                }
            }
            if changed && queued.insert((*parent).to_owned()) {
                queue.push_back((*parent).into());
            }
        }
    }
    if !interest.is_empty() {
        let mut queue: VecDeque<(String, usize)> = VecDeque::new();
        for (key, names) in &affected {
            for name in names {
                let i = index[name.as_str()];
                if masks
                    .get(key.as_str())
                    .is_some_and(|mask| mask.contains(&i))
                {
                    queue.push_back((key.clone(), i));
                }
            }
        }
        while let Some((parent, i)) = queue.pop_front() {
            if shadows.get(parent.as_str()).is_some_and(|s| s.contains(&i)) {
                continue;
            }
            let body = &snapshots[&parent];
            let name = &interest[i];
            let old = previous
                .get(&parent)
                .and_then(|values| values.get(name))
                .cloned();
            for (_, dependency, value) in references(body) {
                if !value.starts_with("link:") {
                    let child = graph::snapshot_key(dependency, value, Some(snapshots));
                    if let Some(child_body) = snapshots.get(&child) {
                        let mut child_old = old.clone();
                        if let Some(old) = &old {
                            if !masks
                                .get(child.as_str())
                                .is_some_and(|mask| mask.contains(&i))
                            {
                                continue;
                            }
                            if roles.direct(&child, name)
                                && let Some((_, binding)) = graph::dependency(child_body, name)
                            {
                                let matched =
                                    matched_previous(name, old, binding, roles.dedupe_peers);
                                if matched.is_empty() {
                                    continue;
                                }
                                child_old = Some(matched);
                            }
                        } else {
                            let transitive = child_body["transitivePeerDependencies"]
                                .as_array()
                                .is_some_and(|names| {
                                    names.iter().any(|n| n.as_str() == Some(name))
                                });
                            if !roles.direct(&child, name) && !transitive {
                                continue;
                            }
                        }
                        let inserted = affected
                            .entry(child.clone())
                            .or_default()
                            .insert(name.clone());
                        let mut previous_changed = false;
                        if let Some(old) = &child_old {
                            let retained = previous
                                .entry(child.clone())
                                .or_default()
                                .entry(name.clone())
                                .or_default();
                            let before = retained.len();
                            retained.extend(old.iter().cloned());
                            previous_changed = retained.len() != before;
                        }
                        if inserted || previous_changed {
                            queue.push_back((child, i));
                        }
                    }
                }
            }
        }
    }
    Ok(Propagation {
        required,
        affected,
        retired,
    })
}

// A descendant binding follows a changed provider only when it used one of
// the previous provider values. Concrete instances require an exact match; a
// deduplicated identity may compare the flattened release instead.
fn matched_previous(
    name: &str,
    old: &BTreeSet<String>,
    binding: &str,
    dedupe_peers: bool,
) -> BTreeSet<String> {
    let original = binding.to_owned();
    let (binding_name, binding) = peer::canonical_binding(name, binding);
    let mut matched: BTreeSet<String> = old
        .iter()
        .filter(|old| {
            if old.as_str() == super::super::ABSENT_PROVIDER {
                return false;
            }
            let (old_name, old) = peer::canonical_binding(name, old);
            old_name == binding_name
                && (old == binding
                    || (dedupe_peers
                        && has_peer_context(old) != has_peer_context(binding)
                        && hash_in_key(old) == hash_in_key(binding)
                        && package_key(old) == package_key(binding)))
        })
        .cloned()
        .collect();
    if old.contains(super::super::ABSENT_PROVIDER) {
        matched.insert(original);
    }
    matched
}

fn has_peer_context(reference: &str) -> bool {
    let suffix = &reference[package_key(reference).len()..];
    crate::model::patch::split_suffix(suffix)
        .map(|suffix| !suffix.peers.is_empty())
        .unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn follows_previous(
        name: &str,
        old: &BTreeSet<String>,
        binding: &str,
        dedupe_peers: bool,
    ) -> bool {
        !matched_previous(name, old, binding, dedupe_peers).is_empty()
    }

    fn make_roles<'a>(
        packages: &'a Map<String, Value>,
        exposed: &'a PeerRequirements,
    ) -> super::super::PeerRoles<'a> {
        super::super::PeerRoles {
            packages,
            selected: HashMap::new(),
            exposed,
            nested_alias_peers: None,
            dedupe_peers: true,
        }
    }

    #[test]
    fn propagation_tracks_previous_providers_and_skips_empty_changes() {
        let doc = json!({
            "packages": {
                "parent@1.0.0": {"resolution": {}},
                "shadow@1.0.0": {"resolution": {}},
                "child@1.0.0": {"resolution": {}, "peerDependencies": {"leaf": "*"}},
                "leaf@1.0.0": {"resolution": {}}
            },
            "snapshots": {
                "parent@1.0.0": {"dependencies": {"child": "1.0.0(leaf@1.0.0)", "missing": "9.0.0"}},
                "shadow@1.0.0": {"dependencies": {"child": "1.0.0(leaf@1.0.0)", "leaf": "1.0.0"}},
                "child@1.0.0(leaf@1.0.0)": {"dependencies": {"leaf": "1.0.0"}},
                "leaf@1.0.0": {}
            }
        });
        let snapshots = graph::section(&doc, "snapshots").unwrap();
        let packages = graph::section(&doc, "packages").unwrap();
        let exposed = PeerRequirements::new();
        let roles = make_roles(packages, &exposed);
        let source = |_: &str| Some(0);
        let mut peers = peer::Merger::new([Some(&doc), None, None]);
        let child = "child@1.0.0(leaf@1.0.0)";
        let mut changes = PeerChanges::default();
        changes
            .affected
            .insert(child.into(), BTreeSet::from(["leaf".into()]));
        changes.previous.insert(
            child.into(),
            BTreeMap::from([
                ("leaf".into(), BTreeSet::from(["1.0.0".into()])),
                ("unused".into(), BTreeSet::from(["2.0.0".into()])),
            ]),
        );
        let result = propagate(changes, snapshots, &doc, &mut peers, &source, &roles).unwrap();
        assert_eq!(
            result.affected.get("parent@1.0.0"),
            Some(&BTreeSet::from(["leaf".into()]))
        );
        assert!(!result.affected.contains_key("shadow@1.0.0"));
        assert!(!result.affected.get(child).unwrap().is_empty());

        let empty = propagate(
            PeerChanges::default(),
            snapshots,
            &doc,
            &mut peers,
            &source,
            &roles,
        )
        .unwrap();
        assert!(empty.affected.is_empty());

        let mut addition = PeerChanges::default();
        addition
            .required
            .insert(child.into(), BTreeSet::from(["leaf".into()]));
        let result = propagate(addition, snapshots, &doc, &mut peers, &source, &roles).unwrap();
        assert!(result.required.contains_key("parent@1.0.0"));
        let one = |value: &str| BTreeSet::from([value.to_owned()]);
        assert!(follows_previous("engine", &one("1.0.0"), "1.0.0", false));
        assert!(!follows_previous(
            "engine",
            &one("1.0.0(host@1.0.0)"),
            "1.0.0(host@2.0.0)",
            false
        ));
        assert!(follows_previous(
            "engine",
            &one("1.0.0"),
            "1.0.0(host@1.0.0)",
            true
        ));
        assert!(!follows_previous(
            "engine",
            &one("1.0.0"),
            "1.0.0(host@1.0.0)",
            false
        ));
        assert!(!follows_previous(
            "compat",
            &one("real@1.0.0"),
            "1.0.0",
            false
        ));
        assert!(!follows_previous(
            "compat",
            &one("real@1.0.0"),
            "other@1.0.0",
            false
        ));
        assert!(follows_previous(
            "compat",
            &one("real@1.0.0"),
            "real@1.0.0",
            false
        ));
        let two = BTreeSet::from(["1.0.0".into(), "2.0.0".into()]);
        assert!(follows_previous("engine", &two, "2.0.0", false));
        assert_eq!(
            matched_previous("engine", &two, "2.0.0", false),
            BTreeSet::from(["2.0.0".into()])
        );
        let absent = BTreeSet::from([crate::resolve::ABSENT_PROVIDER.to_owned()]);
        assert_eq!(
            matched_previous("engine", &absent, "1.0.0", false),
            BTreeSet::from(["1.0.0".into()])
        );
        assert_eq!(
            matched_previous("compat", &absent, "engine@1.0.0", false),
            BTreeSet::from(["engine@1.0.0".into()])
        );
        assert!(follows_previous(
            "engine",
            &one("1.0.0(patch_hash=abc)"),
            "1.0.0(patch_hash=abc)(host@1.0.0)",
            true
        ));
        assert!(!follows_previous(
            "engine",
            &one("1.0.0"),
            "1.0.0(patch_hash=abc)(host@1.0.0)",
            true
        ));
        assert!(!follows_previous(
            "engine",
            &one("1.0.0(patch_hash=abc)"),
            "1.0.0(patch_hash=def)(host@1.0.0)",
            true
        ));
        let alias_body = json!({"dependencies": {"archive-view": "leaf@1.0.0"}});
        let alias_package = json!({"peerDependencies": {"leaf": "*"}});
        let packages = Map::from_iter([("alias@1.0.0".to_owned(), alias_package)]);
        let empty = PeerRequirements::new();
        let mut modern = make_roles(&packages, &empty);
        modern.selected.insert(
            "alias@1.0.0",
            graph::SelectedPeers {
                snapshot: &alias_body,
                bindings: None,
            },
        );
        assert!(
            modern
                .local_provider_names("alias@1.0.0", &alias_body)
                .contains("leaf")
        );
        let mut legacy = make_roles(&packages, &empty);
        legacy.selected.insert(
            "alias@1.0.0",
            graph::SelectedPeers {
                snapshot: &alias_body,
                bindings: None,
            },
        );
        legacy.nested_alias_peers = Some(std::cell::OnceCell::new());
        assert!(
            legacy
                .local_provider_names("alias@1.0.0", &alias_body)
                .is_empty()
        );
        let mut named = make_roles(&packages, &empty);
        named.selected.insert(
            "alias@1.0.0",
            graph::SelectedPeers {
                snapshot: &alias_body,
                bindings: None,
            },
        );
        named.nested_alias_peers = Some(std::cell::OnceCell::from(
            std::collections::HashSet::from(["archive-view"]),
        ));
        assert!(
            named
                .local_provider_names("alias@1.0.0", &alias_body)
                .contains("leaf")
        );
    }
}
