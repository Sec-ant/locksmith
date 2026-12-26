//! Select changed importer edges and retain the baseline graph outside their closure.
use super::{
    ChangeSet, ConvergeOptions, ManifestChange, affected_by, check_baseline_manifest, get,
    importer_dependency, projection, retained_graph, root_providers,
};
use crate::{
    Lockfile, LockfileError, Value,
    model::{catalog, graph, manifest, pin, schema},
};
use serde_json::Map;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

const METADATA: [&str; 15] = [
    "peerDependencies",
    "peerDependenciesMeta",
    "dependenciesMeta",
    "name",
    "version",
    "bin",
    "engines",
    "os",
    "cpu",
    "libc",
    "bundledDependencies",
    "bundleDependencies",
    "publishConfig",
    "type",
    "exports",
];

struct LocalGraph<'a> {
    document: &'a Value,
    projects: graph::LinkedProjects<'a>,
    local_packages: HashMap<&'a str, String>,
}

fn package_directory(package: &Value) -> Option<&str> {
    package.get("resolution")?.get("directory")?.as_str()
}

/// Classify a changed pin without indexing unrelated packages.
fn is_local_reference(document: &Value, name: &str, reference: &str) -> bool {
    reference.starts_with("link:")
        || graph::section(document, "packages").is_some_and(|packages| {
            let key = graph::snapshot_key(name, reference, graph::section(document, "snapshots"));
            packages
                .get(pin::package_key(&key))
                .and_then(package_directory)
                .is_some()
        })
}

impl<'a> LocalGraph<'a> {
    fn new(document: &'a Value) -> Self {
        let mut local_packages = HashMap::new();
        for (key, pkg) in graph::section(document, "packages").into_iter().flatten() {
            if let Some(directory) = package_directory(pkg) {
                local_packages.insert(key.as_str(), graph::linked_importer(".", directory));
            }
        }
        Self {
            document,
            projects: graph::LinkedProjects::new(document.get("importers")),
            local_packages,
        }
    }
    fn target(&self, importer: &str, name: &str, dep: &Value) -> Option<String> {
        let reference = dep.get("version")?.as_str()?;
        if let Some(path) = reference.strip_prefix("link:") {
            return Some(self.projects.resolve(importer, path));
        }
        if self.local_packages.is_empty() {
            return None;
        }
        let key = graph::snapshot_key(name, reference, graph::section(self.document, "snapshots"));
        self.local_packages.get(pin::package_key(&key)).cloned()
    }
}

type SpecifierEdits<'a> = BTreeMap<(&'a str, &'static str, &'a str), (&'a Value, &'a str)>;
struct ManifestEdits<'a> {
    changed: BTreeMap<&'a str, &'a ManifestChange<'a>>,
    manifests: BTreeMap<&'a str, &'a ManifestChange<'a>>,
    specifiers: SpecifierEdits<'a>,
    only_specifiers: bool,
    metadata_importers: BTreeSet<&'a str>,
    providers: BTreeMap<String, BTreeSet<&'a str>>,
    forced: BTreeSet<(&'a str, &'a str)>,
}

/// An unchanged workspace declaration may still have a stale link in the baseline.
fn corrected_member_links<'a>(
    base: &Value,
    donor: &'a Value,
    manifests: &BTreeMap<&'a str, &'a ManifestChange<'a>>,
    config: &crate::WorkspaceConfig,
) -> BTreeSet<(&'a str, &'a str)> {
    let mut forced = BTreeSet::new();
    let unknown_targets = std::cell::OnceCell::new();
    let importers = &donor["importers"];
    for (&id, change) in manifests {
        if change.after.is_none() {
            continue;
        }
        let installed = &importers[id];
        for group in schema::DEPENDENCY_GROUPS {
            for (name, entry) in graph::section(installed, group).into_iter().flatten() {
                let Some(new) = entry["version"]
                    .as_str()
                    .and_then(|s| s.strip_prefix("link:"))
                else {
                    continue;
                };
                let Some(old) = base["importers"][id][group][name]["version"]
                    .as_str()
                    .and_then(|s| s.strip_prefix("link:"))
                    .filter(|&old| old != new)
                else {
                    continue;
                };
                let Some(request) = entry["specifier"]
                    .as_str()
                    .and_then(|s| config.catalog_specifier(name, s))
                    .and_then(|s| s.strip_prefix("workspace:").map(str::trim))
                else {
                    continue;
                };
                let [old, new] = [old, new].map(|p| graph::linked_importer(id, p));
                let use_installed = if request.starts_with('.') {
                    old != new && graph::linked_importer(id, request) == new
                } else {
                    // An omitted member can publish to the old directory even if its own ID differs.
                    let unknown = unknown_targets.get_or_init(|| {
                        graph::section(donor, "importers")
                            .into_iter()
                            .flatten()
                            .filter(|(id, _)| {
                                manifests.get(id.as_str()).is_none_or(|m| m.after.is_none())
                            })
                            .map(|(id, record)| {
                                graph::importer_publish_directory(id, record)
                                    .unwrap_or_else(|| id.clone())
                            })
                            .collect::<HashSet<_>>()
                    });
                    if unknown.contains(&old) {
                        continue;
                    }
                    let (package, range) = pin::workspace_request(name, request);
                    let matches = |dir: &str| {
                        crate::model::workspace_links::matches_workspace_member(
                            config,
                            package,
                            range,
                            dir,
                            manifests
                                .iter()
                                .filter_map(|(&path, m)| Some((path, m.after?))),
                        )
                    };
                    !matches(&old) && matches(&new)
                };
                if use_installed {
                    forced.insert((id, name.as_str()));
                }
            }
        }
    }
    forced
}

/// A frozen platform lock alone cannot distinguish a new dependency from
/// an earlier deliberate omission. Compare the two effective declarations.
pub(super) fn check_platform_edits(
    baseline: &Lockfile,
    installed: &Value,
    changes: &[ManifestChange<'_>],
    config: &crate::WorkspaceConfig,
    options: ConvergeOptions<'_>,
) -> Result<(), LockfileError> {
    let (Some(targets), Some(base)) = (config.resolution_platforms(), baseline.project()) else {
        return Ok(());
    };
    let before = options.baseline_configuration.unwrap_or(config);
    let earlier = manifest::Overrides::new(base, before);
    let current = manifest::Overrides::new(installed, config);
    for change in changes {
        let id = change.importer;
        let Some(after) = change
            .after
            .filter(|m| m.get("optionalDependencies").is_some())
        else {
            continue;
        };
        let previous = change
            .before
            .map(|m| manifest::declarations(m, &earlier, id))
            .transpose()?;
        for (name, (group, spec)) in manifest::declarations(after, &current, id)? {
            if group != "optionalDependencies"
                || installed["importers"][id][group].get(name).is_some()
            {
                continue;
            }
            if !crate::model::workspace_links::injected(name, after, config)
                && crate::model::workspace_links::implicit_member(
                    config,
                    name,
                    &spec,
                    options.registry,
                    |package| {
                        changes
                            .iter()
                            .filter_map(|c| c.after)
                            .filter(move |member| member["name"] == package)
                    },
                )
            {
                if config.resolution.lock.exclude_links_from_lockfile {
                    continue;
                }
                return Err(manifest::mismatch(
                    id,
                    "candidate",
                    format!("missing workspace link for {name}"),
                ));
            }
            if base["settings"]["resolvePlatforms"]
                .as_array()
                .map(Vec::as_slice)
                == Some(targets)
                && base["importers"][id][group].get(name).is_none()
                && previous
                    .as_ref()
                    .and_then(|deps| deps.get(name))
                    .is_some_and(|(old_group, old)| {
                        *old_group == group
                            && before
                                .catalog_specifier(name, old)
                                .zip(config.catalog_specifier(name, &spec))
                                .is_some_and(|(old, new)| old == new)
                    })
            {
                continue;
            }
            match options.registry.and_then(|registry| {
                manifest::excluded_on_all_targets(config, registry, targets, name, &spec)
            }) {
                Some(true) => continue,
                Some(false) => {
                    return Err(manifest::mismatch(
                        id,
                        "candidate",
                        format!("missing optional dependency {name} for the configured platforms"),
                    ));
                }
                None => {
                    return Err(crate::resolve::published::need_publication(
                        &["importers", id, group, name],
                        config.catalog_specifier(name, &spec).and_then(|s| {
                            crate::RegistryRequest::version(
                                name,
                                config.registry_specifier(s),
                                config.runner_semantics(),
                            )
                        }),
                        config,
                        options.registry,
                        format!(
                            "the selected release of {name} is needed to check its supported platforms"
                        ),
                    ));
                }
            }
        }
    }
    Ok(())
}

fn manifest_edits<'a>(
    [base, donor]: [&'a Value; 2],
    rules: [&manifest::Overrides<'_>; 2],
    inputs: ChangeSet<'a>,
    configured: Option<&'a projection::Projection>,
    baseline_configuration: Option<&crate::WorkspaceConfig>,
) -> Result<ManifestEdits<'a>, LockfileError> {
    let [baseline_rules, candidate_rules] = rules;
    let root_choices = configured.map(|p| &p.roots);
    let mut changed = BTreeMap::new();
    let mut specifiers = BTreeMap::new();
    let mut only_specifiers = true;
    let mut metadata_importers = BTreeSet::new();
    let mut providers: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
    let mut manifests = BTreeMap::new();
    for change in inputs.manifests {
        if manifests.insert(change.importer, change).is_some() {
            return Err(LockfileError::InvalidManifest(change.importer.into()));
        }
        check_baseline_manifest(baseline_rules, change, baseline_configuration, inputs)?;
        let recorded = inputs.recorded.contains(change.importer);
        let choices = root_choices.and_then(|r| r.get(change.importer));
        if !recorded
            && choices.is_none()
            && change.before.is_some()
            && change.before == change.after
        {
            continue;
        }
        let metadata = METADATA
            .iter()
            .any(|key| get(change.before, key) != get(change.after, key))
            || get(change.before, "scripts").and_then(|v| v.get("prepare"))
                != get(change.after, "scripts").and_then(|v| v.get("prepare"));
        let same_project = change.before.is_some() && change.after.is_some() && !metadata;
        if same_project
            && choices.is_none()
            && !recorded
            && schema::DEPENDENCY_GROUPS
                .iter()
                .all(|key| get(change.before, key) == get(change.after, key))
        {
            continue;
        }
        manifest::check(candidate_rules, change.importer, change.after, "candidate")?;
        let mut names = BTreeSet::new();
        for field in schema::DEPENDENCY_GROUPS
            .into_iter()
            .chain(["peerDependencies"])
        {
            // The verified importer contains the candidate's effective specifiers.
            // Peer declarations are only available in the manifest itself.
            let from_importer = recorded && field != "peerDependencies";
            let after = if from_importer {
                donor["importers"].get(change.importer)
            } else {
                change.after
            };
            for manifest in [change.before, after].into_iter().flatten() {
                for name in graph::section(manifest, field)
                    .into_iter()
                    .flat_map(|deps| deps.keys())
                {
                    let next = get(after, field).and_then(|v| v.get(name));
                    let specifier = if from_importer {
                        next.and_then(|v| v.get("specifier"))
                    } else {
                        next
                    };
                    if get(change.before, field).and_then(|v| v.get(name)) != specifier {
                        names.insert(name);
                    }
                }
            }
        }
        // A catalog refresh can inspect hundreds of roots and retain their
        // baseline pins. Those projects still need manifest validation, but
        // their consumers have no new resolution to adopt.
        if same_project
            && names.is_empty()
            && choices.is_none_or(|roots| {
                roots
                    .values()
                    .all(|c| *c == projection::RootChoice::Baseline)
            })
        {
            continue;
        }
        if metadata || change.before.is_none() {
            metadata_importers.insert(change.importer);
        }
        only_specifiers &= !metadata && change.before.is_some() && change.after.is_some();
        for name in names {
            let old = importer_dependency(base, change.importer, name);
            let new = importer_dependency(donor, change.importer, name);
            let peer_changed = get(change.before, "peerDependencies").and_then(|v| v.get(name))
                != get(change.after, "peerDependencies").and_then(|v| v.get(name));
            if !peer_changed
                && let (Some((old_group, previous)), Some((new_group, next))) = (old, new)
                && let (Some(pin), Some(declaration)) =
                    (previous["version"].as_str(), next["specifier"].as_str())
                && catalog::accepts_pin(
                    name,
                    declaration,
                    pin,
                    base,
                    candidate_rules.configuration(),
                )
                && !is_local_reference(base, name, pin)
                && !is_local_reference(
                    donor,
                    name,
                    next["version"]
                        .as_str()
                        .expect("manifest-checked candidate pin"),
                )
            {
                only_specifiers &= old_group == new_group;
                specifiers.insert(
                    (change.importer, new_group, name.as_str()),
                    (previous, declaration),
                );
                continue;
            }
            only_specifiers = false;
            providers
                .entry(name.clone())
                .or_default()
                .insert(change.importer);
            for (doc, dependency) in [(base, old), (donor, new)] {
                let Some(pin) = dependency.and_then(|(_, record)| record["version"].as_str())
                else {
                    continue;
                };
                let key = graph::snapshot_key(name, pin, graph::section(doc, "snapshots"));
                if let Some((actual, _)) = pin::package_parts(pin::package_key(&key)) {
                    providers
                        .entry(actual.into())
                        .or_default()
                        .insert(change.importer);
                }
            }
        }
        for m in [change.before, change.after].into_iter().flatten() {
            if let Some(name) = m.get("name").and_then(Value::as_str) {
                providers
                    .entry(name.into())
                    .or_default()
                    .insert(change.importer);
            }
        }
        changed.insert(change.importer, change);
    }
    let mut forced =
        corrected_member_links(base, donor, &manifests, candidate_rules.configuration());
    for (importer, name) in inputs.keep_installed {
        let id = importer.as_str();
        let change = manifests.get(id).ok_or_else(|| {
            manifest::mismatch(
                id,
                "candidate",
                "include the manifest for an explicit installed update",
            )
        })?;
        manifest::check(candidate_rules, id, change.after, "candidate")?;
        let (group, _) = importer_dependency(donor, id, name).ok_or_else(|| {
            manifest::mismatch(
                id,
                "candidate",
                format!("missing requested installed dependency {name}"),
            )
        })?;
        specifiers.remove(&(id, group, name.as_str()));
        forced.insert((id, name.as_str()));
    }
    for &(id, name) in &forced {
        changed.insert(id, manifests[id]);
        providers.entry(name.to_owned()).or_default().insert(id);
        only_specifiers = false;
    }
    if let Some(roots) = root_choices {
        for (id, choices) in roots {
            for (name, choice) in choices {
                if *choice == projection::RootChoice::Installed {
                    forced.insert((id.as_str(), name.as_str()));
                    providers.entry(name.clone()).or_default().insert(id);
                    only_specifiers = false;
                } else if let (Some(old), Some((group, new))) = (
                    match choice {
                        projection::RootChoice::CatalogPin(pin) => {
                            only_specifiers = false;
                            Some(pin)
                        }
                        _ => importer_dependency(base, id, name).map(|(_, dep)| dep),
                    },
                    importer_dependency(donor, id, name),
                ) {
                    specifiers.insert(
                        (id, group, name),
                        (
                            old,
                            new["specifier"].as_str().ok_or_else(|| {
                                manifest::mismatch(id, "candidate", "missing specifier")
                            })?,
                        ),
                    );
                }
            }
        }
    }
    Ok(ManifestEdits {
        changed,
        manifests,
        specifiers,
        only_specifiers,
        metadata_importers,
        providers,
        forced,
    })
}

struct LocalChanges<'a> {
    affected: BTreeSet<String>,
    forward: HashMap<String, Vec<String>>,
    installed_peers: BTreeMap<&'a str, BTreeSet<&'a str>>,
}

/// Overlay of modified/added/removed importers on top of borrowed `base["importers"]`,
/// avoiding a deep clone of all unchanged importers before final assembly.
pub(super) struct ImporterOverlay<'a> {
    base: Option<&'a Map<String, Value>>,
    edits: Map<String, Value>,
    removed: HashSet<String>,
}

impl<'a> ImporterOverlay<'a> {
    fn new(base: &'a Value) -> Self {
        Self {
            base: base.get("importers").and_then(Value::as_object),
            edits: Map::new(),
            removed: HashSet::new(),
        }
    }

    pub(super) fn get(&self, id: &str) -> Option<&Value> {
        if self.removed.contains(id) {
            return None;
        }
        self.edits
            .get(id)
            .or_else(|| self.base.and_then(|map| map.get(id)))
    }

    pub(super) fn get_mut(&mut self, id: &str) -> Option<&mut Value> {
        assert!(!self.removed.contains(id), "cannot edit a removed importer");
        if !self.edits.contains_key(id) {
            let value = self.base.and_then(|map| map.get(id))?.clone();
            self.edits.insert(id.to_owned(), value);
        }
        self.edits.get_mut(id)
    }

    pub(super) fn keys(&self) -> BTreeSet<String> {
        let mut keys: BTreeSet<String> = self
            .base
            .into_iter()
            .flatten()
            .map(|(k, _)| k)
            .filter(|k| !self.removed.contains(k.as_str()))
            .cloned()
            .collect();
        keys.extend(self.edits.keys().cloned());
        keys
    }
}

fn local_changes<'a>(
    graphs: [&LocalGraph; 2],
    edits: &ManifestEdits<'a>,
    candidate_rules: &manifest::Overrides,
) -> Result<LocalChanges<'a>, LockfileError> {
    let [base, donor] = graphs.map(|g| g.document);
    // Propagate local package changes through workspace consumers, including
    // injected/file packages. This changes edge provenance, not entire importers.
    let mut reverse: HashMap<String, Vec<String>> = HashMap::new();
    let mut forward: HashMap<String, Vec<String>> = HashMap::new();
    let base_importers = graph::section(base, "importers");
    // Unchanged dependency records can resolve differently when a project ID
    // or publish directory changes, even without injected/file packages.
    let skip_unchanged = graphs[0].local_packages.is_empty()
        && graphs[1].local_packages.is_empty()
        && base_importers
            .zip(graph::section(donor, "importers"))
            .is_some_and(|(before, after)| {
                before.len() == after.len()
                    && before.iter().all(|(id, record)| {
                        after.get(id).is_some_and(|next| {
                            ["publishDirectory", "linkDirectory"]
                                .iter()
                                .all(|field| record.get(field) == next.get(field))
                        })
                    })
            });
    for (idx, graph) in graphs.into_iter().enumerate() {
        let document = graph.document;
        for (id, record) in graph::section(document, "importers").into_iter().flatten() {
            if idx == 1 && skip_unchanged && base_importers.and_then(|m| m.get(id)) == Some(record)
            {
                continue;
            }
            for group in schema::DEPENDENCY_GROUPS {
                for (name, dep) in record
                    .get(group)
                    .and_then(Value::as_object)
                    .into_iter()
                    .flatten()
                {
                    if let Some(target) = graph.target(id, name, dep) {
                        reverse.entry(target.clone()).or_default().push(id.clone());
                        forward.entry(id.clone()).or_default().push(target);
                    }
                }
            }
        }
    }
    for edges in reverse.values_mut().chain(forward.values_mut()) {
        edges.sort_unstable();
        edges.dedup();
    }
    let mut installed_peers = BTreeMap::<_, BTreeSet<_>>::new();
    let inherit = candidate_rules
        .configuration()
        .resolution
        .workspace_root_peers;
    for (&id, change) in &edits.manifests {
        let Some(after) = change.after else { continue };
        for name in graph::section(after, "peerDependencies")
            .into_iter()
            .flat_map(|peers| peers.keys())
        {
            let Some(sources) = edits.providers.get(name) else {
                continue;
            };
            if importer_dependency(base, id, name) != importer_dependency(donor, id, name)
                && schema::DEPENDENCY_GROUPS
                    .iter()
                    .all(|group| after[*group].get(name).is_none())
                && ((inherit && sources.contains("."))
                    || supplied_by_consumer(id, name, sources, &reverse, donor))
            {
                installed_peers.entry(id).or_default().insert(name.as_str());
            }
        }
    }
    let mut affected: BTreeSet<String> = edits.changed.keys().map(|s| (*s).into()).collect();
    let mut queue: VecDeque<_> = affected.iter().cloned().collect();
    let mut descendants = affected.clone();
    while let Some(parent) = queue.pop_front() {
        for target in forward.get(&parent).into_iter().flatten() {
            if !descendants.insert(target.clone()) {
                continue;
            }
            queue.push_back(target.clone());
            let old = base.get("importers").and_then(|v| v.get(target));
            let new = donor.get("importers").and_then(|v| v.get(target));
            if old != new {
                let context = edits.manifests.get(target.as_str()).ok_or_else(|| {
                    manifest::mismatch(
                        target,
                        "candidate",
                        "include before/after manifests for this affected local dependency",
                    )
                })?;
                manifest::check(candidate_rules, target, context.after, "candidate")?;
                // An unchanged member retains ordinary registry pins. A peer
                // selected from a changed provider does affect its consumers.
                if installed_peers.contains_key(target.as_str()) {
                    affected.insert(target.clone());
                }
            }
        }
    }
    let mut queue: VecDeque<_> = affected.iter().cloned().collect();
    while let Some(target) = queue.pop_front() {
        for parent in reverse.get(&target).into_iter().flatten() {
            if affected.insert(parent.clone()) {
                queue.push_back(parent.clone());
            }
        }
    }
    Ok(LocalChanges {
        affected,
        forward,
        installed_peers,
    })
}

struct SelectedEdges<'a> {
    output: ImporterOverlay<'a>,
    retained: Map<String, Value>,
    adopted: Map<String, Value>,
    unchanged: HashSet<String>,
    local_base: BTreeSet<String>,
    local_donor: BTreeSet<String>,
}

pub(super) mod required_providers;

fn select_edges<'a>(
    graphs: [&LocalGraph<'a>; 2],
    edits: &ManifestEdits,
    locals: LocalChanges,
    configured: Option<&projection::Projection>,
) -> Result<SelectedEdges<'a>, LockfileError> {
    let [base, donor] = graphs.map(|g| g.document);
    let LocalChanges {
        affected,
        forward,
        installed_peers,
    } = locals;
    let local_base = affected_snapshots(graphs[0], &affected);
    let local_donor = affected_snapshots(graphs[1], &affected);
    let mut output = ImporterOverlay::new(base);
    let mut added_ids: Vec<&str> = Vec::new();
    for (id, change) in &edits.changed {
        if change.after.is_none() {
            output.removed.insert((*id).to_owned());
        } else if change.before.is_none() {
            output
                .edits
                .insert((*id).to_owned(), donor["importers"][*id].clone());
            assert!(
                !output.base.is_some_and(|m| m.contains_key(*id)),
                "new importer was absent from the verified baseline"
            );
            added_ids.push(*id);
        }
    }
    let specifier_importers: HashSet<&str> =
        edits.specifiers.keys().map(|(id, _, _)| *id).collect();
    let forced_importers: HashSet<&str> = edits.forced.iter().map(|(id, _)| *id).collect();
    let mut retained = Map::new();
    let mut adopted = Map::new();
    let mut unchanged = HashSet::new();
    let all_ids: Vec<String> = output
        .base
        .into_iter()
        .flatten()
        .map(|(k, _)| k.as_str())
        .filter(|id| !output.removed.contains(*id))
        .chain(added_ids)
        .map(str::to_owned)
        .collect();
    for id in all_ids {
        let workspace_root = configured
            .map(|p| &p.roots)
            .is_some_and(|roots| roots.contains_key(&id));
        let old = base.get("importers").and_then(|v| v.get(&id));
        let new = donor.get("importers").and_then(|v| v.get(&id));
        let fast_retain = !edits.changed.contains_key(id.as_str())
            && !workspace_root
            && !affected.contains(&id)
            && !edits.metadata_importers.contains(id.as_str())
            && !specifier_importers.contains(id.as_str())
            && !forced_importers.contains(id.as_str())
            && !installed_peers.contains_key(id.as_str());
        if fast_retain
            && old.is_some_and(Value::is_object)
            && forward
                .get(&id)
                .is_none_or(|targets| targets.iter().all(|t| !affected.contains(t)))
        {
            unchanged.insert(id);
            continue;
        }
        let mut old_edges = Map::new();
        let mut new_edges = Map::new();
        let mut merged = if edits.metadata_importers.contains(id.as_str()) {
            new.expect("manifest-checked candidate").clone()
        } else {
            output.get(&id).expect("existing importer").clone()
        };
        for group in schema::DEPENDENCY_GROUPS {
            let old_deps = old.and_then(|v| v.get(group)).and_then(Value::as_object);
            let new_deps = new.and_then(|v| v.get(group)).and_then(Value::as_object);
            let names: BTreeSet<_> = old_deps
                .into_iter()
                .chain(
                    new_deps.filter(|_| edits.changed.contains_key(id.as_str()) || workspace_root),
                )
                .flat_map(|v| v.keys())
                .collect();
            let mut merged_deps = Map::new();
            let mut keep = Map::new();
            let mut take = Map::new();
            for name in names {
                let retained_specifier = edits.specifiers.get(&(id.as_str(), group, name.as_str()));
                let previous = retained_specifier
                    .map(|(old, _)| *old)
                    .or_else(|| old_deps.and_then(|v| v.get(name)));
                let next = new_deps.and_then(|v| v.get(name));
                let declared = edits.changed.contains_key(id.as_str())
                    && previous.and_then(|v| v.get("specifier"))
                        != next.and_then(|v| v.get("specifier"));
                let local = [
                    previous.map(|v| (graphs[0], v)),
                    next.map(|v| (graphs[1], v)),
                ]
                .into_iter()
                .flatten()
                .filter_map(|(doc, dep)| doc.target(&id, name, dep))
                .any(|target| affected.contains(&target));
                let local_snapshot = affected.contains(&id)
                    && [(base, previous, &local_base), (donor, next, &local_donor)]
                        .into_iter()
                        .any(|(doc, dep, keys)| {
                            dep.and_then(|v| v.get("version"))
                                .and_then(Value::as_str)
                                .is_some_and(|r| {
                                    keys.contains(&graph::snapshot_key(
                                        name,
                                        r,
                                        graph::section(doc, "snapshots"),
                                    ))
                                })
                        });
                let dependency_metadata = edits.changed.get(id.as_str()).is_some_and(|change| {
                    ["dependenciesMeta", "peerDependenciesMeta"]
                        .iter()
                        .any(|field| {
                            get(change.before, field).and_then(|v| v.get(name))
                                != get(change.after, field).and_then(|v| v.get(name))
                        })
                });
                let installed_peer = previous != next
                    && installed_peers
                        .get(id.as_str())
                        .is_some_and(|peers| peers.contains(name.as_str()));
                let workspace_choice = edits.forced.contains(&(id.as_str(), name.as_str()));
                let use_candidate = workspace_choice
                    || (declared && retained_specifier.is_none())
                    || dependency_metadata
                    || local
                    || local_snapshot
                    || installed_peer;
                if use_candidate
                    && !workspace_choice
                    && !edits.changed.contains_key(id.as_str())
                    && previous.and_then(|v| v.get("specifier"))
                        != next.and_then(|v| v.get("specifier"))
                {
                    return Err(manifest::mismatch(
                        &id,
                        "candidate",
                        format!("affected dependency {name} changed without a manifest change"),
                    ));
                }
                if let Some(dep) = if use_candidate { next } else { previous } {
                    let mut entry = dep.clone();
                    // pnpm writes both `link:` and `link:.` for the importer
                    // itself. Adopting other edits can preserve its prior pin.
                    if use_candidate
                        && let Some(prior) = previous.and_then(|p| p["version"].as_str())
                        && let Some(pin) = dep["version"].as_str()
                        && pin != prior
                        && crate::model::workspace_links::same_link_pin(prior, pin)
                    {
                        entry["version"] = prior.into();
                    }
                    if !use_candidate && let Some(&(_, specifier)) = retained_specifier {
                        entry["specifier"] = Value::from(specifier);
                    }
                    merged_deps.insert(name.clone(), entry);
                    if use_candidate {
                        take.insert(name.clone(), dep.clone());
                    } else {
                        keep.insert(name.clone(), dep.clone());
                    }
                }
            }
            if merged_deps.is_empty() {
                merged.as_object_mut().unwrap().remove(group);
            } else {
                merged[group] = Value::Object(merged_deps);
            }
            if !keep.is_empty() {
                old_edges.insert(group.into(), Value::Object(keep));
            }
            if !take.is_empty() {
                new_edges.insert(group.into(), Value::Object(take));
            }
        }
        output.edits.insert(id.clone(), merged);
        if !old_edges.is_empty() {
            retained.insert(id.clone(), Value::Object(old_edges));
        }
        if !new_edges.is_empty() {
            adopted.insert(id, Value::Object(new_edges));
        }
    }
    Ok(SelectedEdges {
        output,
        retained,
        adopted,
        unchanged,
        local_base,
        local_donor,
    })
}

pub(super) fn converge_manifests(
    (original, baseline): (&Lockfile, Lockfile),
    [candidate, recorded_candidate]: [&Lockfile; 2],
    inputs: ChangeSet<'_>,
    options: ConvergeOptions<'_>,
    configured: Option<&projection::Projection>,
    checked_baseline: Option<&crate::lockfile::CheckedProjectLockfile<'_, '_>>,
    (native_evidence, reselect): (&mut Option<super::NativeEvidence>, &mut bool),
) -> Result<Lockfile, projection::ProjectionError> {
    let result = assemble(
        (original, baseline),
        [candidate, recorded_candidate],
        inputs,
        options,
        configured,
        checked_baseline,
        (native_evidence, reselect),
        None,
    );
    let mut trial_reselect = false;
    if configured.is_none()
        && let Err(projection::ProjectionError::Input(LockfileError::Conflicts(conflicts))) =
            &result
        && let Some(trial) =
            crate::resolve::ordinary::optional_scope::OptionalParents::from_conflicts(
                [original, candidate],
                conflicts,
            )
        && let Ok(output) = assemble(
            (original, original.clone()),
            [candidate, recorded_candidate],
            inputs,
            options,
            None,
            checked_baseline,
            (&mut None, &mut trial_reselect),
            Some(&trial),
        )
        && trial.accepts(
            [original, candidate, &output],
            options
                .configuration
                .is_none_or(|c| c.resolution.workspace_root_peers),
        )
    {
        *reselect |= trial_reselect;
        return Ok(output);
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn assemble(
    (original, baseline): (&Lockfile, Lockfile),
    [candidate, recorded_candidate]: [&Lockfile; 2],
    inputs: ChangeSet<'_>,
    options: ConvergeOptions<'_>,
    configured: Option<&projection::Projection>,
    checked_baseline: Option<&crate::lockfile::CheckedProjectLockfile<'_, '_>>,
    (native_evidence, reselect): (&mut Option<super::NativeEvidence>, &mut bool),
    optional: Option<&crate::resolve::ordinary::optional_scope::OptionalParents>,
) -> Result<Lockfile, projection::ProjectionError> {
    let default_config = crate::WorkspaceConfig::default();
    let config = options.configuration.unwrap_or(&default_config);
    let base = baseline.project().ok_or_else(|| {
        LockfileError::InvalidDocument("missing baseline project document".into())
    })?;
    let donor = candidate.project().ok_or_else(|| {
        LockfileError::InvalidDocument("missing candidate project document".into())
    })?;
    let baseline_rules = manifest::Overrides::new(
        original.project().expect("baseline project"),
        options.baseline_configuration.unwrap_or(config),
    );
    let candidate_rules = manifest::Overrides::new(donor, config);
    let (output, retained, adopted, unchanged, local_base, local_donor, generated) = {
        let edits = manifest_edits(
            [base, donor],
            [&baseline_rules, &candidate_rules],
            inputs,
            configured,
            options.baseline_configuration,
        )?;
        if configured.is_none() {
            // A no-op rule projection has already checked the original
            // baseline under the same policy. Reuse the borrowed proof rather
            // than scanning every record again.
            if !checked_baseline.is_some_and(|checked| {
                std::ptr::eq(checked.lockfile(), original)
                    && std::ptr::eq(checked.project().document(), base)
                    && checked.project().configuration() == options.configuration
            }) {
                baseline.validate_with_config(options.configuration)?;
            }
            if edits.changed.is_empty() {
                return Ok(baseline);
            }
        }
        if edits.only_specifiers {
            let edits: Vec<_> = edits
                .specifiers
                .into_iter()
                .filter(|(_, (old, spec))| old["specifier"].as_str() != Some(spec))
                .map(|((id, group, name), (_, spec))| {
                    ((id.to_owned(), group, name.to_owned()), Value::from(spec))
                })
                .collect();
            if edits.is_empty() && configured.is_none() {
                return Ok(baseline);
            }
            let mut result = baseline;
            let project = result
                .document_mut(crate::DocumentKind::Project)
                .expect("project checked");
            for ((id, group, name), specifier) in edits {
                project["importers"][id][group][name]["specifier"] = specifier;
            }
            if configured.is_some() {
                graph::prune_scoped(
                    project,
                    crate::DocumentKind::Project,
                    original.project().unwrap(),
                    options.configuration,
                )?;
            }
            return Ok(result);
        }

        let base_graph = LocalGraph::new(base);
        let donor_graph = LocalGraph::new(donor);
        let graphs = [&base_graph, &donor_graph];
        let locals = local_changes(graphs, &edits, &candidate_rules)?;
        let mut selected = select_edges(graphs, &edits, locals, configured)?;
        selected.keep_required_providers(candidate, config, configured.map(|_| base))?;
        let SelectedEdges {
            mut output,
            mut retained,
            mut adopted,
            mut unchanged,
            mut local_base,
            mut local_donor,
        } = selected;
        let generated = root_providers::bind(
            [&baseline, candidate],
            &mut output,
            &mut retained,
            &mut adopted,
            &mut unchanged,
            [options.baseline_configuration, options.configuration],
        )?;
        if let Some(p) = configured {
            local_base.extend(p.unprojected.iter().cloned());
            local_donor.extend(p.unprojected.iter().cloned());
        }
        (
            (output.edits, output.removed),
            retained,
            adopted,
            unchanged,
            local_base,
            local_donor,
            generated,
        )
    };
    let result = retained_graph::from_edges(
        (baseline, candidate),
        [original, recorded_candidate],
        output,
        [&Value::Object(retained), &Value::Object(adopted)],
        &unchanged,
        options,
        inputs,
        [&local_base, &local_donor],
        optional,
        generated,
        (configured.is_none().then_some(native_evidence), reselect),
    )?;
    Ok(result)
}

/// A linked workspace can obtain its auto-installed peer from a consumer.
/// An intermediate consumer's own pin shadows providers further up the path.
fn supplied_by_consumer<'a>(
    id: &'a str,
    name: &str,
    sources: &BTreeSet<&str>,
    consumers: &'a HashMap<String, Vec<String>>,
    candidate: &Value,
) -> bool {
    let mut pending = vec![id];
    let mut seen = BTreeSet::new();
    while let Some(path) = pending.pop() {
        if sources.contains(path) {
            return true;
        }
        if seen.insert(path) && (path == id || importer_dependency(candidate, path, name).is_none())
        {
            pending.extend(
                consumers
                    .get(path)
                    .into_iter()
                    .flatten()
                    .map(String::as_str),
            );
        }
    }
    false
}

/// A directory package can change its dependencies without changing its locator.
fn affected_snapshots(graph: &LocalGraph<'_>, locals: &BTreeSet<String>) -> BTreeSet<String> {
    if graph.local_packages.is_empty() || locals.is_empty() {
        return BTreeSet::new();
    }
    affected_by(graph.document, |key| {
        graph
            .local_packages
            .get(pin::package_key(key))
            .is_some_and(|id| locals.contains(id))
    })
}
