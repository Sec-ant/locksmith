//! Keep an explicitly changed direct dependency and an independently reachable ordinary
//! reader on their witnessed native instance. Only an effective override or a verified
//! publication can authorize a changed ordinary range.
use super::{ExposedDependency, KnownDependencyRole, PublicationProjectionCache, instance};
use crate::{
    DocumentKind, Lockfile, LockfileError, Value, WorkspaceConfig,
    model::{catalog, graph, manifest::Overrides, patch, pin, schema},
    resolve::locked_subtree::immutable_subtree,
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[derive(Clone, Copy)]
pub(crate) struct SourceContext<'a> {
    pub(crate) configurations: [&'a WorkspaceConfig; 2],
    pub(crate) registry: Option<&'a crate::RegistryMetadata>,
    pub(crate) patches: Option<&'a BTreeMap<String, String>>,
    pub(crate) no_orphans: bool,
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct RootChoice<'a> {
    prior: &'a str,
    installed: &'a str,
    group: &'static str,
}
type Upgrades<'a> = HashMap<&'a str, HashMap<&'a str, RootChoice<'a>>>;
type Writes = BTreeMap<String, Value>;

enum Selector {
    Checked(String),
    Missing,
    Denied,
}

struct MissingEdge {
    reader: String,
    native_reader: String,
    group: String,
    alias: String,
    installed_target: String,
    roots: BTreeMap<String, &'static str>,
}

/// These missing selectors are from a complete candidate that would remove a
/// shared-instance split without creating another one. An optional recovery
/// must account for every such reader, including secondary component members.
pub(crate) struct MissingDeclaration {
    edges: Vec<MissingEdge>,
    permits_native: bool,
}

impl MissingDeclaration {
    pub(crate) fn permits_native_recovery(&self) -> bool {
        self.permits_native
    }

    pub(crate) fn approved_in(&self, native: &Lockfile, previous: &Lockfile) -> bool {
        let source = native.project().expect("installed project");
        let mut seen = HashSet::new();
        let mut previous_readers = Readers::new(previous);
        self.edges.iter().all(|edge| {
            let release = pin::package_key(&edge.native_reader);
            let Some(reader) = previous_readers.unique.get(release).copied().flatten() else {
                return false;
            };
            let doc = previous_readers.doc;
            if reader != edge.native_reader
                || !native.same_project_peers(previous, reader)
                || !graph::same_package(&source["packages"][release], &doc["packages"][release])
                || doc["snapshots"][reader][&edge.group][&edge.alias]
                    .as_str()
                    .and_then(|raw| instance(doc, &edge.alias, raw))
                    != Some(edge.installed_target.as_str())
            {
                return false;
            }
            let scopes = previous_readers.scopes(reader);
            scopes.len() == edge.roots.len()
                && edge.roots.iter().all(|(id, group)| {
                    let entry = &doc["importers"][id][*group][&edge.alias];
                    scopes.contains(id.as_str())
                        && entry == &source["importers"][id][*group][&edge.alias]
                        && entry["version"]
                            .as_str()
                            .and_then(|raw| instance(doc, &edge.alias, raw))
                            == Some(edge.installed_target.as_str())
                })
                && immutable_subtree(native, previous, edge.installed_target.as_str(), &mut seen)
        })
    }

    pub(crate) fn into_error(
        self,
        registry: Option<&crate::RegistryMetadata>,
        config: &WorkspaceConfig,
    ) -> LockfileError {
        let edge = self.edges.first().expect("missing reader");
        let importer = edge.roots.keys().cloned().collect::<Vec<_>>().join(", ");
        let release = pin::package_key(&edge.native_reader);
        let lookup = (!registry.is_some_and(|r| r.manifest_unavailable(release)))
            .then(|| crate::RegistryRequest::manifest(release))
            .flatten();
        crate::resolve::published::need_publication(
            &["snapshots", &edge.reader, &edge.group, &edge.alias],
            lookup,
            config,
            registry,
            format!(
                "importer {importer} and reader {} shared {} in both source locks; its published ordinary selector is needed to preserve the instance",
                edge.reader, edge.alias
            ),
        )
    }
}

pub(crate) enum Decision {
    Unchanged,
    Restore(Lockfile),
    Missing(MissingDeclaration),
}

struct Proposal<'a> {
    records: Writes,
    native_root: Option<&'a str>,
}

fn named(doc: &Value, key: &str, name: &str) -> bool {
    let release = pin::package_key(key);
    pin::package_parts(release).is_some_and(|(actual, _)| actual == name)
        && crate::RegistryRequest::manifest(release).is_some()
        && doc["packages"][release]["resolution"]["integrity"].is_string()
        && patch::hash_in_key(key).is_none()
}
fn upgrades<'a>(
    docs: [&'a Value; 3],
    before: &WorkspaceConfig,
    config: &WorkspaceConfig,
) -> Upgrades<'a> {
    let mut changes = Upgrades::new();
    for (id, importer) in graph::section(docs[2], "importers").into_iter().flatten() {
        for group in schema::DEPENDENCY_GROUPS {
            for (name, selected) in graph::section(importer, group).into_iter().flatten() {
                let baseline_record = &docs[0]["importers"][id][group][name];
                let installed_record = &docs[1]["importers"][id][group][name];
                if installed_record != selected
                    || baseline_record.get("version") == installed_record.get("version")
                {
                    continue;
                }
                let Some((old_pin, new_pin)) = baseline_record["version"]
                    .as_str()
                    .zip(installed_record["version"].as_str())
                else {
                    continue;
                };
                let Some(spec) = installed_record["specifier"].as_str() else {
                    continue;
                };
                let Some((prior, installed)) =
                    instance(docs[0], name, old_pin).zip(instance(docs[1], name, new_pin))
                else {
                    continue;
                };
                if pin::package_key(prior) == pin::package_key(installed)
                    || !named(docs[0], prior, name)
                    || !named(docs[1], installed, name)
                    || instance(docs[2], name, new_pin) != Some(installed)
                    || !baseline_record["specifier"].as_str().is_some_and(|s| {
                        catalog::accepts_pin_from(name, s, old_pin, docs[0], docs[0], before)
                    })
                    || !catalog::accepts_pin_from(name, spec, new_pin, docs[1], docs[1], config)
                    || catalog::accepts_pin_from(name, spec, old_pin, docs[1], docs[0], config)
                    || baseline_record["specifier"] == installed_record["specifier"]
                        && schema::catalog_name(spec).is_none()
                {
                    continue;
                }
                changes.entry(name).or_default().insert(
                    id,
                    RootChoice {
                        prior,
                        installed,
                        group,
                    },
                );
            }
        }
    }
    changes
}

struct Readers<'a> {
    doc: &'a Value,
    unique: HashMap<&'a str, Option<&'a str>>,
    owners: graph::SourceOwnership<'a>,
    scopes: HashMap<&'a str, BTreeSet<&'a str>>,
}
impl<'a> Readers<'a> {
    fn new(lock: &'a Lockfile) -> Self {
        let doc = lock.project().expect("checked project");
        let mut unique = HashMap::new();
        for key in graph::section(doc, "snapshots")
            .into_iter()
            .flat_map(|entries| entries.keys())
        {
            unique
                .entry(pin::package_key(key))
                .and_modify(|v| *v = None)
                .or_insert(Some(key.as_str()));
        }
        Self {
            doc,
            unique,
            owners: graph::SourceOwnership::with_selections(
                doc,
                lock.peer_selections(DocumentKind::Project),
            ),
            scopes: HashMap::new(),
        }
    }
    fn scopes(&mut self, key: &'a str) -> &BTreeSet<&'a str> {
        self.scopes.entry(key).or_insert_with(|| {
            let mut ids = BTreeSet::new();
            self.owners.visit(&BTreeSet::from([key]), |_, id| {
                ids.insert(id);
            });
            ids
        })
    }
}

struct Evidence<'a, 'c> {
    sources: [Readers<'a>; 3],
    locks: [&'a Lockfile; 3],
    roots: Upgrades<'a>,
    patches: [patch::ManifestNeutralPatches; 2],
    declarations: PublicationProjectionCache,
    registry: Option<&'c crate::RegistryMetadata>,
    config: &'c WorkspaceConfig,
    rules: [Overrides<'a>; 2],
    policy: crate::model::config::ResolutionCompatibility<'a>,
    final_check: bool,
    pending: BTreeMap<(String, String, String), MissingEdge>,
    incompatible: bool,
    baseline_subtrees: HashSet<&'a str>,
}
impl<'a> Evidence<'a, '_> {
    /// Each source must identify a single reader instance with this release and patch.
    fn reader_instances(&self, key: &'a str) -> Option<[&'a str; 3]> {
        let release = pin::package_key(key);
        let [Some(baseline_key), Some(native_key), Some(output_key)] = self
            .sources
            .each_ref()
            .map(|s| s.unique.get(release).copied().flatten())
        else {
            return None;
        };
        let [base, native, output] = self.sources.each_ref().map(|s| s.doc);
        (output_key == key
            && self.policy.unchanged(release)
            && (output_key == baseline_key || output_key == native_key)
            && base["packages"][release]["resolution"]["integrity"].is_string()
            && crate::RegistryRequest::manifest(release).is_some()
            && [1, 2].into_iter().all(|i| {
                graph::same_package(
                    &base["packages"][release],
                    &self.sources[i].doc["packages"][release],
                )
            })
            && patch::hash_in_key(baseline_key) == patch::hash_in_key(native_key)
            && self.patches[0].publication_key(baseline_key).is_some()
            && self.patches[1].publication_key(native_key).is_some()
            && !(native["packages"][release]["resolution"]
                .get("type")
                .is_some()
                || output["packages"][release]["resolution"]
                    .get("type")
                    .is_some()))
        .then_some([baseline_key, native_key, output_key])
    }
    fn witnessed_edge(
        &mut self,
        keys: [&'a str; 3],
        group: &str,
        name: &str,
        shared_with_prior_root: bool,
    ) -> Result<bool, LockfileError> {
        let Some(anchors) = self.roots.get(name) else {
            return Ok(false);
        };
        let [baseline, installed, output] = self.sources.each_ref().map(|s| s.doc);
        let [
            Some(baseline_target),
            Some(native_target),
            Some(selected_target),
        ] = [0, 1, 2].map(|i| {
            let d = self.sources[i].doc;
            instance(d, name, d["snapshots"][keys[i]][group][name].as_str()?)
        })
        else {
            return Ok(false);
        };
        if baseline_target == native_target
            || selected_target != baseline_target
            || !named(baseline, baseline_target, name)
            || !named(installed, native_target, name)
            || [0, 1, 2].into_iter().any(|i| {
                let d = self.sources[i].doc;
                let record = &d["snapshots"][keys[i]];
                graph::declares_peer(d, &d["packages"][pin::package_key(keys[i])], name)
                    || self.locks[i]
                        .project_peer_selection(keys[i])
                        .is_some_and(|choice| choice.contains_key(name))
                    || graph::transitive(record).any(|p| p == name)
            })
        {
            return Ok(false);
        }
        let Some((owner, version)) = pin::package_parts(pin::package_key(keys[2])) else {
            return Ok(false);
        };
        if !self.rules[1].same_applicable_rules(&self.rules[0], name, owner, version) {
            return Ok(false);
        }
        let scopes = self.sources[2].scopes(keys[2]).clone();
        if scopes.is_empty()
            || self.sources[0].scopes(keys[0]) != &scopes
            || self.sources[1].scopes(keys[1]) != &scopes
            || !scopes.iter().all(|id| {
                anchors.get(id).is_some_and(|choice| {
                    choice.installed == native_target
                        && (!shared_with_prior_root || choice.prior == baseline_target)
                })
            })
        {
            return Ok(false);
        }
        if !super::super::platform::accepts((output, selected_target), (installed, native_target)) {
            return Ok(false);
        }
        let selected = installed["snapshots"][keys[1]][group][name]
            .as_str()
            .expect("checked ordinary reference");
        match self.ordinary_selector(keys[1], owner, version, group, name)? {
            Selector::Checked(selector)
                if catalog::accepts_pin_from(
                    name,
                    &selector,
                    selected,
                    installed,
                    installed,
                    self.config,
                ) =>
            {
                Ok(true)
            }
            Selector::Missing if self.final_check => {
                self.pending
                    .entry((keys[2].to_owned(), group.to_owned(), name.to_owned()))
                    .or_insert_with(|| MissingEdge {
                        reader: keys[2].into(),
                        native_reader: keys[1].into(),
                        group: group.into(),
                        alias: name.into(),
                        installed_target: native_target.into(),
                        roots: scopes
                            .iter()
                            .map(|&id| (id.to_owned(), self.roots[name][id].group))
                            .collect(),
                    });
                Ok(true)
            }
            Selector::Missing => Ok(false),
            Selector::Checked(_) | Selector::Denied => {
                self.incompatible = true;
                Ok(false)
            }
        }
    }

    fn ordinary_selector(
        &mut self,
        instance: &str,
        parent: &str,
        version: &str,
        group: &str,
        alias: &str,
    ) -> Result<Selector, LockfileError> {
        let rules = &self.rules[1];
        if self.config.overrides.is_some()
            && crate::model::manifest::OverrideTarget::all_unconditional(
                &rules.relevant(alias, parent, version),
            )
        {
            return Ok(rules
                .apply(
                    &serde_json::json!({"name":parent,"version":version}),
                    ".",
                    alias,
                    "*",
                    Some(group),
                )?
                .map(|s| Selector::Checked(s.into_owned()))
                .unwrap_or(Selector::Denied));
        }
        let Some(registry) = self
            .registry
            .filter(|r| !r.manifest_unavailable(pin::package_key(instance)))
        else {
            return Ok(Selector::Missing);
        };
        let publication = self.declarations.dependency(
            (Some(registry), self.config, rules),
            &self.sources[1].doc["packages"][pin::package_key(instance)],
            instance,
            alias,
            "a published ordinary declaration is needed to keep the reader on its upgraded root",
        );
        match publication {
            Ok(decl) => match decl.role {
                KnownDependencyRole::Present(ExposedDependency::Ordinary {
                    group: recorded,
                    specifier,
                    ..
                }) if recorded == group => Ok(Selector::Checked(specifier)),
                _ => Ok(Selector::Denied),
            },
            Err(
                error @ LockfileError::ResolutionRequired {
                    request: Some(_), ..
                },
            ) => Err(error),
            Err(_) => Ok(Selector::Denied),
        }
    }
    fn component(&mut self, keys: [&'a str; 3]) -> Result<Option<Proposal<'a>>, LockfileError> {
        let [_, installed, output] = self.sources.each_ref().map(|s| s.doc);
        let [baseline_key, native_key, selected_key] = keys;
        let mut writes = Writes::new();
        if baseline_key != native_key {
            // A selected baseline reader with another peer context keeps its own
            // siblings. Only an ordinary leaf can be taken from the other context.
            if selected_key != baseline_key
                || !immutable_subtree(
                    self.locks[0],
                    self.locks[2],
                    baseline_key,
                    &mut self.baseline_subtrees,
                )
            {
                return Ok(None);
            }
            let mut next = output["snapshots"][selected_key].clone();
            for (group, name, raw) in graph::dep_edges(&output["snapshots"][selected_key]) {
                if !self.witnessed_edge(keys, group, name, true)? {
                    continue;
                }
                let before =
                    instance(output, name, raw.as_str().expect("validated reference")).unwrap();
                let native_ref = &installed["snapshots"][native_key][group][name];
                let replacement = instance(installed, name, native_ref.as_str().unwrap()).unwrap();
                if [(output, before), (installed, replacement)]
                    .into_iter()
                    .any(|(d, k)| {
                        k != pin::package_key(k)
                            || graph::dep_edges(&d["snapshots"][k]).next().is_some()
                            || graph::direct_peer_names(d, &d["packages"][k], &d["snapshots"][k])
                                .next()
                                .is_some()
                    })
                {
                    continue;
                }
                if super::local_peer_names(output, &output["snapshots"][selected_key])
                    .contains(name.as_str())
                    || super::local_peer_names(installed, &installed["snapshots"][native_key])
                        .contains(name.as_str())
                {
                    continue;
                }
                next[group][name] = native_ref.clone();
            }
            if next != output["snapshots"][selected_key] {
                writes.insert(selected_key.to_owned(), next);
            }
            return Ok((!writes.is_empty()).then_some(Proposal {
                records: writes,
                native_root: None,
            }));
        }
        let roots = std::collections::BTreeSet::from([native_key.to_owned()]);
        let (closure, _) =
            graph::closure_refs_from_edges(installed, &serde_json::json!({}), None, &roots)?;
        for entry in closure {
            let key = entry.into_str();
            let new = &installed["snapshots"][key];
            let release = pin::package_key(key);
            let Some(old) = output["snapshots"].get(key) else {
                // The installed reader references a record the current result
                // already removed. The parent rewrite restores it from the
                // checked installation; only reject a conflicting package.
                if !installed["packages"][release]["resolution"]["integrity"].is_string()
                    || output["packages"]
                        .get(release)
                        .is_some_and(|p| !graph::same_package(p, &installed["packages"][release]))
                {
                    return Ok(None);
                }
                continue;
            };
            if !output["packages"][release]["resolution"]["integrity"].is_string()
                || !graph::same_package(
                    &output["packages"][release],
                    &installed["packages"][release],
                )
                || !self.locks[1].same_project_peers(self.locks[2], key)
            {
                return Ok(None);
            }
            if graph::same_snapshot(old, new) {
                continue;
            }
            if self.sources[0].doc["snapshots"].get(key).is_none() {
                // A newly selected release has no baseline instance to compare.
                // It belongs to the installed closure; use its checked body and
                // let restore_written_subtrees supply any missing descendants.
                if !output["packages"][release]["resolution"]["integrity"].is_string()
                    || !graph::same_package(
                        &output["packages"][release],
                        &installed["packages"][release],
                    )
                    || !self.locks[1].same_project_peers(self.locks[2], key)
                {
                    return Ok(None);
                }
                writes.insert(key.to_owned(), new.clone());
                continue;
            }
            if self.reader_instances(key) != Some([key; 3])
                || !self.locks[0].same_project_peers(self.locks[2], key)
            {
                return Ok(None);
            }
            let mut diff = Vec::new();
            if !graph::matching_snapshot_edges(new, old, |group, name, native_ref, before| {
                if native_ref != before {
                    diff.push((group, name));
                }
                true
            }) {
                return Ok(None);
            }
            let mut next = old.clone();
            for (group, name) in diff {
                if !self.witnessed_edge([key; 3], group, name, false)? {
                    return Ok(None);
                }
                next[group][name] = new[group][name].clone();
            }
            writes.insert(key.to_owned(), next);
        }
        Ok((!writes.is_empty()).then_some(Proposal {
            records: writes,
            native_root: Some(native_key),
        }))
    }
}

/// The proposed snapshot bodies reference the installed subtree. Restore any
/// missing ordinary descendants from the checked installation so the final
/// immutability check can compare complete subtrees rather than dangling keys.
fn restore_written_subtrees(installed: &Value, doc: &mut Value, writes: &Writes) {
    let mut pending = Vec::new();
    for body in writes.values() {
        for (_group, name, value) in graph::dep_edges(body) {
            if let Some(target) = value
                .as_str()
                .and_then(|raw| instance(installed, name, raw))
            {
                pending.push(target.to_owned());
            }
        }
    }
    let mut seen = HashSet::new();
    while let Some(key) = pending.pop() {
        if !seen.insert(key.clone()) {
            continue;
        }
        let Some(body) = installed["snapshots"].get(&key) else {
            continue;
        };
        let release = pin::package_key(&key);
        let Some(package) = installed["packages"].get(release) else {
            continue;
        };
        if !package["resolution"]["integrity"].is_string() {
            continue;
        }
        if let Some(existing) = doc["packages"].get(release)
            && !graph::same_package(existing, package)
        {
            continue;
        }
        if let Some(existing) = doc["snapshots"].get(&key)
            && !graph::same_snapshot(existing, body)
        {
            continue;
        }
        if doc["snapshots"].get(&key).is_none() {
            doc["snapshots"][&key] = body.clone();
        }
        if doc["packages"].get(release).is_none() {
            doc["packages"][release] = package.clone();
        }
        for (_group, name, value) in graph::dep_edges(body) {
            if let Some(target) = value
                .as_str()
                .and_then(|raw| instance(installed, name, raw))
            {
                pending.push(target.to_owned());
            }
        }
    }
}

pub(crate) fn preserve(
    locks: [&Lockfile; 2],
    result: &mut Lockfile,
    sources: SourceContext<'_>,
) -> Result<(), LockfileError> {
    if let Decision::Restore(next) = assess(locks, result, sources, false)? {
        *result = next;
    }
    Ok(())
}

/// Inspect the fully selected lock, after all native and peer recoveries have run.
pub(crate) fn final_choice(
    locks: [&Lockfile; 2],
    result: &Lockfile,
    sources: SourceContext<'_>,
) -> Result<Decision, LockfileError> {
    assess(locks, result, sources, true)
}

fn assess(
    locks: [&Lockfile; 2],
    result: &Lockfile,
    sources: SourceContext<'_>,
    final_check: bool,
) -> Result<Decision, LockfileError> {
    let [before, config] = sources.configurations;
    let [baseline, installed] = locks;
    let docs = [baseline, installed, result].map(|lock| lock.project().expect("assembled project"));
    if !final_check && sources.registry.is_none() && config.overrides.is_none() {
        return Ok(Decision::Unchanged);
    }
    if std::ptr::eq(docs[1], docs[2])
        || sources
            .configurations
            .into_iter()
            .zip(docs)
            .any(|(cfg, doc)| {
                (cfg.resolution.has_pnpmfile() || doc.get("pnpmfileChecksum").is_some())
                    && !cfg.has_identity_pnpmfile(doc.get("pnpmfileChecksum"))
            })
    {
        return Ok(Decision::Unchanged);
    }
    let mut roots = upgrades(docs, before, config);
    if !final_check && sources.registry.is_none() {
        let aliases: HashSet<_> = config
            .overrides
            .iter()
            .flatten()
            .map(|(selector, _)| crate::model::manifest::override_selector(selector).1)
            .collect();
        roots.retain(|name, _| aliases.contains(name));
    }
    if roots.is_empty() {
        return Ok(Decision::Unchanged);
    }
    let potential: Vec<_> = graph::section(docs[2], "snapshots")
        .into_iter()
        .flatten()
        .filter(|(_, row)| {
            graph::dep_edges(row).any(|(_, name, raw)| {
                roots.get(name.as_str()).is_some_and(|choices| {
                    choices.values().any(|choice| {
                        instance(docs[2], name, raw.as_str().unwrap()) == Some(choice.prior)
                    })
                })
            })
        })
        .map(|(key, _)| key.as_str())
        .collect();
    if potential.is_empty() {
        return Ok(Decision::Unchanged);
    }
    let mut evidence = Evidence {
        sources: [baseline, installed, result].map(Readers::new),
        locks: [baseline, installed, result],
        roots,
        patches: [
            patch::ManifestNeutralPatches::from_recorded(before, sources.patches, docs[0]),
            patch::ManifestNeutralPatches::from_recorded(config, sources.patches, docs[1]),
        ],
        declarations: PublicationProjectionCache::with_patches(
            patch::ManifestNeutralPatches::from_recorded(config, sources.patches, docs[1]),
        ),
        registry: sources.registry,
        config,
        rules: [
            Overrides::new(docs[0], before),
            Overrides::new(docs[1], config),
        ],
        policy: crate::model::config::ResolutionCompatibility::for_documents(
            before, config, docs[0], docs[1],
        ),
        final_check,
        pending: BTreeMap::new(),
        incompatible: false,
        baseline_subtrees: HashSet::new(),
    };
    let mut writes = Writes::new();
    let mut whole = Vec::new();
    for key in potential {
        let Some(keys) = evidence.reader_instances(key) else {
            continue;
        };
        let mut anchored = false;
        for (g, n, _) in graph::dep_edges(&docs[2]["snapshots"][key]) {
            if evidence.witnessed_edge(keys, g, n, true)? {
                anchored = true;
                break;
            }
        }
        if anchored && let Some(proposal) = evidence.component(keys)? {
            if let Some(root) = proposal.native_root {
                whole.push(root);
            }
            writes.extend(proposal.records);
        }
    }
    if writes.is_empty() {
        return Ok(Decision::Unchanged);
    }
    let missing: Vec<_> = evidence
        .pending
        .into_values()
        .filter(|edge| {
            writes.get(&edge.reader).is_some_and(|body| {
                body[&edge.group][&edge.alias]
                    != docs[2]["snapshots"][&edge.reader][&edge.group][&edge.alias]
            })
        })
        .collect();
    let mut next = result.clone();
    let doc = next.document_mut(DocumentKind::Project).unwrap();
    restore_written_subtrees(docs[1], doc, &writes);
    for (k, v) in writes {
        doc["snapshots"][k] = v;
    }
    if sources.no_orphans {
        graph::prune_orphans(doc, DocumentKind::Project, Some(config))?;
    } else {
        graph::prune_scoped(doc, DocumentKind::Project, docs[0], Some(config))?;
    }
    let mut seen = HashSet::new();
    let whole_ok = whole
        .clone()
        .into_iter()
        .all(|k| immutable_subtree(installed, &next, k, &mut seen));
    let rel_ok = crate::resolve::SharedRootEdits::keeps_ordinary_relations([
        baseline, installed, result, &next,
    ]);
    if whole_ok && rel_ok {
        if !missing.is_empty() {
            return Ok(Decision::Missing(MissingDeclaration {
                edges: missing,
                permits_native: !evidence.incompatible,
            }));
        }
        return Ok(Decision::Restore(next));
    }
    Ok(Decision::Unchanged)
}
