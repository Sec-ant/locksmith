//! Preserve distinct target instances when a flattened parent only names the
//! release of its direct peer. The same source can occur on several paths.
use super::*;

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
struct Demand<'a> {
    source_parent: &'a str,
    target_parent: &'a str,
    source_peer: &'a str,
    target_peer: &'a str,
}

pub(super) struct Choice {
    pub parent: String,
    pub group: &'static str,
    pub alias: String,
    pub old: String,
    pub target: String,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn choices<'a>(
    lock: &'a Lockfile,
    target: &Lockfile,
    projected: &Value,
    index: &Index<'a>,
    peers: &mut peer::Merger<'_>,
    roots: &[projection::Root<'a>],
    affected: &BTreeSet<&str>,
    keys: &BTreeMap<&str, String>,
    collisions: &HashSet<&str>,
    config: &WorkspaceConfig,
) -> Vec<Choice> {
    if collisions.is_empty() {
        return Vec::new();
    }
    let mut pending = Vec::new();
    let mut parents = ParentUses::new();
    let mut scratch = String::new();
    let base = index.base;
    for &(id, group, alias, old) in roots {
        let raw = projected["importers"][id][group][alias]["version"]
            .as_str()
            .expect("projected importer pin");
        let current =
            resolved(projected, alias, raw, &mut scratch).expect("projected importer snapshot");
        let prior = base["importers"][id][group][alias]["version"]
            .as_str()
            .and_then(|r| witness::aligned(base, alias, r, projected, current, true));
        parents
            .entry(current)
            .or_default()
            .push(Use::Root(id, group, alias));
        pending.push((old, current, prior));
    }
    let mut seen = HashSet::new();
    let mut demands = BTreeMap::new();
    let retained = std::cell::OnceCell::new();
    let mut verified = HashSet::new();
    while let Some((old, current, prior)) = pending.pop() {
        if !seen.insert((old, current, prior)) {
            continue;
        }
        // All references to a freshly generated parent participate in this
        // projection. Existing identities may serve other importers unchanged.
        let fresh = index.doc["snapshots"].get(current).is_none()
            && base["snapshots"].get(current).is_none();
        for (group, dep, raw) in graph::dep_edges(&index.doc["snapshots"][old]) {
            let Some(child) = raw
                .as_str()
                .and_then(|r| resolved(index.doc, dep, r, &mut scratch))
                .filter(|k| affected.contains(k))
            else {
                continue;
            };
            let Some(chosen) = projected["snapshots"][current][group][dep]
                .as_str()
                .and_then(|r| resolved(projected, dep, r, &mut scratch))
            else {
                continue;
            };
            if keys.get(child).map_or(child, String::as_str) != chosen {
                continue;
            }
            parents
                .entry(chosen)
                .or_default()
                .push(Use::Edge(current, group, dep));
            let target_child = prior
                .and_then(|p| base["snapshots"][p][group][dep].as_str())
                .and_then(|r| witness::aligned(base, dep, r, projected, chosen, true));
            if fresh
                && collisions.contains(child)
                && graph::declares_peer(
                    index.doc,
                    &index.doc["packages"][pin::package_key(old)],
                    dep,
                )
            {
                let choice = prior.zip(target_child).and_then(|(p, t)| {
                    if t == chosen
                        || pin::package_key(t) != pin::package_key(chosen)
                        || pin::package_key(p) != pin::package_key(current)
                        || !peer::same_releases(
                            &projected["snapshots"][current],
                            &base["snapshots"][p],
                        )
                    {
                        return None;
                    }
                    Some(Demand {
                        source_parent: old,
                        target_parent: p,
                        source_peer: child,
                        target_peer: t,
                    })
                });
                demands
                    .entry((current, group, dep.as_str()))
                    .or_insert_with(BTreeSet::new)
                    .insert(choice);
            }
            pending.push((child, chosen, target_child));
        }
    }
    let scopes = Index {
        doc: projected,
        base,
        parents,
        providers: BTreeMap::new(),
    };
    let mut checked = HashMap::new();
    let mut choices = Vec::new();
    for ((parent, group, alias), paths) in demands {
        let Some(Some(demand)) = paths.first() else {
            continue;
        };
        if paths.iter().flatten().any(|d| {
            d.source_parent != demand.source_parent
                || d.source_peer != demand.source_peer
                || d.target_peer != demand.target_peer
        }) {
            continue;
        }
        let old = demand.source_peer;
        let next = demand.target_peer;
        if !witness::scope_admits(
            &scopes,
            parent,
            alias,
            Some(&pin::reference(alias, next)),
            config,
            witness::Scope::SuppliedPeer,
        ) {
            continue;
        }
        // Prove the live supplier before recovering opaque historical identities.
        let retained = retained.get_or_init(|| retained_instances(index.doc, base));
        // Every historical parent must retain this exact peer edge. Proving its
        // complete subtree also proves the selected peer and its descendants.
        if paths.iter().flatten().all(|d| {
            retained.get(d.target_parent).is_some_and(|&p| {
                verified_subtree(lock, target, p, &mut verified)
                    && bound(index.doc, peers, p, alias) == Some(true)
            })
        }) && bound(index.doc, peers, demand.source_parent, alias) == Some(true)
            && *checked.entry((old, next)).or_insert_with(|| {
                crate::resolve::platform::accepts((index.doc, old), (index.doc, next))
                    && same_ordinary_pins(index.doc, peers, old, next)
            })
        {
            choices.push(Choice {
                parent: parent.into(),
                group,
                alias: alias.into(),
                old: old.into(),
                target: next.into(),
            });
        }
    }
    choices
}

// A different concrete peer may change another peer below it. Ordinary
// dependencies of the same release must keep their release and patch.
fn same_ordinary_pins(doc: &Value, peers: &mut peer::Merger<'_>, old: &str, new: &str) -> bool {
    let mut seen = HashSet::new();
    let mut pending = vec![(old, new)];
    let mut scratch = String::new();
    while let Some((a, b)) = pending.pop() {
        if a == b || !seen.insert((a, b)) {
            continue;
        }
        let (left, right) = (&doc["snapshots"][a], &doc["snapshots"][b]);
        if ![(left, right), (right, left)].into_iter().all(|(l, r)| {
            l.as_object().is_some_and(|m| {
                m.iter().all(|(f, v)| {
                    matches!(
                        f.as_str(),
                        "dependencies"
                            | "optionalDependencies"
                            | "transitivePeerDependencies"
                            | "optional"
                    ) || r.get(f) == Some(v)
                })
            })
        }) {
            return false;
        }
        for (group, name, raw) in graph::dep_edges(left) {
            let Some(other) = right[group].get(name) else {
                if !only_bound_on(doc, peers, a, b, name) {
                    return false;
                }
                continue;
            };
            if raw == other {
                continue;
            }
            let (Some(x), Some(y)) = (
                raw.as_str()
                    .and_then(|r| resolved(doc, name, r, &mut scratch)),
                other
                    .as_str()
                    .and_then(|r| resolved(doc, name, r, &mut scratch)),
            ) else {
                return false;
            };
            if patch::hash_in_key(x) != patch::hash_in_key(y) {
                return false;
            }
            if pin::package_key(x) == pin::package_key(y) {
                pending.push((x, y));
            } else if pin::package_parts(pin::package_key(x))
                .zip(pin::package_parts(pin::package_key(y)))
                .is_none_or(|(l, r)| l.0 != r.0)
                || [a, b]
                    .into_iter()
                    .any(|k| bound(doc, peers, k, name) != Some(true))
            {
                return false;
            }
        }
        if graph::dep_edges(right).any(|(group, name, _)| {
            left[group].get(name).is_none() && !only_bound_on(doc, peers, b, a, name)
        }) {
            return false;
        }
    }
    true
}

fn only_bound_on(
    doc: &Value,
    peers: &mut peer::Merger<'_>,
    present: &str,
    absent: &str,
    name: &str,
) -> bool {
    graph::dependency(&doc["snapshots"][absent], name).is_none()
        && bound(doc, peers, present, name) == Some(true)
        && bound(doc, peers, absent, name) == Some(false)
}

fn bound(doc: &Value, peers: &mut peer::Merger<'_>, key: &str, name: &str) -> Option<bool> {
    let package = &doc["packages"][pin::package_key(key)];
    if !graph::declares_peer(doc, package, name) {
        return Some(false);
    }
    let pins = peers.recorded_bindings(0, key)?;
    if !pins.contains_key(name) {
        return Some(false);
    }
    // Recorded v9 bindings take a present direct peer's reference from this
    // snapshot's own dependency edge. An inherited observation has no such edge.
    graph::dependency(&doc["snapshots"][key], name).map(|_| true)
}
