//! Resolve the final workspace against locked graphs and supplied release metadata.
mod assembly;
mod dedupe;
pub(crate) mod directories;
pub(crate) mod environment_selection;
pub(crate) mod extensions;
mod fold_peers;
mod importers;
mod locked_subtree;
pub(crate) mod metadata;
pub(crate) mod ordinary;
mod platform;
mod preference;
pub(crate) mod published;
mod rebuild;
pub(crate) mod required_peers;
mod rewrite;
mod workspace_peers;

pub(crate) use assembly::PeerSources;
pub(crate) use importers::PinResolution;
pub(crate) use locked_subtree::{
    DirectBindings, adopted_paths, compatible_peer_releases, immutable_subtree,
    resolved as resolved_snapshot,
};
pub(crate) use platform::accepts_with as accepts_platform;
pub(crate) use platform::{WorkspaceProjects, preserves_node_support, supplied_peer_change};
pub(crate) use preference::{WitnessUse, importer_witness};

#[cfg(test)]
pub(crate) use workspace_peers::reconcile_workspace_peers;
pub(crate) use workspace_peers::{
    RangePolicy, SharedRootEdits, loses_adopted_local_provider, preserve_local_providers,
    reconcile_workspace_peers_with_hook,
};

use crate::{
    DocumentKind, Lockfile, LockfileError, Value, model::error::missing, model::graph,
    model::manifest, model::patch, model::pin, model::schema, peer,
};
use crate::{MergeContext, MergeTarget};
use serde_json::{Map, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

/// Importer edges align by dependency group. Snapshot parents can have
/// different concrete identities in each graph.
#[derive(Clone, Copy)]
pub(crate) enum AlignedOwner<'a, const N: usize> {
    Importer(&'a str, &'static str),
    Snapshot([&'a str; N]),
}

type PeerRequirements = BTreeMap<String, BTreeSet<String>>;
// Replaced provider values keyed by root snapshot identity and peer name.
// Shared roots can retain more than one previous provider value.
type ProviderChanges = BTreeMap<String, BTreeMap<String, BTreeSet<String>>>;
// An absent previous provider: a newly introduced provider rebinds its consumers.
const ABSENT_PROVIDER: &str = "";
#[derive(Clone, Copy)]
enum Source {
    Base,
    Ours,
    Theirs,
    Published,
}

impl Source {
    const ALL: [Self; 4] = [Self::Base, Self::Ours, Self::Theirs, Self::Published];
}
const PUBLISHED: usize = Source::Published as usize;

#[derive(Default)]
struct PeerChanges {
    // Requirements introduced by selection, with locked provider evidence.
    required: PeerRequirements,
    // Existing bindings affected by a provider change in their enclosing scope.
    affected: PeerRequirements,
    // Previous provider values in each affected scope. A descendant binding
    // follows a changed provider only when it used that previous value.
    previous: ProviderChanges,
    unresolved: PeerRequirements,
    // Newly supplied local dependencies can retire inherited peer bindings.
    supplied: PeerRequirements,
}
struct RepairedSnapshot {
    body: Value,
    package: Value,
    peers: PeerChanges,
    exposed_peers: BTreeSet<String>,
    extended: bool,
}

// pnpm's native resolver skips an optional registry dependency when its
// original npm version cannot be parsed by the native range grammar.
fn unresolvable_optional_release(
    group: &str,
    specifier: &str,
    config: &crate::WorkspaceConfig,
) -> bool {
    group == "optionalDependencies" && manifest::unresolvable_optional_specifier(specifier, config)
}

impl MergeTarget {
    fn other_index(self) -> usize {
        match self {
            Self::Ours => Source::Theirs as usize,
            Self::Theirs => Source::Ours as usize,
        }
    }

    pub(crate) fn index(self) -> usize {
        match self {
            Self::Ours => Source::Ours as usize,
            Self::Theirs => Source::Theirs as usize,
        }
    }
}

/// Checks whether published records in an optional subtree fold have sufficient evidence.
/// Returning `false` retains the workspace's original merged assignment.
pub type FoldPublicationCheck<'a> = dyn Fn(&Lockfile) -> Result<bool, LockfileError> + 'a;

#[derive(Clone, Copy)]
pub(crate) struct MergeSelection<'a> {
    pub(crate) bootstrap: Option<usize>,
    pub(crate) accepts_fold: Option<&'a FoldPublicationCheck<'a>>,
}

/// Merge using final manifests/configuration and an explicit target preference.
/// Sources matching the final resolution configuration are preferred, ordered by
/// the target branch. Other inputs supply individually compatible packages when
/// those sources lack a suitable resolution. Peer contexts are
/// rebound to the selected providers. Missing versions or configuration metadata
/// are reported explicitly, without registry access or package-manager calls.
pub(crate) fn resolve(
    locks: [&Lockfile; 3],
    context: &MergeContext<'_>,
    selection: MergeSelection<'_>,
    directories: directories::Inputs<'_>,
) -> Result<Lockfile, LockfileError> {
    resolve_sources(
        locks,
        context,
        Bootstrap::Select(selection),
        None,
        directories,
    )
}

pub(crate) fn project_documents(locks: [&Lockfile; 3]) -> Result<[&Value; 3], LockfileError> {
    let [base, ours, theirs] = locks.map(|lock| {
        lock.project()
            .ok_or_else(|| missing(&[], "missing project document"))
    });
    Ok([base?, ours?, theirs?])
}

/// A contextual resolution ready to supply repair evidence. Only the
/// resolver can construct it, after validating all final references.
pub(crate) struct ResolvedProject(Lockfile);

impl ResolvedProject {
    pub(crate) fn document(&self) -> &Value {
        self.0.project().expect("resolved project")
    }

    pub(crate) fn lockfile(&self) -> &Lockfile {
        &self.0
    }
}

pub(crate) fn resolve_project(
    locks: [&Lockfile; 3],
    projects: Option<[&Value; 3]>,
    context: &MergeContext<'_>,
    directories: directories::Inputs<'_>,
) -> Result<ResolvedProject, LockfileError> {
    resolve_sources(
        locks,
        context,
        Bootstrap::ProjectOnly(projects),
        None,
        directories,
    )
    .map(ResolvedProject)
}

struct MissingRequests<'a> {
    first: Option<LockfileError>,
    additional: Option<&'a mut Vec<LockfileError>>,
}

impl<'a> MissingRequests<'a> {
    fn new(additional: Option<&'a mut Vec<LockfileError>>) -> Self {
        Self {
            first: None,
            additional,
        }
    }

    fn record(&mut self, error: LockfileError) -> Result<(), LockfileError> {
        let Some(additional) = self.additional.as_deref_mut() else {
            return Err(error);
        };
        if !matches!(
            error,
            LockfileError::ResolutionRequired {
                request: Some(_),
                ..
            }
        ) {
            return Err(error);
        }
        if self.first.is_some() {
            additional.push(error);
        } else {
            self.first = Some(error);
        }
        Ok(())
    }

    fn finish(self) -> Result<(), LockfileError> {
        self.first.map_or(Ok(()), Err)
    }
}

pub(crate) fn resolve_with_requests(
    locks: [&Lockfile; 3],
    context: &MergeContext<'_>,
    selection: MergeSelection<'_>,
    directories: directories::Inputs<'_>,
) -> Result<Lockfile, Vec<LockfileError>> {
    let mut additional = Vec::new();
    resolve_sources(
        locks,
        context,
        Bootstrap::Select(selection),
        Some(&mut additional),
        directories,
    )
    .map_err(|first| {
        let collect = matches!(
            first,
            LockfileError::ResolutionRequired {
                request: Some(_),
                ..
            }
        );
        let mut errors = vec![first];
        if collect {
            errors.append(&mut additional);
        }
        errors
    })
}

pub(crate) fn converge_upgrade(
    baseline: &Lockfile,
    installed: &Lockfile,
    context: &MergeContext<'_>,
    keep_installed: &BTreeSet<(String, String)>,
    lockfile_dir: Option<&std::path::Path>,
) -> Result<Lockfile, LockfileError> {
    use sha2::{Digest, Sha256};
    let mut current = std::borrow::Cow::Borrowed(installed);
    let mut seen = BTreeSet::new();
    loop {
        let mut next = resolve_sources(
            [baseline, baseline, &current],
            context,
            Bootstrap::Migration(keep_installed),
            None,
            directories::Inputs {
                lockfile_dir,
                read_linked: None,
            },
        )?;
        // A retained v9 instance has no v13 wire roles. Carry the same
        // bindings the writer derives before comparing successive graphs.
        if let Some(roles) = next.peer_selections(DocumentKind::Project) {
            let keys = graph::section(next.project().expect("migrated project"), "snapshots")
                .into_iter()
                .flat_map(|snapshots| snapshots.keys())
                .filter(|key| key.contains('(') && !roles.contains_key(*key))
                .cloned()
                .collect::<Vec<_>>();
            next.record_projected_peers(&keys)?;
        }
        if next.documents_equal(&current) {
            return Ok(next);
        }
        // Rebinding one instance can expose another admissible baseline pin.
        // Detect recurrence without retaining a large dependency graph per pass.
        let mut hash = Sha256::new();
        serde_json::to_writer(&mut hash, &next.project()).expect("JSON values can be hashed");
        if !seen.insert(hash.finalize()) {
            return Err(missing(
                &["snapshots"],
                "pnpm migration did not reach stable peer bindings",
            ));
        }
        current = std::borrow::Cow::Owned(next);
    }
}

enum Bootstrap<'a> {
    Select(MergeSelection<'a>),
    Migration(&'a BTreeSet<(String, String)>),
    ProjectOnly(Option<[&'a Value; 3]>),
}

// An alternate input can supply missing evidence. Once providers have settled,
// changing the consumer cannot resolve contradictory evidence for that consumer.
enum AttemptError {
    MayRetry(LockfileError),
    Range(workspace_peers::PeerReconcileFailure),
    ConflictingBindings(LockfileError),
    SharedPeerSources(assembly::PeerSources),
}

impl From<workspace_peers::PeerReconcileFailure> for AttemptError {
    fn from(failure: workspace_peers::PeerReconcileFailure) -> Self {
        if failure.range_detail.is_some() {
            Self::Range(failure)
        } else {
            Self::MayRetry(failure.into())
        }
    }
}

impl From<LockfileError> for AttemptError {
    fn from(error: LockfileError) -> Self {
        Self::MayRetry(error)
    }
}

fn resolve_sources(
    locks: [&Lockfile; 3],
    context: &MergeContext<'_>,
    bootstrap: Bootstrap<'_>,
    mut additional: Option<&mut Vec<LockfileError>>,
    directories: directories::Inputs<'_>,
) -> Result<Lockfile, LockfileError> {
    #[cfg(feature = "bench-profile")]
    let _span = crate::profile::span("resolve_sources");
    let repair = matches!(bootstrap, Bootstrap::ProjectOnly(_));
    let keep_installed = match bootstrap {
        Bootstrap::Migration(keep) => Some(keep),
        _ => None,
    };
    let prefer_baseline = keep_installed.is_some();
    // Migration checks every final importer against its manifest before
    // resolving. A workspace that pruned a patch can have no root importer.
    if matches!(bootstrap, Bootstrap::Select(_)) && !context.manifests.contains_key(".") {
        return Err(missing(
            &["manifests", "."],
            "the root manifest is required",
        ));
    }
    for (id, manifest) in context.manifests {
        if !manifest.is_object() {
            return Err(LockfileError::InvalidManifest(id.clone()));
        }
    }
    let [base, ours, theirs] =
        std::array::from_fn(|i| locks[i].for_workspace(Some(context.configurations[i])));
    let selected = [base?, ours?, theirs?];
    let locks = selected.each_ref().map(|lock| lock.as_ref());
    let original = project_documents(locks)?;
    let (docs, selected) = match bootstrap {
        Bootstrap::Select(selection) => (original, selection.bootstrap),
        Bootstrap::Migration(_) => (original, Some(Source::Theirs as usize)),
        Bootstrap::ProjectOnly(projects) => (projects.unwrap_or(original), None),
    };
    let mut order = [
        context.target.index(),
        context.target.other_index(),
        Source::Base as usize,
    ];
    let target = order[0];
    let matching_configuration = context.configurations.map(|source| {
        source.matches_pnpm(context.configuration)
            && source.resolution == context.configuration.resolution
    });
    // Reuse a coherent resolution before mixing individually compatible records
    // from other configurations. This avoids unnecessary peer-context changes.
    order.sort_by_key(|&side| {
        (
            !matching_configuration[side],
            !context.configurations[side].matches_pnpm(context.configuration),
        )
    });
    let preferred = order[0];
    let settings_source = if prefer_baseline {
        // A migration keeps eligible pins from the baseline but the installed
        // file defines both the wire format and the settings recorded in it.
        Source::Theirs as usize
    } else {
        // A compatible header can come from a different source than the preferred pins.
        match metadata::check_merge_settings(docs[preferred], context.configuration) {
            Ok(()) => preferred,
            Err(error) => order[1..]
                .iter()
                .copied()
                .find(|&side| {
                    metadata::check_merge_settings(docs[side], context.configuration).is_ok()
                })
                .ok_or(error)?,
        }
    };
    let resolved_metadata =
        metadata::resolve(docs, order, settings_source, context, keep_installed)?;
    let metadata = resolved_metadata.document;
    let catalogs = resolved_metadata.catalogs;
    if prefer_baseline {
        metadata::check_repair_configuration(docs[2], &metadata, context.configuration)?;
    }
    let environment = if repair {
        None
    } else {
        environment_selection::environment_source(
            locks.map(Some),
            context.target,
            context.manifests.get("."),
            |side| {
                selected
                    .is_none_or(|selected| selected == side)
                    .then_some(context.configuration)
            },
            [&[]; 3],
        )
        .and_then(environment_selection::EnvironmentChoice::into_complete)?
    };
    #[cfg(feature = "bench-profile")]
    let evidence_span = crate::profile::span("resolve_published_records");
    let evidence = published::records(
        context,
        &metadata,
        &catalogs,
        docs,
        order,
        repair.then_some(docs[target]),
        additional.as_deref_mut(),
    )?;
    #[cfg(feature = "bench-profile")]
    drop(evidence_span);
    let branch_order = order;
    // Migration convergence keeps admissible baseline pins. Headers and the
    // bootstrap graph still come from the final package manager.
    if prefer_baseline {
        order = [Source::Ours, Source::Theirs, Source::Base].map(|source| source as usize);
    }
    let [first, second, third] = order;
    let order = [first, second, third, PUBLISHED];
    let final_rules = manifest::Overrides::new(&metadata, context.configuration);
    let inputs = Source::ALL.map(|id| {
        let (doc, config, matches_configuration) = match id {
            Source::Published => (&evidence, context.configuration, true),
            branch => {
                let i = branch as usize;
                (
                    docs[i],
                    context.configurations[i],
                    matching_configuration[i],
                )
            }
        };
        let rules = manifest::Overrides::new(doc, config);
        let same_overrides = rules.same_rules(&final_rules);
        GraphSource {
            document: doc,
            previous_importers: original
                .get(id as usize)
                .map_or(&Value::Null, |source| &source["importers"]),
            rules,
            same_overrides,
            compatibility: crate::model::config::ResolutionCompatibility::for_documents(
                config,
                context.configuration,
                doc,
                &metadata,
            ),
            matches_configuration,
            unchanged_rules: same_overrides
                && patch::records_match(doc, schema::rule_map(&metadata, "patchedDependencies")),
            tie_break: config.override_tie_break,
        }
    });
    let mut source_order = order;
    if !prefer_baseline {
        source_order.sort_by_key(|side| !inputs[*side].same_overrides);
    }
    let unqualified: Map<_, _> = graph::section(&metadata, "overrides")
        .into_iter()
        .flatten()
        .filter(|(rule, _)| {
            manifest::override_selector(rule).2.is_none()
                && crate::model::schema::OverrideGroup::split(rule).1.is_none()
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let unqualified = json!({"overrides": unqualified});
    let mut neutral_patches = patch::ManifestNeutralPatches::from_recorded(
        context.configuration,
        Some(context.patches),
        &metadata,
    );
    for (doc, config) in docs.into_iter().zip(context.configurations) {
        neutral_patches.extend(patch::ManifestNeutralPatches::from_recorded(
            config,
            Some(context.patches),
            doc,
        ));
    }
    let sources = GraphSources {
        prefer_baseline,
        repair,
        sibling_declarations: Default::default(),
        inputs,
        final_rules,
        unqualified_rules: manifest::Overrides::new(&unqualified, context.configuration),
        order,
        candidates: std::cell::OnceCell::new(),
        artifact_candidates: std::cell::OnceCell::new(),
        final_publications: std::cell::RefCell::new(
            published::PublicationProjectionCache::with_patches(neutral_patches.clone()),
        ),
        neutral_patches,
        catalogs,
        registry: context.registry,
        configuration: context.configuration,
        override_tie_break: context.configuration.override_tie_break,
    };
    // All attempts use the same input indexes and final configuration.
    let peer_index = peer::PeerIndex::new(
        sources
            .documents()
            .map(|doc| (!doc.is_null()).then_some(doc)),
    );
    let attempt = |preferences: &mut preference::Preferences,
                   additional: Option<&mut Vec<LockfileError>>| {
        let mut output = metadata.clone();
        let mut peers = peer::Merger::with_index(peer_index.clone());
        peers.use_selections(locks.map(|lock| lock.peer_selections(DocumentKind::Project)));
        peers.configure_context(
            order,
            context.configuration.resolution.lock.dedupe_peers,
            context.configuration.linked_peer_encoding,
        );
        #[cfg(feature = "bench-profile")]
        let importer_span = crate::profile::span("resolve_importers");
        let selected = importers::select(
            context,
            &output,
            &sources,
            &mut peers,
            preferences,
            additional,
        )?;
        #[cfg(feature = "bench-profile")]
        drop(importer_span);
        output["importers"] = Value::Object(selected.records);
        #[cfg(feature = "bench-profile")]
        let assembly_span = crate::profile::span("resolve_assembly");
        let assembly = assembly::assemble(
            &mut output,
            &sources,
            &mut peers,
            &selected.configured_sources,
            source_order,
            preferences,
            context.target.other_index(),
            &selected.affected,
        )?;
        #[cfg(feature = "bench-profile")]
        drop(assembly_span);
        let peer_updates = finalize_project(
            &mut output,
            context,
            &sources,
            (&peers, &assembly),
            branch_order,
            directories,
            matches!(bootstrap, Bootstrap::Select(_)).then_some(&mut preferences.shared_roots),
        )?;
        let mut documents = BTreeMap::new();
        if let Some(env) = environment.clone() {
            documents.insert(DocumentKind::Environment, env);
        }
        documents.insert(DocumentKind::Project, Arc::new(output));
        let mut result = Lockfile::with_documents(
            documents,
            &[locks[target], locks[context.target.other_index()], locks[0]],
        );
        result.apply_project_peer_updates(peer_updates);
        if repair && schema::is_v13(result.project().expect("assembled project")) {
            let (updates, merged, invalid) = {
                let doc = result.project().expect("assembled project");
                let current = result.peer_selections(DocumentKind::Project);
                let updates = peers.selection_updates(doc, current);
                let mut merged = current.cloned().unwrap_or_default();
                for (key, peers) in &updates {
                    merged.insert(key.clone(), peers.clone());
                }
                let invalid: Vec<(String, String)> = graph::section(doc, "snapshots")
                    .map(|snapshots| {
                        merged
                            .iter()
                            .filter(|(key, _)| snapshots.contains_key(*key))
                            .flat_map(|(key, peers)| {
                                peers
                                    .iter()
                                    .filter(|(name, binding)| {
                                        binding.below().is_some_and(|raw| {
                                            !raw.starts_with("link:")
                                                && !snapshots.contains_key(&graph::snapshot_key(
                                                    name,
                                                    raw,
                                                    Some(snapshots),
                                                ))
                                        })
                                    })
                                    .map(move |(name, _)| (key.clone(), name.clone()))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                (updates, merged, invalid)
            };
            result.restore_project_peer_selections(updates);
            if !invalid.is_empty() {
                let keys: BTreeSet<String> = invalid.iter().map(|(key, _)| key.clone()).collect();
                let keys: Vec<String> = keys.into_iter().collect();
                let projected = result.projected_peer_selections(&keys)?;
                let mut repaired = graph::PeerSelections::new();
                for (key, name) in &invalid {
                    let row = repaired
                        .entry(key.clone())
                        .or_insert_with(|| merged.get(key).cloned().unwrap_or_default());
                    row.remove(name);
                    row.extend(
                        projected
                            .get(key)
                            .and_then(|peers| peers.get(name))
                            .map(|binding| (name.clone(), binding.clone())),
                    );
                }
                result.restore_project_peer_selections(repaired);
            }
        }
        if let Some(version) = &context.configuration.pnpm_version
            && result.has_versioned_selectors()
        {
            result = result.with_pnpm_version(version)?;
        }
        if let Bootstrap::Select(selection) = bootstrap {
            result.merge_assembled_peer_bindings(locks)?;
            preferences
                .shared_roots
                .retain_other_importers(&mut result, context.configuration)?;
            let parents = [locks[1], locks[2]];
            let required = PeerSources::adopted(Some(locks[0]), parents, &result, context)
                .map_err(|conflict| AttemptError::ConflictingBindings(conflict.into()))?;
            if !required.preserved(&result, parents) {
                return Err(AttemptError::SharedPeerSources(required));
            }
            let mut original = (selection.accepts_fold.is_some()
                || !required.is_empty()
                || preferences.shared_roots.has_companions())
            .then(|| result.clone());
            let folded = context.fold_toward_target(
                &mut result,
                [locks[target], locks[context.target.other_index()]],
            )?;
            if folded
                && original.is_some()
                && (!required.preserved(&result, parents)
                    || selection
                        .accepts_fold
                        .map(|check| check(&result))
                        .transpose()?
                        == Some(false))
            {
                result = original.take().expect("checked pre-fold merge");
            }
            if let Err(error) = preferences
                .shared_roots
                .validate_companions(&result, locks, context)
            {
                let Some(before) = original.filter(|_| folded) else {
                    return Err(AttemptError::ConflictingBindings(error));
                };
                preferences
                    .shared_roots
                    .validate_companions(&before, locks, context)
                    .map_err(AttemptError::ConflictingBindings)?;
                result = before;
            }
            // A fold can move both paths onto the preferred parent's host.
            // Only reselect a complete source record if the final paths are still split.
            let split = preferences
                .shared_roots
                .merge_requirements(locks, &result, &assembly.sides, context)
                .map_err(AttemptError::ConflictingBindings)?;
            if !split.is_empty() {
                return Err(AttemptError::SharedPeerSources(split));
            }
        }
        result.set_preserve_baseline(prefer_baseline);
        // The immutable bootstrap document was fully checked by the selection.
        // Only the newly assembled project needs to pass the graph boundary.
        result.checked_graph(DocumentKind::Project, Some(context.configuration))?;
        Ok(result)
    };
    let mut preferences = preference::Preferences::initial(&bootstrap);
    let retry_indices = std::cell::OnceCell::new();
    let branches = docs;
    let mut range_failure = None;
    loop {
        if let Some(errors) = additional.as_deref_mut() {
            errors.clear();
        }
        let error = match attempt(&mut preferences, additional.as_deref_mut()) {
            Ok(lock) => return Ok(lock),
            Err(AttemptError::ConflictingBindings(error)) => {
                return Err(explain_attempts(error, range_failure));
            }
            Err(AttemptError::SharedPeerSources(required)) => {
                if let Err(error) = preferences.peer_sources.extend(required) {
                    return Err(explain_attempts(error, range_failure));
                }
                continue;
            }
            Err(AttemptError::Range(failure)) => {
                if range_failure.is_none() {
                    range_failure.clone_from(&failure.range_detail);
                }
                failure.into()
            }
            Err(AttemptError::MayRetry(error)) => error,
        };
        if preferences.extend(&error, branches, context, &retry_indices) {
            continue;
        }
        if matches!(error, LockfileError::ResolutionRequired { .. })
            && sources.sibling_declarations.get() == SiblingDeclarations::Available
        {
            // Preserve any complete graph supported by exact instances before
            // letting a sibling release witness a previously unresolved declaration.
            sources
                .sibling_declarations
                .set(SiblingDeclarations::Enabled);
            preferences = preference::Preferences::initial(&bootstrap);
            continue;
        }
        return Err(explain_attempts(error, range_failure));
    }
}

/// Retain the final error path and any actionable registry request. A different
/// source attempt may also have found a concrete peer conflict worth reporting.
fn explain_attempts(mut last: LockfileError, first: Option<String>) -> LockfileError {
    if let Some(earlier) = first
        && let LockfileError::ResolutionRequired { message, .. } = &mut last
        && *message != earlier
    {
        message.push_str(". An earlier candidate failed the peer check. ");
        message.push_str(&earlier);
    }
    last
}

impl MergeContext<'_> {
    pub(crate) fn fold_toward_target(
        &self,
        result: &mut Lockfile,
        parents: [&Lockfile; 2],
    ) -> Result<bool, LockfileError> {
        let projects =
            WorkspaceProjects::new(self.manifests.iter().map(|(id, m)| (id.as_str(), m)));
        let folded = fold_subtrees(
            result,
            parents[0],
            Some([self.configurations[self.target.index()], self.configuration]),
            self.registry,
            Some(self.patches),
            &projects,
            None,
        )?;
        Ok(preserve_local_providers(
            result,
            parents,
            Some(self.configuration),
            &projects,
            false,
            None,
            Some([
                self.configurations[self.target.index()],
                self.configurations[self.target.other_index()],
            ]),
        )? || folded)
    }
}

/// Check every newly exposed publication before committing a graph rewrite.
fn accepts_fold(
    before: &Lockfile,
    after: &Lockfile,
    hook: Option<&published::HookWitness<'_>>,
) -> Result<bool, LockfileError> {
    match hook {
        Some(witness) => witness.admits_fold(before, after),
        None => Ok(true),
    }
}

/// Move adopted subtrees onto compatible instances already present in the
/// preferred graph. A peer rewrite retires an instance absent from the target
/// or reduces the number of added reachable snapshots across independent
/// workspaces. The new identities can expose further ordinary edges to reuse.
pub(crate) fn fold_subtrees(
    result: &mut Lockfile,
    target: &Lockfile,
    configurations: Option<[&crate::WorkspaceConfig; 2]>,
    registry: Option<&crate::RegistryMetadata>,
    patches: Option<&BTreeMap<String, String>>,
    projects: &WorkspaceProjects<'_>,
    hook: Option<&published::HookWitness<'_>>,
) -> Result<bool, LockfileError> {
    #[cfg(feature = "bench-profile")]
    let _span = crate::profile::span("fold_subtrees");
    let doc = result.project().expect("assembled project");
    let preferred = target.project().expect("target project");
    if std::ptr::eq(doc, preferred) || schema::is_v13(doc) != schema::is_v13(preferred) {
        return Ok(false);
    }
    let supplied = configurations.map(|[_, config]| config);
    let inferred;
    let configs = match configurations {
        Some(configs) => configs,
        None => {
            inferred = crate::WorkspaceConfig::from_lock_settings(
                doc,
                result.recorded_pnpm_version().as_ref(),
            )?;
            [&inferred; 2]
        }
    };
    // autoDedupe selects the newer admissible ordinary release in the
    // assembled graph. Preserve that choice when applying peer preferences.
    let retain_ordinary = !configs[1].auto_dedupe_for(doc);
    let mut changed = false;
    let mut ordinary_target = ordinary::Target::new(target);
    let fold = ordinary::Fold {
        configurations: configs,
        supplied,
        registry,
        patches,
        projects,
        hook,
    };
    loop {
        if retain_ordinary {
            changed |= ordinary::fold_present(&mut ordinary_target, result, &fold, |key| {
                preferred["snapshots"].get(key).is_none()
            })?;
        }
        if !fold_peers::reuse(result, target, configs[1], supplied, projects, hook)? {
            return Ok(changed);
        }
        changed = true;
    }
}

/// Normalize the assembled project graph and check its importers against the final manifests.
fn finalize_project(
    output: &mut Value,
    context: &MergeContext<'_>,
    sources: &GraphSources<'_>,
    (peers, assembly): (&peer::Merger<'_>, &assembly::Assembly),
    branch_order: [usize; 3],
    directories: directories::Inputs<'_>,
    shared: Option<&mut SharedRootEdits>,
) -> Result<crate::lockfile::PeerUpdates, AttemptError> {
    let docs: [&Value; 3] = std::array::from_fn(|i| sources.inputs[i].document);
    metadata::retain_used_catalogs(output);
    crate::model::catalog::record_linked_catalogs(
        output,
        context.configuration,
        Some(if sources.prefer_baseline {
            docs[Source::Theirs as usize]
        } else {
            docs[branch_order[0]]
        }),
    );
    dedupe::reconcile(output, sources)?;
    let mut peer_updates = Vec::new();
    if !sources.repair {
        let mut branches = [Source::Ours as usize, Source::Theirs as usize];
        branches.sort_by_key(|side| branch_order.iter().position(|ordered| ordered == side));
        let [preferred, other] = branches;
        let inherit = [
            context.configurations[preferred],
            context.configurations[other],
            context.configuration,
        ]
        .map(|config| config.resolution.workspace_root_peers);
        if let Some(reconciled) = reconcile_workspace_peers_with_hook(
            output,
            [docs[preferred], docs[other]],
            inherit,
            None,
            shared.map(|evidence| evidence.start_merge_attempt()),
            &|side, key, metadata| {
                let source = [preferred, other][side];
                let input = &sources.inputs[source];
                input.compatibility.unchanged(key)
                    && sources.authorized_patch(key, metadata)
                    && pin::package_key(key)
                        .rsplit_once('@')
                        .is_some_and(|(parent, version)| {
                            input
                                .rules
                                .same_parent_rules(&sources.final_rules, parent, version)
                        })
            },
            RangePolicy {
                rules: &context.configuration.peer_rules,
                matching: crate::PeerVersionMatching::for_pnpm(
                    context.configuration.pnpm_version.as_ref(),
                ),
                manifest: &|id| context.manifests.get(id),
                original_candidate: None,
                bindings: &|side, key| {
                    let (side, key) = if side < 2 {
                        ([preferred, other][side], key)
                    } else {
                        (
                            peers
                                .origin_side(key)
                                .or_else(|| assembly.sides.get(key).copied())?,
                            peers.origin_key(key),
                        )
                    };
                    peers.selected_peers(side, key)?.bindings
                },
            },
        )? {
            *output = reconciled.document;
            peer_updates = reconciled.selections;
        }
    }
    // pnpm omits empty graph sections, including when a frozen install writes
    // an empty workspace lockfile. Keep that representation byte-stable.
    for section in ["snapshots", "packages"] {
        if graph::section(output, section).is_some_and(Map::is_empty) {
            output.as_object_mut().unwrap().remove(section);
        }
    }
    directories::reconcile(
        output,
        context.manifests,
        &sources.final_rules,
        directories,
        None,
        |key| {
            peers
                .origin_side(key)
                .or_else(|| assembly.sides.get(key).copied())
                .and_then(|side| peers.selected_peers(side, peers.origin_key(key)))
                .and_then(|row| row.bindings)
        },
    )?
    .apply(output);
    graph::prune(
        output,
        DocumentKind::Project,
        Some(context.configuration).into(),
    )?;
    if let Some(times) = metadata::publication_times(
        output,
        branch_order.map(|i| docs[i]),
        Some(context.configuration),
    ) {
        output["time"] = times;
    }
    if assembly.extended || context.configuration.auto_dedupe_for(output) {
        graph::refresh_optional(output)?;
    } else {
        graph::refresh_merged_optional(output, docs)?;
    }
    // Repair uses this project only as evidence. Its final graph is checked
    // with the lockfile directory after importer edits and pruning.
    if !sources.repair {
        metadata::check_transitive_file_overrides(
            output,
            context.configuration,
            context.registry,
            directories.lockfile_dir,
            Some(context.patches),
        )?;
    }
    let overrides = manifest::Overrides::new(output, context.configuration);
    for (id, value) in context.manifests {
        manifest::check(&overrides, id, Some(value), "merged")?;
    }
    Ok(peer_updates)
}

fn opaque(specifier: &str) -> bool {
    !specifier.starts_with("catalog:")
        && !specifier.starts_with("npm:")
        && (specifier.contains(':') || specifier.parse::<node_semver::Range>().is_err())
}
pub(crate) fn peer_names(doc: &Value, key: &str) -> BTreeSet<String> {
    graph::peer_names(
        doc,
        &doc["packages"][pin::package_key(key)],
        &doc["snapshots"][key],
    )
    .into_iter()
    .map(str::to_owned)
    .collect()
}

type CandidateEntries<'a> = Vec<(usize, pin::SnapshotKey<&'a str>)>;
type PackageCandidates<'a> = HashMap<&'a str, CandidateEntries<'a>>;
#[derive(Eq, Hash, PartialEq)]
enum ArtifactLocator {
    File(crate::model::workspace_links::LocalPathIdentity),
    Tarball(String),
}

impl ArtifactLocator {
    fn from_specifier(specifier: &str) -> Option<Self> {
        if let Some(path) = specifier.strip_prefix("file:") {
            return Some(Self::File(
                crate::model::workspace_links::local_path_identity(path),
            ));
        }
        crate::model::catalog::is_tarball_url(specifier)
            .then(|| Self::Tarball(crate::model::catalog::tarball_index_key(specifier)))
    }
}

struct GraphSource<'a> {
    document: &'a Value,
    // Existing peer bindings were made in the source importer's original scope.
    previous_importers: &'a Value,
    rules: manifest::Overrides<'a>,
    compatibility: crate::model::config::ResolutionCompatibility<'a>,
    same_overrides: bool,
    matches_configuration: bool,
    unchanged_rules: bool,
    tie_break: crate::OverrideTieBreak,
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
enum SiblingDeclarations {
    #[default]
    Unseen,
    Available,
    Enabled,
}

struct GraphSources<'a> {
    repair: bool,
    sibling_declarations: std::cell::Cell<SiblingDeclarations>,
    prefer_baseline: bool,
    registry: Option<&'a crate::RegistryMetadata>,
    inputs: [GraphSource<'a>; 4],
    final_rules: manifest::Overrides<'a>,
    unqualified_rules: manifest::Overrides<'a>,
    order: [usize; 4],
    candidates: std::cell::OnceCell<PackageCandidates<'a>>,
    artifact_candidates: std::cell::OnceCell<HashMap<ArtifactLocator, CandidateEntries<'a>>>,
    neutral_patches: patch::ManifestNeutralPatches,
    final_publications: std::cell::RefCell<published::PublicationProjectionCache>,
    catalogs: metadata::CatalogInterpretations<'a>,
    configuration: &'a crate::WorkspaceConfig,
    override_tie_break: crate::OverrideTieBreak,
}

impl<'a> GraphSources<'a> {
    fn accepts_pin_from(
        &self,
        name: &str,
        specifier: &str,
        reference: &str,
        metadata: &Value,
        source: &Value,
    ) -> bool {
        self.catalogs.accepts_pin_from(
            name,
            specifier,
            reference,
            metadata,
            source,
            self.configuration,
        )
    }

    fn snapshot_accepts_pin_from(
        &self,
        name: &str,
        specifier: &str,
        reference: &str,
        metadata: &Value,
        source: &Value,
    ) -> bool {
        crate::model::catalog::direct_snapshot_artifact_matches(
            source, name, specifier, reference, None,
        )
        .unwrap_or_else(|| self.accepts_pin_from(name, specifier, reference, metadata, source))
    }

    fn artifact_candidates(&self, specifier: &str) -> &[(usize, pin::SnapshotKey<&'a str>)] {
        let Some(locator) = ArtifactLocator::from_specifier(specifier) else {
            return &[];
        };
        self.artifact_candidates
            .get_or_init(|| {
                let mut index = HashMap::<_, Vec<_>>::new();
                for &(side, key) in self.candidates().values().flatten() {
                    if let Some((_, specifier)) = pin::package_parts(key.package().into_str())
                        && let Some(locator) = ArtifactLocator::from_specifier(specifier)
                    {
                        index.entry(locator).or_default().push((side, key));
                    }
                }
                for entries in index.values_mut() {
                    entries.sort_by_key(|(side, key)| {
                        (
                            *side == PUBLISHED,
                            !self.inputs[*side].compatibility.unchanged(key.as_str()),
                            self.order.iter().position(|n| n == side),
                            key.into_str(),
                        )
                    });
                }
                index
            })
            .get(&locator)
            .map_or(&[], Vec::as_slice)
    }

    fn registry_target<'b>(
        &'b self,
        name: &'b str,
        specifier: &'b str,
    ) -> Option<(&'b str, &'b str)> {
        self.catalogs
            .target_range(name, specifier, self.configuration)
    }
    fn registry_request(&self, name: &str, specifier: &str) -> Option<crate::RegistryRequest> {
        self.catalogs
            .registry_request(name, specifier, self.configuration)
    }

    fn authorized_patch(&self, key: &str, metadata: &Value) -> bool {
        self.desired_patch(key, metadata) == Ok(patch::hash_in_key(key))
    }

    fn desired_patch<'m>(
        &self,
        key: &str,
        metadata: &'m Value,
    ) -> Result<Option<&'m str>, patch::CompetingPatches> {
        patch::desired_hash(key, metadata, self.documents(), self.configuration)
    }

    fn documents(&self) -> [&'a Value; 4] {
        self.inputs.each_ref().map(|input| input.document)
    }

    fn candidates(&self) -> &PackageCandidates<'a> {
        self.candidates.get_or_init(|| {
            let mut candidates = PackageCandidates::new();
            for side in self.order {
                for key in graph::section(self.inputs[side].document, "snapshots")
                    .into_iter()
                    .flatten()
                    .map(|(k, _)| k.as_str())
                {
                    if !self.inputs[side].compatibility.accepts(key) {
                        continue;
                    }
                    let key = pin::SnapshotKey::from_record(key);
                    if let Some((name, _)) = pin::package_parts(key.package().into_str()) {
                        candidates.entry(name).or_default().push((side, key));
                    }
                }
            }
            for records in candidates.values_mut() {
                records.sort_by_key(|(side, key)| {
                    (
                        *side == PUBLISHED,
                        !self.inputs[*side].compatibility.unchanged(key.as_str()),
                    )
                });
            }
            candidates
        })
    }
}
