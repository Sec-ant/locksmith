//! A flattened v9 key can witness a complete parent record with different
//! concrete children. Check the affected children's external provider scopes.
use super::*;
use crate::peer::BindingName;

mod inherited;
pub(super) use inherited::aligned;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Scope {
    Consumer,
    WitnessedChild,
    WitnessedPeer,
    SuppliedPeer,
}

enum Caller<'a> {
    Importer(&'a str),
    Snapshot(&'a str),
}

impl<'a> Index<'a> {
    // A v13 below selection points into a package's subtree. Provider scope
    // follows importer and dependency edges toward this package's callers.
    fn callers(
        &self,
        key: &str,
    ) -> Option<impl Iterator<Item = (Caller<'a>, &'static str, &'a str)>> {
        let uses = self.parents.get(key)?;
        Some(uses.iter().filter_map(|usage| match *usage {
            Use::Root(id, group, alias) => Some((Caller::Importer(id), group, alias)),
            Use::Edge(parent, group, alias) => Some((Caller::Snapshot(parent), group, alias)),
            Use::Below(..) => None,
        }))
    }
}

pub(super) fn admits_children(
    index: &Index<'_>,
    projected: &Index<'_>,
    peers: &mut peer::Merger<'_>,
    (parent, projected_parent): (&str, &str),
    chosen: &Value,
    expected: &Value,
    config: &WorkspaceConfig,
) -> bool {
    let doc = index.doc;
    let mut scratch = String::new();
    let source = &doc["snapshots"][parent];
    let original_scope = peers.binding_context(0, parent, &BTreeMap::new());
    let exposed = graph::peer_names(
        doc,
        &doc["packages"][pin::package_key(projected_parent)],
        chosen,
    );
    let parent_scope = peers
        .recorded_bindings(1, projected_parent)
        .map(|p| (*p).clone())
        .or_else(|| peers.binding_context(1, projected_parent, &BTreeMap::new()));
    for (group, dep, raw) in graph::dep_edges(chosen) {
        if expected[group][dep] == *raw {
            continue;
        }
        let [Some(old), Some(new)] =
            [&source[group][dep], raw].map(|edge| resolved(doc, dep, edge.as_str()?, &mut scratch))
        else {
            return false;
        };
        let pkg = pin::package_key(new);
        if pin::package_key(old) != pkg
            || patch::hash_in_key(old) != patch::hash_in_key(new)
            || !doc["packages"][pkg]["resolution"]["integrity"].is_string()
            || !graph::same_package(&doc["packages"][pkg], &index.base["packages"][pkg])
            || !graph::same_snapshot(&doc["snapshots"][new], &index.base["snapshots"][new])
            || !crate::resolve::platform::accepts((doc, old), (projected.doc, new))
        {
            return false;
        }
        // A direct peer edge records what the parent received. Its own edge
        // cannot witness that the enclosing importer supplied this instance.
        if graph::declares_peer(doc, &doc["packages"][pin::package_key(parent)], dep)
            && !admits_direct(
                index,
                projected,
                peers,
                projected_parent,
                dep,
                [old, new],
                config,
            )
        {
            return false;
        }
        let empty = BTreeMap::new();
        let before = peers.binding_context(0, old, &empty);
        let after = peers.binding_context(0, new, &empty);
        let package = &doc["packages"][pkg];
        let names = graph::peer_names(doc, package, &doc["snapshots"][old])
            .into_iter()
            .chain(graph::peer_names(doc, package, &doc["snapshots"][new]))
            .collect::<BTreeSet<_>>();
        for name in names {
            // Re-encoding the original scope produced this exact target key,
            // even for a hash. A name omitted from both the normalized peer
            // declarations and that scope was resolved inside the subtree.
            if !exposed.contains(name)
                && original_scope
                    .as_ref()
                    .is_some_and(|scope| !scope.contains_key(name))
                && local_provider(doc, projected_parent, name).is_none()
            {
                continue;
            }
            // A deduplicated child can carry an independent binding of its
            // own. The target parent records which concrete provider its
            // callers supplied when pnpm selected this exact child.
            let wanted = parent_scope
                .as_ref()
                .and_then(|p| p.get(name))
                .or_else(|| after.as_ref().and_then(|p| p.get(name)))
                .map(String::as_str);
            if before
                .as_ref()
                .zip(after.as_ref())
                .is_some_and(|(a, b)| a.get(name) == b.get(name))
            {
                continue;
            }
            let concrete = wanted.and_then(|raw| {
                if resolved(index.base, name, raw, &mut scratch).is_some()
                    || raw.contains('(')
                    || raw.starts_with("link:")
                {
                    return None;
                }
                let release =
                    graph::snapshot_key(name, raw, graph::section(index.base, "snapshots"));
                let mut instances = peers.locked_instances(1, &release);
                let only = instances.next()?;
                instances
                    .next()
                    .is_none()
                    .then(|| pin::reference(name, only))
            });
            if !scope_admits(
                projected,
                projected_parent,
                name,
                concrete.as_deref().or(wanted),
                config,
                Scope::WitnessedChild,
            ) {
                return false;
            }
        }
    }
    true
}

/// All paths using this parent must admit the witnessed binding. A nearer
/// ordinary dependency shadows a workspace/root provider of the same name.
pub(super) fn admits_direct(
    index: &Index<'_>,
    projected: &Index<'_>,
    peers: &mut peer::Merger<'_>,
    parent: &str,
    dep: &str,
    [old, new]: [&str; 2],
    config: &WorkspaceConfig,
) -> bool {
    let raw = pin::reference(dep, new);
    scope_admits(
        projected,
        parent,
        dep,
        Some(&raw),
        config,
        Scope::WitnessedPeer,
    ) || inherited::recorded_split(index, projected, peers, parent, dep, [old, new], config)
}

pub(super) fn scope_admits(
    index: &Index<'_>,
    parent: &str,
    name: &str,
    wanted: Option<&str>,
    config: &WorkspaceConfig,
    scope: Scope,
) -> bool {
    let doc = index.doc;
    let base = index.base;
    if scope == Scope::SuppliedPeer {
        return wanted
            .and_then(|raw| {
                conflicting_suppliers(index, parent, name, raw, config, Scope::SuppliedPeer)
            })
            .is_some_and(|roots| roots.is_empty());
    }
    let mut seen = HashSet::new();
    let target_witness = scope != Scope::Consumer;
    let mut pending = vec![(parent, target_witness, scope != Scope::WitnessedPeer, None)];
    let mut scratch = String::new();
    let same = |left: &Value, a: &str, right: &Value, b: &str| {
        let mut scratch = String::new();
        match (
            resolved(left, name, a, &mut scratch),
            resolved(right, name, b, &mut scratch),
        ) {
            (Some(a), Some(b)) => a == b,
            (None, None) => a == b,
            _ => false,
        }
    };
    let accepts = |scope: &str, prior: Option<String>| {
        wanted.is_some_and(|w| same(doc, scope, doc, w))
            || prior.is_some_and(|old| same(doc, scope, base, &old))
    };
    while let Some((key, witnessed, check_local, mut alias)) = pending.pop() {
        if !seen.insert((key, witnessed, check_local, alias)) {
            continue;
        }
        if check_local && let Some((local, kind)) = local_binding(doc, key, name) {
            let allowed = accepts(
                &local,
                witnessed.then(|| local_provider(base, key, name)).flatten(),
            );
            match kind {
                BindingName::Exact if allowed => continue,
                BindingName::Exact => return false,
                BindingName::Alias => alias = Some(allowed),
            }
        }
        // pnpm lists externally inherited peers in transitivePeerDependencies
        // and records bound ones in the identity. A complete target instance
        // with neither declaration nor binding resolves this child peer below
        // its own boundary; a grandparent's unrelated dependency cannot supply it.
        if target_witness
            && alias.is_none()
            && graph::same_snapshot(&doc["snapshots"][key], &base["snapshots"][key])
            && graph::same_package(
                &doc["packages"][pin::package_key(key)],
                &base["packages"][pin::package_key(key)],
            )
            && !graph::peer_names(
                doc,
                &doc["packages"][pin::package_key(key)],
                &doc["snapshots"][key],
            )
            .contains(name)
            && peer::explicit_bindings(key).is_some_and(|pins| !pins.contains_key(name))
        {
            continue;
        }
        let witnessed = witnessed
            && (!check_local
                || !matches!(
                    local_binding(base, key, name),
                    Some((_, BindingName::Exact))
                ));
        let Some(callers) = index.callers(key) else {
            if alias == Some(false) {
                return false;
            }
            continue;
        };
        for (owner, group, dep) in callers {
            match owner {
                Caller::Importer(id) => {
                    let providers = |d: &Value| {
                        peer::importer_scope(
                            &d["importers"],
                            id,
                            config.resolution.workspace_root_peers,
                        )
                    };
                    if let Some(raw) = providers(doc).get(name) {
                        let prior = witnessed
                            && base["importers"][id][group][dep]["version"]
                                .as_str()
                                .and_then(|r| resolved(base, dep, r, &mut scratch))
                                == Some(key);
                        if !accepts(raw, prior.then(|| providers(base).remove(name)).flatten()) {
                            return false;
                        }
                    } else if alias == Some(false) {
                        return false;
                    }
                }
                Caller::Snapshot(parent) => {
                    let pkg = pin::package_key(parent);
                    // A complete target path witnesses pnpm's already-selected
                    // flattened child even when that install had two providers.
                    let prior = witnessed
                        && graph::same_package(&doc["packages"][pkg], &base["packages"][pkg])
                        && base["snapshots"][parent][group][dep]
                            .as_str()
                            .and_then(|r| resolved(base, dep, r, &mut scratch))
                            == Some(key);
                    pending.push((parent, prior, true, alias));
                }
            }
        }
    }
    true
}

#[derive(Clone, Copy, Eq, PartialEq, Hash)]
enum Supply {
    Missing,
    Supplied,
    Conflict,
}

pub(super) type RootEdge<'a> = (&'a str, &'static str, &'a str);

/// Check the visible supplier on each path to a newly selected direct peer.
/// A nearer ordinary dependency supersedes a different release; pnpm can keep
/// the outer concrete node when the package name and release are identical.
pub(super) fn conflicting_suppliers<'a>(
    index: &Index<'a>,
    receiver: &str,
    name: &str,
    wanted: &str,
    config: &WorkspaceConfig,
    scope: Scope,
) -> Option<BTreeSet<RootEdge<'a>>> {
    let doc = index.doc;
    let mut scratch = String::new();
    let wanted = resolved(doc, name, wanted, &mut scratch)?;
    let mut seen = HashSet::new();
    let required = scope == Scope::SuppliedPeer;
    let mut pending = vec![(receiver, !required, Supply::Missing, Supply::Missing)];
    let unique_alias = std::cell::OnceCell::new();
    let mut rejected = BTreeSet::new();
    let mut reached = false;
    while let Some((key, visit_local, mut named, mut alias)) = pending.pop() {
        if !seen.insert((key, visit_local, named, alias)) {
            continue;
        }
        if visit_local
            && named != Supply::Conflict
            && let Some((raw, kind)) = local_binding(doc, key, name)
        {
            let actual = resolved(doc, name, &raw, &mut scratch);
            let matches = actual == Some(wanted);
            let package = &doc["packages"][pin::package_key(key)];
            let record = &doc["snapshots"][key];
            if kind == BindingName::Alias {
                // A pnpm alias can supply its underlying package when no
                // dependency is installed under the requested name. The
                // outer alias remains visible to a deeper ordinary child.
                let owned = graph::dep_edges(record).any(|(_, dep, value)| {
                    let raw = value.as_str().expect("dependency reference");
                    peer::canonical_binding(dep, raw).0 == name
                        && !graph::declares_peer(doc, package, dep)
                        && resolved(doc, dep, raw, &mut scratch) == actual
                });
                alias = if !matches {
                    Supply::Conflict
                } else if owned {
                    Supply::Supplied
                } else {
                    Supply::Missing
                };
            } else if graph::dependency(record, name).is_some()
                && !graph::declares_peer(doc, package, name)
            {
                if matches {
                    named = Supply::Supplied;
                } else if !required
                    || named != Supply::Supplied
                    || actual.is_none_or(|k| pin::package_key(k) == pin::package_key(wanted))
                {
                    named = Supply::Conflict;
                }
            } else if named == Supply::Missing && key != receiver && !matches {
                named = Supply::Conflict;
            }
        }
        for (owner, group, dep) in index.callers(key).into_iter().flatten() {
            match owner {
                Caller::Importer(id) => {
                    let declared = peer::importer_providers(
                        &doc["importers"],
                        id,
                        config.resolution.workspace_root_peers,
                    );
                    let compatible = if let Some(raw) = declared.get(name) {
                        named != Supply::Conflict
                            && resolved(doc, name, raw, &mut scratch).is_some_and(|actual| {
                                actual == wanted
                                    || (required
                                        && named == Supply::Supplied
                                        && pin::package_key(actual) != pin::package_key(wanted))
                            })
                    } else if named != Supply::Missing {
                        // A peer of an auto-installed provider may resolve at
                        // the importer, independently of the consumer's local
                        // dependencies. A competing importer pin cannot witness
                        // changing that provider's own concrete binding.
                        named == Supply::Supplied
                            && (required
                                || peer::canonical_providers(&declared).get(name).is_none_or(
                                    |raw| resolved(doc, name, raw, &mut scratch) == Some(wanted),
                                ))
                    } else {
                        let fallback = peer::canonical_providers(&declared);
                        let evidence = fallback.get(name).map_or(alias, |raw| {
                            if resolved(doc, name, raw, &mut scratch) == Some(wanted) {
                                Supply::Supplied
                            } else {
                                Supply::Conflict
                            }
                        });
                        match evidence {
                            Supply::Missing => !required,
                            Supply::Conflict => false,
                            // An alias alone identifies the release. A
                            // flattened consumer may still load a different
                            // instance of that release from the automatic peers.
                            Supply::Supplied => {
                                !required
                                    || *unique_alias.get_or_init(|| {
                                        live_instances(doc).iter().all(|key| {
                                            key.as_str() == wanted
                                                || pin::package_key(key.as_str())
                                                    != pin::package_key(wanted)
                                        })
                                    })
                            }
                        }
                    };
                    if !compatible {
                        rejected.insert((id, group, dep));
                    }
                    reached = true;
                }
                Caller::Snapshot(parent) => pending.push((parent, true, named, alias)),
            }
        }
    }
    // Required suppliers use an index built outward from the projected
    // importer pins. A receiver outside those paths reaches no importer.
    (reached || !required).then_some(rejected)
}

fn local_provider(doc: &Value, key: &str, name: &str) -> Option<String> {
    local_binding(doc, key, name).map(|(pin, _)| pin)
}

fn local_binding(doc: &Value, key: &str, name: &str) -> Option<(String, BindingName)> {
    peer::snapshot_binding(doc, key, name, None)
}

// Follow corresponding edges from the original importer pins into the result.
// The surviving graph uses output identities, including its chosen witnesses.
pub(super) fn projected_paths<'a>(
    index: &Index<'a>,
    next: &'a Value,
    affected: &BTreeSet<&'a str>,
    roots: &[projection::Root<'a>],
    keys: &'a BTreeMap<&str, String>,
    choices: &[path_reuse::Choice],
) -> (HashSet<(&'a str, &'a str)>, Index<'a>) {
    let mut parents = ParentUses::new();
    let mut visited = HashSet::new();
    let mut pending = Vec::new();
    let mut scratch = String::new();
    for &(id, group, dep, original) in roots {
        let raw = next["importers"][id][group][dep]["version"]
            .as_str()
            .expect("project pin");
        let child = resolved(next, dep, raw, &mut scratch).expect("projected importer snapshot");
        parents
            .entry(child)
            .or_default()
            .push(Use::Root(id, group, dep));
        pending.push((original, child));
    }
    while let Some((original, chosen)) = pending.pop() {
        if !visited.insert((original, chosen)) {
            continue;
        }
        for (group, name, raw) in graph::dep_edges(&index.doc["snapshots"][original]) {
            let Some(old) = resolved(index.doc, name, raw.as_str().unwrap(), &mut scratch)
                .filter(|k| affected.contains(k))
            else {
                continue;
            };
            let Some(child) = next["snapshots"][chosen][group][name]
                .as_str()
                .and_then(|pin| resolved(next, name, pin, &mut scratch))
            else {
                continue;
            };
            if keys.get(old).map_or(old, String::as_str) == child
                || choices.iter().any(|c| {
                    c.parent == chosen && c.group == group && c.alias == *name && c.target == child
                })
            {
                parents
                    .entry(child)
                    .or_default()
                    .push(Use::Edge(chosen, group, name));
                pending.push((old, child));
            }
        }
    }
    (
        visited,
        Index {
            doc: next,
            base: index.base,
            parents,
            providers: BTreeMap::new(),
        },
    )
}
