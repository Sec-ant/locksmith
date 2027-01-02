//! Repair an existing lock without preferring an earlier branch's legal pins.
mod evidence;
mod fixed_links;
mod importer_pins;
mod peer_dependents;

use evidence::Evidence;

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

use crate::{
    DocumentKind, Lockfile, LockfileError, MergeContext, RegistryMetadata, Value, WorkspaceConfig,
    model::error::missing, model::graph, model::pin, resolve,
};

/// Final workspace inputs and optional evidence for missing records.
/// Parents are (lock, effective configuration) pairs. Their order does not
/// authorize replacing a valid pin in the current lock.
#[derive(Debug, Clone, Copy)]
pub struct RepairContext<'a, P = (&'a Lockfile, &'a WorkspaceConfig)> {
    /// Final manifests keyed by importer path, including the root at `.`.
    pub manifests: &'a BTreeMap<String, Value>,
    /// Effective configuration for the lock being repaired.
    pub configuration: &'a WorkspaceConfig,
    /// Patch contents keyed by declared workspace-relative path.
    pub patches: &'a BTreeMap<String, String>,
    /// Additional locked graphs and the effective configuration of each graph.
    pub parents: &'a [P],
    /// Optional published metadata supplied by the caller for missing resolutions.
    pub registry: Option<&'a RegistryMetadata>,
    /// Prune all `snapshots` and `packages` unreachable from workspace `importers`.
    pub no_orphans: bool,
}

impl<P> RepairContext<'_, P> {
    /// Use different parent evidence with the same workspace and registry inputs.
    #[must_use]
    pub fn with_parents<'p, Q>(&'p self, parents: &'p [Q]) -> RepairContext<'p, Q> {
        RepairContext {
            parents,
            configuration: self.configuration,
            manifests: self.manifests,
            patches: self.patches,
            registry: self.registry,
            no_orphans: self.no_orphans,
        }
    }
}

type Parent<'a> = (&'a Lockfile, &'a WorkspaceConfig);
type ParentSlots<'a> = RepairContext<'a, Option<Parent<'a>>>;

/// A parsed repair source that can be reused when more evidence becomes available.
#[derive(Debug, Clone)]
pub struct RepairInput {
    lock: Lockfile,
    rootless: bool,
    lockfile_dir: Option<std::path::PathBuf>,
}

/// Repair the supplied YAML against the final workspace. A healthy input is
/// returned byte-for-byte. Missing or ambiguous evidence produces an error.
/// Records outside the workspace dependency closure are preserved. Use
/// [`Lockfile::validate`] to check references in the entire output.
///
/// # Examples
/// ```
/// use std::collections::BTreeMap;
/// use locksmith::{RepairContext, Value, WorkspaceConfig, repair};
///
/// let mut manifests = BTreeMap::new();
/// manifests.insert(".".into(), Value::Object(Default::default()));
/// let configuration = WorkspaceConfig::default();
/// let context = RepairContext {
///     manifests: &manifests,
///     configuration: &configuration,
///     patches: &BTreeMap::new(),
///     parents: &[],
///     registry: None,
///     no_orphans: false,
/// };
/// let repaired = repair("lockfileVersion: '9.0'\nimporters:\n  .: {}\n", &context)?;
/// assert!(repaired.project().is_some());
/// # Ok::<(), locksmith::LockfileError>(())
/// ```
///
/// # Errors
/// Invalid YAML or an unsupported format fails during parsing. Incompatible settings,
/// missing resolutions or ambiguous repairs return [`LockfileError::ResolutionRequired`].
/// Graph and output errors are returned when the repair cannot be verified.
pub fn repair(text: &str, context: &RepairContext<'_>) -> Result<Lockfile, LockfileError> {
    RepairInput::parse_for_pnpm(text, context.configuration.pnpm_version.as_ref())?.apply(context)
}

impl std::str::FromStr for RepairInput {
    type Err = LockfileError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::parse(text)
    }
}

impl RepairInput {
    /// Read the pnpm version from the bootstrap document even if the following
    /// project document needs repair.
    #[must_use]
    pub fn recorded_pnpm_version(text: &str) -> Option<node_semver::Version> {
        Lockfile::bootstrap_document(text)?
            .0
            .recorded_pnpm_version()
    }

    /// Accept the same YAML and identical duplicate records as [`repair`].
    ///
    /// # Errors
    /// Malformed YAML, unsupported versions or conflicting duplicate records return an error.
    pub fn parse(text: &str) -> Result<Self, LockfileError> {
        Self::parse_for_pnpm(text, None)
    }

    /// Use the selected pnpm version when decoding compact input for repair.
    ///
    /// # Errors
    /// Returns the same errors as [`Self::parse`] under the specified runner.
    pub fn parse_for_pnpm(
        text: &str,
        version: Option<&node_semver::Version>,
    ) -> Result<Self, LockfileError> {
        Self::decode(text, None, version)
    }

    /// Use a reconciled lock to select an existing copy of a conflicting
    /// project snapshot. Each selected record must already appear in the input.
    ///
    /// # Errors
    /// Returns an error when the input cannot be parsed or a duplicated snapshot has no unambiguous match.
    pub fn parse_with_snapshot_reference(
        text: &str,
        reference: &Lockfile,
    ) -> Result<Self, LockfileError> {
        Self::decode(text, reference.project(), None)
    }

    fn decode(
        text: &str,
        reference: Option<&Value>,
        version: Option<&node_semver::Version>,
    ) -> Result<Self, LockfileError> {
        Lockfile::parse_for_repair(text, reference, version).map(|lock| Self {
            lock,
            rootless: false,
            lockfile_dir: None,
        })
    }

    /// Reconcile the source projects to select existing copies of conflicting snapshots.
    /// The repaired lock retains its own bootstrap document for validation by [`Self::apply`].
    ///
    /// # Errors
    /// Returns a reconciliation error or an error for invalid input or unmatched duplicate snapshots.
    pub fn parse_with_merge_witness(
        text: &str,
        locks: [&Lockfile; 3],
        context: &MergeContext<'_>,
    ) -> Result<Self, LockfileError> {
        let version = context.configuration.pnpm_version.as_ref();
        if !can_witness_parents(context.configuration)
            || !context
                .configurations
                .iter()
                .all(|source| compatible_hook_extensions(context.configuration, source))
        {
            return Self::parse_for_pnpm(text, version);
        }
        let witness = resolve::resolve_project(locks, None, context, Default::default())?;
        Self::decode(text, Some(witness.document()), version)
    }

    /// Supply the absolute lockfile directory for comparing local file overrides.
    /// The comparison is lexical and does not open the referenced files.
    #[must_use]
    pub fn with_lockfile_dir(mut self, directory: std::path::PathBuf) -> Self {
        self.lockfile_dir = Some(directory);
        self
    }

    /// Allow this repair to omit the root importer for a workspace known to have no root manifest.
    #[must_use]
    pub fn allow_rootless(mut self) -> Self {
        self.rootless = true;
        self
    }

    /// Check the source's bootstrap against the current workspace.
    ///
    /// # Errors
    /// Returns an error if the root manifest is missing or the bootstrap is invalid.
    pub fn validate_bootstrap(&self, context: &RepairContext<'_>) -> Result<(), LockfileError> {
        self.prepare_bootstrap(context).map(|_| ())
    }

    fn prepare_bootstrap<P>(
        &self,
        context: &RepairContext<'_, P>,
    ) -> Result<Option<Value>, LockfileError> {
        let lock = &self.lock;
        if !context
            .configuration
            .matches_config_dependencies(lock.environment())
        {
            return Err(missing(
                &["importers", ".", "configDependencies"],
                "bootstrap graph does not match the configuration dependencies",
            ));
        }
        let mut env_pruned = None;
        if let Some(env) = lock.environment() {
            let checked = if context.no_orphans {
                let mut env_doc = env.clone();
                if graph::prune_orphans(
                    &mut env_doc,
                    DocumentKind::Environment,
                    Some(context.configuration),
                )? {
                    env_pruned = Some(env_doc);
                }
                env_pruned.as_ref().unwrap_or(env)
            } else {
                env
            };
            graph::RawGraph::new(checked, DocumentKind::Environment)
                .check(Some(context.configuration))
                .map_err(LockfileError::InvalidGraph)?;
        }
        if let Some(root) = context.manifests.get(".") {
            lock.check_package_manager(root, Some(context.configuration))?;
        } else if !self.rootless {
            return Err(missing(
                &["importers", "."],
                "missing root package manifest",
            ));
        }
        Ok(env_pruned)
    }

    /// Repair the original source against this context.
    ///
    /// # Errors
    /// Returns the workspace, graph and resolution errors described by [`repair`].
    pub fn apply(&self, context: &RepairContext<'_>) -> Result<Lockfile, LockfileError> {
        self.apply_inner(context, false, None)
    }

    /// Repair the original source using caller-supplied effective manifests
    /// (for example after running a pnpmfile hook).
    ///
    /// # Errors
    /// Returns the workspace, graph and resolution errors described by [`repair`].
    pub fn apply_effective(&self, context: &RepairContext<'_>) -> Result<Lockfile, LockfileError> {
        self.apply_inner(context, true, None)
    }

    /// Repair effective manifests with explicit gaps in the ordered parent evidence.
    /// An unavailable base keeps its slot even when the other parent is usable.
    ///
    /// # Errors
    /// Returns the same workspace and resolution errors as [`Self::apply_effective`].
    pub fn apply_effective_with_parent_slots(
        &self,
        context: &ParentSlots<'_>,
    ) -> Result<Lockfile, LockfileError> {
        self.apply_inner(context, true, None)
    }

    /// Repair with ordered parent slots and effective linked package manifests.
    /// Return `None` from the reader only for an absent directory in a sparse checkout.
    ///
    /// # Errors
    /// Propagates reader errors and the errors of [`Self::apply_effective_with_parent_slots`].
    pub fn apply_with_linked_manifests(
        &self,
        context: &ParentSlots<'_>,
        read_linked: impl Fn(&str) -> Result<Option<Value>, LockfileError>,
    ) -> Result<Lockfile, LockfileError> {
        self.apply_inner(context, true, Some(&read_linked))
    }

    fn apply_inner<'a, P: Copy + Into<Option<Parent<'a>>>>(
        &self,
        context: &RepairContext<'a, P>,
        effective_manifests: bool,
        read_linked: Option<&crate::model::workspace_links::LinkedManifest<'_>>,
    ) -> Result<Lockfile, LockfileError> {
        let mut parents = Vec::new();
        if can_witness_parents(context.configuration) {
            for parent in context.parents {
                let source = (*parent).into().filter(|(lock, source)| {
                    compatible_hook_extensions(context.configuration, source)
                        && lock
                            .project()
                            .is_none_or(|doc| source.matches_pnpmfile(doc.get("pnpmfileChecksum")))
                });
                parents.push(match source {
                    Some((lock, config)) => Some((lock.for_workspace(Some(config))?, config)),
                    None => None,
                });
            }
        }
        let slots: Vec<_> = parents
            .iter()
            .map(|parent| {
                parent
                    .as_ref()
                    .map(|(lock, config)| (lock.as_ref(), *config))
            })
            .collect();
        let context = &context.with_parents(&slots);
        let selected = self.lock.for_workspace(Some(context.configuration))?;
        let lock = selected.as_ref();
        let doc = lock
            .project()
            .ok_or_else(|| missing(&[], "missing project document"))?;
        let env_pruned = self.prepare_bootstrap(context)?;
        let inputs = resolve::directories::Inputs {
            lockfile_dir: self.lockfile_dir.as_deref(),
            read_linked,
        };
        let mut evidence = Evidence::new(lock, context, inputs);
        let current = (lock, context.configuration);
        let parent = |i: usize| context.parents.get(i).copied().flatten().unwrap_or(current);
        let sources = [current, parent(0), parent(1)];
        let docs = sources.map(|(lock, _)| {
            lock.project()
                .ok_or_else(|| missing(&["parents"], "expected a project lockfile"))
        });
        let [d, a, b] = docs;
        let metadata = resolve::metadata::resolve(
            [d?, a?, b?],
            [0, 1, 2],
            0,
            &evidence.merge_context(sources.map(|(_, cfg)| cfg)),
            None,
        )?;
        resolve::metadata::check_repair_configuration(
            doc,
            &metadata.document,
            context.configuration,
        )?;
        let mut tarball_pins = importer_pins::TarballPins::new();
        let mut result = importer_pins::repair(
            doc,
            &metadata,
            &mut evidence,
            effective_manifests,
            &mut tarball_pins,
        )?;
        let links = fixed_links::FixedLinks::from_document(doc, context.configuration);
        let roots = context.manifests.keys().cloned().collect();
        let mut seen: Vec<([u8; 32], graph::PeerSelections)> = Vec::new();
        let mut changed_links = Vec::new();
        let mut changed_directory_edges = false;
        let mut restored_peers = graph::PeerSelections::new();
        // Reconstructing an existing compact pin is not a provider edit.
        let edited_importers = matches!(result, Cow::Owned(_));
        evidence.qualify_compact_references(&mut result, &mut restored_peers, None)?;
        loop {
            let scope = match lock
                .raw_graph_for(&result, DocumentKind::Project)
                .check_scope(&roots, Some(context.configuration))
            {
                Ok(scope) => scope,
                Err(_) => {
                    visit_reachable(
                        &mut result,
                        Some(&mut evidence),
                        links.as_ref(),
                        &roots,
                        &mut changed_links,
                        &mut restored_peers,
                    )?;
                    lock.raw_graph_for(&result, DocumentKind::Project)
                        .check_scope(&roots, Some(context.configuration))?
                }
            };
            // A corrected pin can expose an existing, valid-looking subgraph
            // without a missing record to trigger the recovery walk.
            let active = evidence.newly_reachable(scope.closure());
            if !active.is_empty() {
                evidence.qualify(&mut result, &mut restored_peers, &active)?;
                continue;
            }
            if let Some(links) = &links
                && links.needs_repair(&scope)?
            {
                // Replacing an edge with a link only removes snapshot references.
                // Follow the remaining graph without looking up any new records.
                visit_reachable(
                    &mut result,
                    None,
                    Some(links),
                    &roots,
                    &mut changed_links,
                    &mut restored_peers,
                )?;
                continue;
            }
            let plan = crate::resolve::extensions::plan_scoped(
                &scope,
                context.configuration,
                context.registry,
            )?;
            // Each step can change which snapshots are reachable. Apply one
            // kind of change, then check progress before following its edges.
            let directories = if plan.is_empty() && crate::model::schema::is_v13(&result) {
                resolve::directories::reconcile(
                    &result,
                    context.manifests,
                    &crate::model::manifest::Overrides::new(&result, context.configuration),
                    inputs,
                    Some(scope.closure()),
                    |key| {
                        restored_peers.get(key).or_else(|| {
                            lock.peer_selections(DocumentKind::Project)
                                .and_then(|t| t.get(key))
                        })
                    },
                )?
            } else {
                resolve::directories::Changes::default()
            };
            if !plan.is_empty() {
                plan.apply(result.to_mut());
            } else if !directories.is_empty() {
                changed_directory_edges |= directories.changes_edges();
                directories.apply(result.to_mut());
            } else {
                if !edited_importers && changed_links.is_empty() {
                    break;
                }
                let Some(reconcile) = peer_dependents::plan(&scope, &evidence, &restored_peers)?
                else {
                    if let Some(links) = &links
                        && !changed_links.is_empty()
                    {
                        links.check_final_links(&scope, &changed_links, &roots)?;
                        if !context.no_orphans {
                            let reachable = scope.into_closure().snapshots;
                            links.restore_retired_links(
                                result.to_mut(),
                                &reachable,
                                &changed_links,
                            );
                        }
                    }
                    break;
                };
                drop(scope);
                reconcile.apply(result.to_mut(), &mut restored_peers);
            }
            let state = (
                crate::model::checksum::json_sha256(&result),
                restored_peers.clone(),
            );
            if seen.contains(&state) {
                return Err(missing(
                    &["snapshots"],
                    "repair did not reach a stable dependency graph",
                ));
            }
            seen.push(state);
        }
        importer_pins::check_tarballs(&mut result, context, tarball_pins)?;
        importer_pins::restore_catalog_releases(&mut result, &metadata, context.configuration)?;
        if context.no_orphans {
            let scope = lock
                .raw_graph_for(&result, DocumentKind::Project)
                .check_scope(&roots, Some(context.configuration))?;
            let closure = scope.into_closure();
            let has_project_orphans = graph::section(&result, "snapshots")
                .is_some_and(|map| map.keys().any(|k| !closure.snapshots.contains(k)))
                || graph::section(&result, "packages")
                    .is_some_and(|map| map.keys().any(|k| !closure.packages.contains(k)));
            if has_project_orphans {
                let doc = result.to_mut();
                for (name, keep) in [
                    ("snapshots", &closure.snapshots),
                    ("packages", &closure.packages),
                ] {
                    if let Some(map) = doc.get_mut(name).and_then(Value::as_object_mut) {
                        map.retain(|key, _| keep.contains(key));
                    }
                }
            }
        }
        if changed_directory_edges {
            let live = (!context.no_orphans)
                .then(|| graph::reachable(&result).snapshots.into_iter().collect());
            graph::refresh_optional_in(result.to_mut(), live.as_ref())?;
        } else if let Cow::Owned(project) = &mut result {
            importer_pins::refresh_optional_pins(doc, project)?;
        }
        resolve::metadata::check_transitive_file_overrides(
            &result,
            context.configuration,
            context.registry,
            self.lockfile_dir.as_deref(),
            Some(context.patches),
        )?;
        drop(evidence);
        let refresh_compact = (matches!(result, Cow::Owned(_)) || !restored_peers.is_empty())
            && !lock.unresolved_project_edges().is_empty();
        let mut repaired = match result {
            Cow::Borrowed(_) => lock.clone(),
            Cow::Owned(doc) => lock.edit_project(&doc)?,
        };
        repaired.restore_project_peer_selections(restored_peers);
        if refresh_compact {
            repaired.restore_compact_project()?;
        }
        if let Some(env_doc) = env_pruned {
            repaired = repaired.with_environment(Some(std::sync::Arc::new(env_doc)), lock);
        }
        Ok(repaired)
    }
}

// pnpm excludes global hook contents from its checksum. A local digest
// without a path cannot attest to the location of relative imports either.
fn can_witness_parents(config: &WorkspaceConfig) -> bool {
    let resolution = &config.resolution;
    !resolution.parameters.contains_key("globalPnpmfile")
        && (resolution.parameters.contains_key("pnpmfile")
            || !resolution
                .pnpmfile_checksum
                .as_ref()
                .is_some_and(Value::is_string))
}

fn compatible_hook_extensions(target: &WorkspaceConfig, source: &WorkspaceConfig) -> bool {
    !target.resolution.has_pnpmfile() || target.matches_hook_extensions(source)
}

fn visit_reachable(
    doc: &mut Cow<'_, Value>,
    mut evidence: Option<&mut Evidence<'_>>,
    links: Option<&fixed_links::FixedLinks<'_>>,
    roots: &BTreeSet<String>,
    changed_links: &mut Vec<fixed_links::ReplacedLink>,
    restored_peers: &mut graph::PeerSelections,
) -> Result<(), LockfileError> {
    let mut pending = BTreeSet::new();
    let mut seen = std::collections::HashSet::new();
    for (id, importer) in roots
        .iter()
        .filter_map(|id| doc["importers"].get(id).map(|importer| (id, importer)))
    {
        enqueue(
            doc,
            "importers",
            id,
            importer,
            evidence.as_deref(),
            &mut pending,
        )?;
    }
    let mut donor: Option<resolve::ResolvedProject> = None;
    while !pending.is_empty() {
        let mut deferred = BTreeSet::new();
        while let Some(key) = pending.pop_first() {
            if !seen.insert(key.clone()) {
                continue;
            }
            for (section, id) in [
                ("packages", pin::package_key(&key)),
                ("snapshots", key.as_str()),
            ] {
                let Some(evidence) = evidence
                    .as_deref()
                    .filter(|_| doc[section].get(id).is_none())
                else {
                    continue;
                };
                if let Some(record) = evidence.record(doc, section, id)? {
                    if donor.as_ref().is_some_and(|d| {
                        d.document()[section].get(id) != Some(&record.value)
                            || evidence::record_peers(d.lockfile(), doc, section, id)
                                != record.peers.as_ref()
                    }) {
                        donor = None;
                    }
                    record.install(doc.to_mut(), section, id, restored_peers);
                } else {
                    deferred.insert((section, id.to_owned()));
                }
            }
            if let Some(evidence) = evidence.as_deref_mut() {
                evidence.qualify_compact_references(doc, restored_peers, Some(&key))?;
            }
            enqueue_snapshot(
                doc,
                &key,
                evidence.as_deref(),
                links,
                &mut pending,
                changed_links,
            )?;
        }
        if deferred.is_empty() {
            break;
        }
        let evidence = evidence
            .as_deref()
            .expect("deferred records require evidence");
        // Importer repairs already contain the desired pins. They cannot serve
        // as independent evidence for reconstructing those same instances.
        let source = evidence.lock.project().expect("parsed project");
        let original_importers = &source["importers"];
        if donor.is_none() && doc["importers"] != *original_importers {
            let slot = &mut doc.to_mut()["importers"];
            let repaired = std::mem::replace(slot, original_importers.clone());
            let result = evidence.resolved(doc, &mut donor);
            doc.to_mut()["importers"] = repaired;
            result?;
        }
        let donor = evidence.resolved(doc, &mut donor)?;
        let resolved = donor.document();
        for (section, key) in deferred {
            let record = resolved[section].get(&key).ok_or_else(|| {
                crate::resolve::published::missing_locked(
                    &[section, &key],
                    &key,
                    evidence.context.configuration,
                    evidence.context.registry,
                )
                .unwrap_or_else(|| {
                    missing(
                        &[section, &key],
                        "no matching record with this exact peer and patch identity",
                    )
                })
            })?;
            let peers = evidence::record_peers(donor.lockfile(), doc, section, &key).cloned();
            evidence::RestoredRecord {
                value: record.clone(),
                peers,
            }
            .install(doc.to_mut(), section, &key, restored_peers);
            if section == "snapshots" {
                enqueue_snapshot(
                    doc,
                    &key,
                    Some(evidence),
                    links,
                    &mut pending,
                    changed_links,
                )?;
            }
        }
    }
    Ok(())
}

fn enqueue_snapshot(
    doc: &mut Cow<'_, Value>,
    key: &str,
    evidence: Option<&Evidence<'_>>,
    links: Option<&fixed_links::FixedLinks<'_>>,
    pending: &mut BTreeSet<String>,
    changed_links: &mut Vec<fixed_links::ReplacedLink>,
) -> Result<(), LockfileError> {
    if let Some(links) = links {
        links.repair_snapshot(doc, key, changed_links)?;
    }
    if let Some(snapshot) = doc["snapshots"].get(key) {
        enqueue(doc, "snapshots", key, snapshot, evidence, pending)?;
    }
    Ok(())
}

fn enqueue(
    doc: &Value,
    section: &str,
    id: &str,
    record: &Value,
    evidence: Option<&Evidence<'_>>,
    pending: &mut BTreeSet<String>,
) -> Result<(), LockfileError> {
    let mut issues = Vec::new();
    for (_, name, version) in graph::references(
        record,
        DocumentKind::Project,
        section,
        id,
        true,
        &mut issues,
    ) {
        let Some(locator) = pin::SnapshotLocator::from_raw(version) else {
            continue;
        };
        // Both importer and snapshot edges use the project's single
        // snapshot index. A missing edge must resolve the same way from
        // every owner, even before the selected record has been installed.
        let key = evidence
            .and_then(|r| r.selected_instance(name, version))
            .cloned()
            .unwrap_or_else(|| graph::repair_snapshot_key(name, locator, doc));
        pending.insert(key.into_string());
    }
    if !issues.is_empty() {
        return Err(LockfileError::InvalidGraph(issues));
    }
    Ok(())
}
