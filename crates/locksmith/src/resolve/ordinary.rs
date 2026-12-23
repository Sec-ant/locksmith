//! Keep target releases on ordinary dependency edges of an adopted subtree.
pub(crate) mod checked_roots;
mod cycle_layout;
pub(crate) mod direct_readers;
mod group;
mod inherited;
pub(crate) mod optional_scope;
pub(crate) mod retained_owner;
pub(crate) mod shared;
pub(crate) mod unbound;

use super::required_peers::Adopter;
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use super::published::{
    ExposedDependency, KnownDependencyRole, PriorInstances, PublicationProjectionCache,
};
use crate::{
    DependencyVersion, DocumentKind, Lockfile, LockfileError, RegistryMetadata, Value,
    WorkspaceConfig,
    model::{catalog, config::ResolutionCompatibility, graph, manifest::Overrides, patch, pin},
    peer,
};

#[derive(Clone, Copy)]
pub(crate) struct AdoptedRoots<'a> {
    /// Roots selected from the installed graph. Additional peer-root
    /// witnesses can require a path outside this set.
    pub(crate) edges: Option<&'a Value>,
    pub(crate) final_importers: &'a serde_json::Map<String, Value>,
    pub(crate) optional: Option<&'a optional_scope::OptionalParents>,
}

#[derive(Default)]
pub(crate) struct ChildEdits {
    pub(crate) snapshots: BTreeMap<String, Value>,
    pub(crate) peer_rejections: Vec<PeerRejectedChild>,
}

pub(crate) struct PeerRejectedChild {
    parent: String,
    group: &'static str,
    alias: String,
    installed: String,
    baseline: String,
}

/// Other independently selected records can change the concrete peer reached
/// below an otherwise unchanged ordinary edge. Recheck only the exact
/// candidates whose original selection failed that last requirement.
pub(crate) fn restored_required_peer(
    rejected: &[PeerRejectedChild],
    baseline: &Lockfile,
    assembled: &Lockfile,
    config: &WorkspaceConfig,
    projects: &super::WorkspaceProjects<'_>,
) -> bool {
    let current = assembled.project().expect("assembled project");
    let target = baseline.project().expect("checked baseline project");
    let mut checks = super::required_peers::PeerChecks::new(current, target, config, projects);
    let live = OnceCell::new();
    rejected.iter().any(|edge| {
        current["snapshots"][&edge.parent][edge.group][&edge.alias]
            .as_str()
            .and_then(|pin| instance(current, &edge.alias, pin))
            == Some(edge.installed.as_str())
            && checks.preserves(
                &edge.installed,
                &edge.baseline,
                Adopter::Parent(&edge.parent),
            )
            && live
                .get_or_init(|| graph::reachable(current))
                .snapshots
                .contains(&edge.parent)
    })
}

/// The preferred graph stays immutable while the other graph is folded.
pub(crate) struct Target<'a> {
    lock: &'a Lockfile,
    prior: PriorInstances<'a>,
    bindings: HashMap<String, Option<Bindings>>,
}

impl<'a> Target<'a> {
    pub(crate) fn new(lock: &'a Lockfile) -> Self {
        Self {
            lock,
            prior: PriorInstances::new(lock.project().expect("target project")),
            bindings: HashMap::new(),
        }
    }
}

/// Plan ordinary edges into the baseline graph. Both inputs have already
/// been projected to the final configuration.
pub(crate) fn retain_children(
    locks: [&Lockfile; 2],
    (selected, roots): (&BTreeSet<String>, AdoptedRoots<'_>),
    config: &WorkspaceConfig,
    registry: Option<&RegistryMetadata>,
    patches: Option<&BTreeMap<String, String>>,
    affected: [&BTreeSet<String>; 2],
    projects: &super::WorkspaceProjects<'_>,
) -> Result<ChildEdits, LockfileError> {
    select(
        (&mut Target::new(locks[0]), locks[1]),
        selected.iter().map(String::as_str),
        [config; 2],
        registry,
        patches,
        Source::Baseline(affected, roots),
        projects,
    )
}

pub(crate) struct Fold<'a> {
    pub(crate) configurations: [&'a WorkspaceConfig; 2],
    pub(crate) supplied: Option<&'a WorkspaceConfig>,
    pub(crate) registry: Option<&'a RegistryMetadata>,
    pub(crate) patches: Option<&'a BTreeMap<String, String>>,
    pub(crate) projects: &'a super::WorkspaceProjects<'a>,
    pub(crate) hook: Option<&'a super::published::HookWitness<'a>>,
}

/// Reuse a target release already selected elsewhere in the final graph.
/// Package records, snapshot bodies and v13 peer selections then come from
/// the same assembled graph. Check the complete edit before publishing it.
pub(crate) fn fold_present(
    target: &mut Target<'_>,
    result: &mut Lockfile,
    fold: &Fold<'_>,
    include_parent: impl Fn(&str) -> bool,
) -> Result<bool, LockfileError> {
    let current = result.project().expect("assembled project");
    // A new peer context often changes only peer edges. Walk both graphs
    // only for an ordinary edge with an alternative pin or a publication.
    let preferred = target.lock.project().expect("target project");
    let v13 = crate::model::schema::is_v13(current);
    let candidates = graph::section(current, "snapshots")
        .into_iter()
        .flatten()
        .filter(|(key, _)| include_parent(key))
        .filter(|(key, body)| {
            let release = pin::package_key(key);
            let package = &current["packages"][release];
            package["resolution"]["integrity"].is_string()
                && graph::dep_edges(body).any(|(group, alias, raw)| {
                    if !v13 && graph::declares_peer(current, package, alias) {
                        return false;
                    }
                    fold.registry
                        .is_some_and(|r| r.releases.contains_key(release))
                        || target.prior.sources(key).any(|(_, previous)| {
                            previous[group][alias].as_str().is_some_and(|old| {
                                instance(preferred, alias, old)
                                    != raw.as_str().and_then(|v| instance(current, alias, v))
                            })
                        })
                })
        })
        .map(|(key, _)| key.as_str())
        .collect::<Vec<_>>();
    if candidates.is_empty() {
        return Ok(false);
    }
    let reachable = graph::reachable_snapshots_from(
        current,
        graph::section(current, "importers").into_iter().flatten(),
    );
    let parents = candidates
        .into_iter()
        .filter(|key| reachable.contains(*key));
    let edits = select(
        (target, result),
        parents,
        fold.configurations,
        fold.registry,
        fold.patches,
        Source::Present(&reachable),
        fold.projects,
    )?
    .snapshots;
    if edits.is_empty() {
        return Ok(false);
    }
    let mut next = result.clone();
    let output = next
        .document_mut(DocumentKind::Project)
        .expect("assembled project");
    for (key, body) in edits {
        output["snapshots"][key] = body;
    }
    graph::prune_scoped(output, DocumentKind::Project, current, fold.supplied)?;
    let accepted = super::accepts_fold(result, &next, fold.hook)?;
    if accepted {
        *result = next;
    }
    Ok(accepted)
}

#[derive(Clone, Copy)]
enum Source<'a> {
    Baseline([&'a BTreeSet<String>; 2], AdoptedRoots<'a>),
    Present(&'a HashSet<pin::SnapshotKey<&'a str>>),
}

fn registry_instance<'a>(
    doc: &Value,
    key: &'a str,
    config: &WorkspaceConfig,
) -> Option<(&'a str, DependencyVersion)> {
    let package = pin::package_key(key);
    let (name, version) = pin::package_parts(package)?;
    doc["packages"][package]["resolution"]["integrity"].as_str()?;
    Some((
        name,
        DependencyVersion::parse(version, config.runner_semantics())?,
    ))
}

fn instance<'a>(doc: &'a Value, name: &str, reference: &str) -> Option<&'a str> {
    super::locked_subtree::resolved(doc, name, reference, &mut String::new())
}

// A malformed sibling declaration group can hide a competing ordinary or peer role.
fn malformed_sibling_group(manifest: &Value, group: &str) -> bool {
    ["dependencies", "optionalDependencies", "peerDependencies"]
        .into_iter()
        .any(|field| field != group && manifest.get(field).is_some_and(|map| !map.is_object()))
}

fn select<'key>(
    (preferred, donor): (&mut Target<'_>, &Lockfile),
    selected: impl Iterator<Item = &'key str>,
    [before, config]: [&WorkspaceConfig; 2],
    registry: Option<&RegistryMetadata>,
    patches: Option<&BTreeMap<String, String>>,
    source: Source<'_>,
    projects: &super::WorkspaceProjects<'_>,
) -> Result<ChildEdits, LockfileError> {
    let locks = [preferred.lock, donor];
    let docs @ [target, current] = locks.map(|lock| lock.project().expect("project graph"));
    let selections = donor.peer_selections(DocumentKind::Project);
    let mut ownership = match source {
        Source::Baseline(
            _,
            AdoptedRoots {
                edges: Some(edges), ..
            },
        ) => graph::SourceOwnership::from_importers(
            current,
            edges.as_object().expect("selected importer edges"),
            selections,
        ),
        _ => graph::SourceOwnership::with_selections(current, selections),
    };
    let mut platforms = super::platform::PlatformChecks::new(docs);
    let mut groups = match source {
        Source::Baseline(_, roots) => super::platform::InstallGroups::new(
            docs,
            roots.edges,
            Some(roots.final_importers),
            selections,
        ),
        Source::Present(_) => {
            super::platform::InstallGroups::new([current, current], None, None, selections)
        }
    };
    // Most adoptions have no ordinary edge that can change. Only resolve
    // importer pins once the first such edge needs an ownership check.
    let pinned_importers = OnceCell::new();
    let independently_pinned = |alias: &str| {
        pinned_importers
            .get_or_init(|| {
                let mut changed = HashMap::<&str, HashSet<&str>>::new();
                for (id, importer) in graph::section(current, "importers").into_iter().flatten() {
                    for group in crate::model::schema::DEPENDENCY_GROUPS {
                        for (name, entry) in graph::section(importer, group).into_iter().flatten() {
                            let old = &target["importers"][id][group][name]["version"];
                            if let Some((old, new)) = old.as_str().zip(entry["version"].as_str())
                                && let Some((a, b)) =
                                    instance(target, name, old).zip(instance(current, name, new))
                                && a != b
                            {
                                changed.entry(name).or_default().insert(id);
                            }
                        }
                    }
                }
                changed
            })
            .get(alias)
            .is_some_and(|ids| ids.len() >= 2)
    };
    let mut portable = |parent: Option<&str>, child: &str, to: (usize, &str)| {
        platforms.accepts_with((1, child), to, |needed| {
            parent.is_some_and(|parent| {
                projects.admits_with_groups(&mut ownership, parent, needed, Some(&mut groups))
            })
        })
    };
    let rules = Overrides::new(current, config);
    let previous_rules = Overrides::new(target, before);
    let policy = ResolutionCompatibility::for_documents(before, config, target, current);
    let prior = &preferred.prior;
    let mut publications = PublicationProjectionCache::with_patches(
        patch::ManifestNeutralPatches::from_recorded(config, patches, current),
    );
    let registry = registry.filter(|r| {
        ((!config.resolution.has_pnpmfile() && current.get("pnpmfileChecksum").is_none())
            || r.hook_processed)
            && (current.get("packageExtensionsChecksum").is_none()
                || config.resolution.package_extensions.is_some())
    });
    let mut contexts = Contexts::new(locks);
    let mut identical_peers = HashSet::new();
    std::mem::swap(&mut contexts.observed[0], &mut preferred.bindings);
    let target_side = usize::from(matches!(source, Source::Present(_)));
    let mut required_peers =
        super::required_peers::PeerChecks::new(current, docs[target_side], config, projects);

    let target_reachable = OnceCell::new();
    let eligible = |key: &str| {
        target_reachable
            .get_or_init(|| {
                graph::reachable_snapshots_from(
                    target,
                    graph::section(target, "importers").into_iter().flatten(),
                )
            })
            .contains(key)
            && match source {
                Source::Baseline(affected, _) => !affected[0].contains(key),
                Source::Present(reachable) => reachable.contains(key),
            }
    };
    let affected =
        |key: &str| matches!(source, Source::Baseline(affected, _) if affected[1].contains(key));
    let candidates = OnceCell::new();
    let mut edits = BTreeMap::new();
    let mut peer_rejections = Vec::new();
    let mut unavailable_peers = HashMap::new();
    for key in selected {
        let body = &current["snapshots"][key];
        let release = pin::package_key(key);
        let package = &current["packages"][release];
        if graph::same_snapshot(body, &target["snapshots"][key])
            || affected(key)
            || !package["resolution"]["integrity"].is_string()
        {
            continue;
        }
        let Some((parent, version)) = pin::package_parts(release) else {
            continue;
        };
        let same_parent = target["packages"]
            .get(release)
            .is_some_and(|previous| graph::same_package(previous, package))
            && policy.unchanged(release);
        let previous = target["snapshots"].get(key);
        // A reconstructed key can hide a different provider behind the same
        // shortened peer suffix. Only use this parent's original ordinary pins
        // when its artifact and its concrete peer bindings still agree.
        if !same_parent && registry.is_none()
            || matches!(source, Source::Present(_))
                && previous.is_some()
                && (!same_parent
                    || !locks[0].same_project_peers(locks[1], key)
                    || !contexts.same(0, key, key, config))
        {
            continue;
        }
        let sibling_peers = OnceCell::new();
        let changed_names = OnceCell::new();
        let changing = || {
            changed_names.get_or_init(|| {
                let mut names = HashSet::new();
                for (group, name, value) in graph::dep_edges(body) {
                    if previous.is_some_and(|old| old[group].get(name) != Some(value)) {
                        names.insert(name.as_str());
                        let reference = value.as_str().expect("checked adopted snapshot edge");
                        names.insert(peer::canonical_binding(name, reference).0);
                    }
                }
                names
            })
        };
        // The immutable parent may install a provider alongside its consumers.
        // Restore their complete, witnessed assignment together: replacing
        // just the provider would leave its siblings bound to the other pin.
        if same_parent
            && let Source::Baseline(excluded, _) = source
            && !excluded[0].contains(key)
            && let Some(previous) = previous
            && !changing()
                .is_disjoint(sibling_peers.get_or_init(|| local_peer_names(current, body)))
            && !graph::transitive(body).any(|n| changing().contains(n))
            && locks[0].same_project_peers(locks[1], key)
            && let Some(comparable) =
                group::comparable_members(docs, previous, body, &mut unavailable_peers, |name| {
                    contexts.ordinary_edge(0, key, name) && contexts.ordinary_edge(1, key, name)
                })
            && graph::matching_snapshot_edges(&comparable, body, |_, name, old, new| {
                let old_key = instance(target, name, old);
                let new_key = instance(current, name, new);
                if old == new {
                    return old_key == new_key
                        && old_key.is_none_or(|k| {
                            let child = &current["snapshots"][k];
                            let references_changed_provider = graph::peer_names(
                                current,
                                &current["packages"][pin::package_key(k)],
                                child,
                            )
                            .into_iter()
                            .any(|name| {
                                changing().contains(name)
                                    || graph::dependency(child, name).is_some_and(|(_, pin)| {
                                        changing().contains(peer::canonical_binding(name, pin).0)
                                    })
                            });
                            !references_changed_provider || contexts.same(0, k, k, config)
                                // A direct external peer may keep a shortened identity.
                                // Both inputs must witness the same complete subtree.
                                || ([0, 1].into_iter().all(|side| contexts.external_peer(side, key, name, old))
                                    && super::locked_subtree::immutable_subtree(locks[0], locks[1], k, &mut identical_peers))
                        });
                }
                let Some((old_child, child)) = old_key.zip(new_key) else {
                    return false;
                };
                contexts.ordinary_edge(0, key, name)
                    && contexts.ordinary_edge(1, key, name)
                    && eligible(old_child)
                    && !affected(child)
                    && rules.same_applicable_rules(&previous_rules, name, parent, version)
                    && registry_instance(target, old_child, config)
                        .zip(registry_instance(current, child, config))
                        .is_some_and(|((a, _), (b, _))| a == b)
                    && contexts.compatible(0, old_child, child, config, Some(key))
                    // Every use of this child goes through this very parent.
                    // Its required siblings already constrain the admitted platforms.
                    && (portable(None,child,(0,old_child))
                        || portable(Some(key),key,(0,old_child)))
                    && required_peers.preserves(child, old_child, Adopter::Parent(key))
            })
        {
            let mut record = body.clone();
            for (group, name, reference) in graph::dep_edges(previous) {
                record[group][name] = reference.clone();
            }
            edits.insert(key.to_owned(), record);
            continue;
        }
        for (group, name, value) in graph::dep_edges(body) {
            let Some(child) = value.as_str().and_then(|r| instance(current, name, r)) else {
                continue;
            };
            if affected(child)
                // A new parent already pointing into the reachable target graph
                // has no additional child instance to eliminate.
                || (matches!(source, Source::Present(_)) && eligible(child))
                || !contexts.ordinary_edge(1, key, name)
                || target["snapshots"][key][group].get(name) == Some(value)
                || independently_pinned(name)
            {
                continue;
            }
            let Some((actual, _)) = registry_instance(current, child, config) else {
                continue;
            };
            let mut fits = |choice: &str, contexts: &mut Contexts<'_>, exact_parent: bool| {
                if !(eligible(choice)
                    && registry_instance(docs[target_side], choice, config)
                        .is_some_and(|(n, _)| n == actual)
                    && target["packages"][pin::package_key(choice)]["resolution"]["integrity"]
                        == docs[target_side]["packages"][pin::package_key(choice)]["resolution"]["integrity"])
                {
                    return None;
                }
                let retry = exact_parent
                    && matches!(source, Source::Baseline(_,roots)
                    if roots.optional.is_some_and(|plan|plan.allows(key,group,name,choice,child)));
                let witness = if contexts.same(target_side, choice, child, config)
                    || retry
                    || (exact_parent
                        && target_side == 0
                        && cycle_layout::witnessed(docs, (key, parent), choice, child))
                {
                    inherited::ChildWitness::Compatible
                } else if exact_parent {
                    contexts.keeps_unbound_transitives(key, choice, child, |sibling| {
                        graph::section(target, "snapshots")
                            .and_then(|snapshots| snapshots.get_key_value(sibling))
                            .is_some_and(|(root, _)| {
                                super::locked_subtree::immutable_subtree(
                                    locks[0],
                                    locks[1],
                                    root,
                                    &mut identical_peers,
                                )
                            })
                    })?
                } else {
                    return None;
                };
                portable(Some(key), child, (target_side, choice)).then_some(witness)
            };
            let external = sibling_peers.get_or_init(|| local_peer_names(current, body));
            if external.contains(name.as_str()) || external.contains(actual) {
                continue;
            }
            let mut witness = None;
            if same_parent && rules.same_applicable_rules(&previous_rules, name, parent, version) {
                let prior_children = || {
                    prior.sources(key).filter_map(|(previous, record)| {
                        let raw = record[group][name].as_str()?;
                        Some((previous, instance(target, name, raw)?))
                    })
                };
                // No prior parent can change this edge, and publication lookup cannot replace it.
                // Keep the whole witness set whenever even one prior instance differs.
                if (registry.is_none() || eligible(child))
                    && prior_children().all(|(_, old_child)| old_child == child)
                {
                    continue;
                }
                for (previous, old_child) in prior_children() {
                    // A differently bound parent is independent installed evidence.
                    // Its edge must not settle a conflict for the new parent.
                    if matches!(source, Source::Baseline(affected, _) if affected[0].contains(previous))
                        || !contexts.ordinary_edge(0, previous, name)
                    {
                        continue;
                    }
                    let Some(evidence) = fits(old_child, &mut contexts, previous == key) else {
                        continue;
                    };
                    if evidence == inherited::ChildWitness::RestoresPeer {
                        // The sibling proves the peer instance. Only the parent's
                        // effective declaration can admit the old ordinary release.
                        let Some(registry) = registry else { continue };
                        let declaration = publications.dependency(
                            (Some(registry), config, &rules), package, key, name,
                            "the original declaration is needed to restore the previous ordinary dependency",
                        )?;
                        if !matches!(declaration.role,
                            KnownDependencyRole::Present(ExposedDependency::Ordinary { group: recorded, specifier, .. })
                            if recorded == group && catalog::accepts_pin_from(
                                name, &specifier, &pin::reference(name, old_child), current, target, config))
                        {
                            continue;
                        }
                    }
                    if previous != key && !contexts.same(0, previous, key, config) {
                        continue;
                    }
                    if witness.is_some_and(|other| other != old_child) {
                        witness = None;
                        break;
                    }
                    witness = Some(old_child);
                }
            }
            let pick = if let Some(old) = witness {
                if old == child {
                    continue;
                }
                if !required_peers.preserves(child, old, Adopter::Parent(key)) {
                    if matches!(source, Source::Baseline(..))
                        && pin::package_key(old) != pin::package_key(child)
                        && target["snapshots"][key][group][name]
                            .as_str()
                            .and_then(|raw| instance(target, name, raw))
                            == Some(old)
                    {
                        peer_rejections.push(PeerRejectedChild {
                            parent: key.to_owned(),
                            group,
                            alias: name.to_owned(),
                            installed: child.to_owned(),
                            baseline: old.to_owned(),
                        });
                    }
                    continue;
                }
                Some(old)
            } else if let Some(registry) = registry
                && !eligible(child)
                && publications.publication_key(key).is_some()
                && !registry.manifest_unavailable(release)
                && !registry
                    .releases
                    .get(release)
                    .is_some_and(|r| malformed_sibling_group(&r.manifest, group))
                && (!matches!(source, Source::Present(_))
                    || registry.releases.contains_key(release))
            {
                // Index only target instances and prefer the highest admissible
                // release. The already-selected target instance is a fixed point.
                let versions = candidates.get_or_init(|| {
                    let mut index = HashMap::<_, Vec<_>>::new();
                    for key in graph::section(target, "snapshots")
                        .into_iter()
                        .flat_map(|m| m.keys())
                    {
                        if eligible(key)
                            && let Some((name, v)) = registry_instance(target, key, config)
                        {
                            index.entry(name).or_default().push((v, key.as_str()));
                        }
                    }
                    for choices in index.values_mut() {
                        choices.sort_by(|(l, a), (r, b)| {
                            r.partial_cmp(l).expect("one runner grammar").then(a.cmp(b))
                        });
                    }
                    index
                });
                let Some(choices) = versions.get(actual) else {
                    continue;
                };
                let mut compatible = choices
                    .iter()
                    .map(|(_, k)| *k)
                    .filter(|k| fits(k, &mut contexts, false).is_some())
                    .peekable();
                if compatible.peek().is_none() {
                    continue;
                }
                let declaration = publications.dependency(
                    (Some(registry), config, &rules),
                    package,
                    key,
                    name,
                    "original declaration is needed to retain an existing transitive pin",
                )?;
                let KnownDependencyRole::Present(ExposedDependency::Ordinary {
                    group: recorded,
                    specifier,
                    ..
                }) = declaration.role
                else {
                    continue;
                };
                if recorded != group {
                    continue;
                }
                compatible.find(|k| {
                    catalog::accepts_pin_from(
                        name,
                        &specifier,
                        &pin::reference(name, k),
                        current,
                        docs[target_side],
                        config,
                    ) && required_peers.preserves(child, k, Adopter::Parent(key))
                })
            } else {
                None
            };
            if let Some(pick) = pick {
                edits.entry(key.to_owned()).or_insert_with(|| body.clone())[group][name] =
                    pin::reference(name, pick).into();
            }
        }
    }
    std::mem::swap(&mut contexts.observed[0], &mut preferred.bindings);
    Ok(ChildEdits {
        snapshots: edits,
        peer_rejections,
    })
}

type Bindings = Rc<BTreeMap<String, String>>;

struct Contexts<'a> {
    docs: [&'a Value; 2],
    merger: peer::Merger<'a>,
    observed: [HashMap<String, Option<Bindings>>; 2],
}
impl<'a> Contexts<'a> {
    fn new(locks: [&'a Lockfile; 2]) -> Self {
        Self {
            docs: locks.map(|l| l.project().expect("project graph")),
            merger: peer::Merger::from_locks(
                DocumentKind::Project,
                [Some(locks[0]), Some(locks[1]), None],
            ),
            observed: Default::default(),
        }
    }

    fn bindings(&mut self, side: usize, key: &str) -> Option<Bindings> {
        if let Some(known) = self.observed[side].get(key) {
            return known.clone();
        }
        let known = self.merger.recorded_bindings(side, key);
        self.observed[side].insert(key.into(), known.clone());
        known
    }

    fn comparison_bindings(
        &mut self,
        mut pair: [(usize, &str); 2],
        require_equal: bool,
        config: &WorkspaceConfig,
    ) -> Option<[Bindings; 2]> {
        let [(left, a), (right, b)] = pair;
        let mut swapped = false;
        if require_equal {
            if self
                .merger
                .records_different_releases(pair[0], pair[1], config)
            {
                return None;
            }
            let left_cached = self.observed[left].get(a);
            let right_cached = self.observed[right].get(b);
            if left_cached.is_some_and(Option::is_none) || right_cached.is_some_and(Option::is_none)
            {
                return None;
            }
            // A recovered or named context can disprove an opaque identity
            // before searching all possible transitive providers for the hash.
            swapped = left_cached.is_none()
                && (right_cached.is_some()
                    || (pin::context_tokens(a).is_none() && pin::context_tokens(b).is_some()));
            if swapped {
                pair.swap(0, 1);
            }
        }
        let [(s, k), (other, next)] = pair;
        let first = self.bindings(s, k)?;
        if require_equal
            && !self.observed[other].contains_key(next)
            && !self.merger.admits_hash(other, next, &first)
        {
            return None;
        }
        let second = self.bindings(other, next)?;
        Some(if swapped {
            [second, first]
        } else {
            [first, second]
        })
    }

    fn ordinary_edge(&self, side: usize, parent: &str, name: &str) -> bool {
        let doc = self.docs[side];
        !graph::declares_peer(doc, &doc["packages"][pin::package_key(parent)], name)
            || self
                .merger
                .selected_peers(side, parent)
                .is_some_and(|peers| peers.direct(name) == Some(false))
    }

    fn external_peer(&self, side: usize, parent: &str, name: &str, raw: &str) -> bool {
        let doc = self.docs[side];
        if !graph::declares_peer(doc, &doc["packages"][pin::package_key(parent)], name) {
            return false;
        }
        if let Some(wire) = self.merger.selected_peers(side, parent) {
            return wire.direct(name) == Some(true);
        }
        matches!(
            super::published::verified_peer_binding(parent, name, Some(raw), || None),
            Ok(true)
        )
    }

    fn same(
        &mut self,
        side: usize,
        wanted: &str,
        installed: &str,
        config: &WorkspaceConfig,
    ) -> bool {
        self.compatible(side, wanted, installed, config, None)
    }

    // Only an exact parent restoring all its ordinary siblings can witness
    // different concrete providers in the two child bindings.
    fn compatible(
        &mut self,
        side: usize,
        wanted: &str,
        installed: &str,
        config: &WorkspaceConfig,
        parent: Option<&str>,
    ) -> bool {
        if patch::hash_in_key(wanted) != patch::hash_in_key(installed) {
            return false;
        }
        let [left, right] = [(side, wanted), (1, installed)].map(|(s, key)| {
            let doc = self.docs[s];
            graph::peer_names(
                doc,
                &doc["packages"][pin::package_key(key)],
                &doc["snapshots"][key],
            )
        });
        if left != right {
            return false;
        }
        if left.is_empty()
            && [wanted, installed].into_iter().all(|key| {
                patch::split_suffix(&key[pin::package_key(key).len()..])
                    .is_ok_and(|parts| parts.peers.is_empty())
            })
        {
            return true;
        }
        let Some([old, new]) =
            self.comparison_bindings([(side, wanted), (1, installed)], parent.is_none(), config)
        else {
            return false;
        };
        let target = &self.docs[side]["packages"][pin::package_key(wanted)];
        let current = &self.docs[1]["packages"][pin::package_key(installed)];
        let bindings_match = old == new
            || parent.is_some_and(|parent| {
                old.len() == new.len()
                    && old.iter().all(|(name, a)| {
                        let Some(b) = new.get(name) else { return false };
                        a == b
                            || [(side, a), (1, b)].into_iter().all(|(side, pin)| {
                                let doc = self.docs[side];
                                self.ordinary_edge(side, parent, name)
                                    && graph::dependency(&doc["snapshots"][parent], name)
                                        .is_some_and(|(_, local)| {
                                            instance(doc, name, local).is_some_and(|local| {
                                                if let Some(concrete) = instance(doc, name, pin) {
                                                    return concrete == local;
                                                }
                                                // A shortened transitive binding can identify the
                                                // only installed instance of its provider release.
                                                let release =
                                                    pin::SnapshotKey::from_record(local).package();
                                                if pin::reference(name, release.as_str()) != *pin {
                                                    return false;
                                                }
                                                let mut variants = self
                                                    .merger
                                                    .locked_instances_typed(side, release);
                                                variants
                                                    .next()
                                                    .is_some_and(|key| key.as_str() == local)
                                                    && variants.next().is_none()
                                            })
                                        })
                            })
                    })
            });
        bindings_match
            && graph::section(target, "peerDependencies")
                .into_iter()
                .flatten()
                .all(|(name, range)| {
                    let optional = target["peerDependenciesMeta"][name]["optional"] == true;
                    if range == &current["peerDependencies"][name]
                        && (optional || current["peerDependenciesMeta"][name]["optional"] != true)
                    {
                        return true;
                    }
                    let Some(bound) = old.get(name) else {
                        return optional;
                    };
                    let version = pin::package_key(peer::canonical_binding(name, bound).1)
                        .parse()
                        .ok();
                    range.as_str().zip(version).is_some_and(|(range, version)| {
                        peer::range::PeerRange::new(
                            range,
                            peer::range::PeerVersionMatching::for_pnpm(
                                config.pnpm_version.as_ref(),
                            ),
                        )
                        .accepts(&version)
                    })
                })
    }
}

/// Reconciliation may make the baseline release of an existing ordinary edge
/// usable. Check its complete peer assignment before requesting reselection.
pub(crate) fn restored_peer_for_previous_release(
    locks: [&Lockfile; 3],
    config: &WorkspaceConfig,
) -> bool {
    let [base, installed, result] = locks.map(|l| l.project().expect("project graph"));
    let mut before = Contexts::new([locks[0], locks[1]]);
    let mut after = Contexts::new([locks[0], locks[2]]);
    let mut checked = HashSet::new();
    for (parent, body) in graph::section(result, "snapshots").into_iter().flatten() {
        let Some(old) = base["snapshots"].get(parent) else {
            continue;
        };
        let Some(source) = installed["snapshots"].get(parent) else {
            continue;
        };
        for (group, name, raw) in graph::dep_edges(body) {
            let Some(prior) = old[group]
                .get(name)
                .filter(|v| *v != raw)
                .and_then(Value::as_str)
            else {
                continue;
            };
            if source[group].get(name) != Some(raw)
                || !after.ordinary_edge(0, parent, name)
                || !after.ordinary_edge(1, parent, name)
            {
                continue;
            }
            let Some((previous, chosen)) = instance(base, name, prior)
                .zip(raw.as_str().and_then(|r| instance(result, name, r)))
            else {
                continue;
            };
            let previous_release = pin::package_key(previous);
            let chosen_release = pin::package_key(chosen);
            if previous_release == chosen_release
                || pin::package_parts(previous_release)
                    .zip(pin::package_parts(chosen_release))
                    .is_none_or(|((a, _), (b, _))| a != b)
                || raw.as_str().and_then(|r| instance(installed, name, r)) != Some(chosen)
                || !checked.insert((previous, chosen))
            {
                continue;
            }
            if after.same(0, previous, chosen, config) && !before.same(0, previous, chosen, config)
            {
                return true;
            }
        }
    }
    false
}

// A parent's ordinary dependency can also supply a sibling's peer. Moving
// only the provider would disconnect that sibling from its enclosing scope.
fn local_peer_names<'a>(doc: &'a Value, body: &'a Value) -> HashSet<&'a str> {
    let mut names: HashSet<_> = graph::transitive(body).collect();
    for (_, edge, value) in graph::dep_edges(body) {
        let Some(key) = value.as_str().and_then(|r| instance(doc, edge, r)) else {
            continue;
        };
        let child = &doc["snapshots"][key];
        let package = &doc["packages"][pin::package_key(key)];
        for name in graph::direct_peer_names(doc, package, child).chain(graph::transitive(child)) {
            names.insert(name);
            if let Some((_, r)) = graph::dependency(child, name) {
                names.insert(peer::canonical_binding(name, r).0);
            }
        }
    }
    names
}
