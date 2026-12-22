//! Merge branch graphs against a common ancestor and optional workspace settings.
mod alternatives;
mod workspace_selection;

use std::{borrow::Cow, collections::BTreeSet};

use serde_json::{Map, json};

use crate::{
    Conflict, ConflictKind, DocumentKind, Lockfile, LockfileError, MergeContext, MergeInput, Value,
    model::{config::ResolutionCompatibility, graph, manifest, pin, schema},
    peer,
};

/// The three inputs of a contextual merge, including the bootstrap graph selected
/// while loading the final workspace. Reuse this value when adding registry evidence.
#[derive(Debug, Clone, Copy)]
pub struct ContextualMerge<'a> {
    inputs: [MergeInput<'a>; 3],
    bootstrap: Option<usize>,
}

impl ContextualMerge<'_> {
    /// Merge these inputs against the supplied workspace.
    ///
    /// # Errors
    /// Returns the contextual errors described by [`crate::merge`].
    pub fn merge(&self, context: &MergeContext<'_>) -> Result<Lockfile, LockfileError> {
        self.merge_inner(context, Default::default(), self.selection(None))
    }

    fn selection<'a>(
        &self,
        accepts_fold: Option<&'a crate::FoldPublicationCheck<'a>>,
    ) -> crate::resolve::MergeSelection<'a> {
        crate::resolve::MergeSelection {
            bootstrap: self.bootstrap,
            accepts_fold,
        }
    }

    fn merge_inner(
        &self,
        context: &MergeContext<'_>,
        directories: crate::resolve::directories::Inputs<'_>,
        selection: crate::resolve::MergeSelection<'_>,
    ) -> Result<Lockfile, LockfileError> {
        match self.inputs {
            [
                MergeInput::Parsed(b),
                MergeInput::Parsed(o),
                MergeInput::Parsed(t),
            ] => crate::resolve::resolve([b, o, t], context, selection, directories),
            inputs => alternatives::resolve(inputs, context, selection, directories),
        }
    }

    /// Collect independent registry requests when the inputs have already been parsed.
    ///
    /// # Errors
    /// Returns the errors of [`Self::merge`]. An error other than missing registry evidence
    /// is reported on its own.
    pub fn merge_with_requests(
        &self,
        context: &MergeContext<'_>,
    ) -> Result<Lockfile, Vec<LockfileError>> {
        self.requests(context, Default::default(), true, self.selection(None))
    }

    /// Merge using effective manifests for linked directories outside the member set.
    /// Resolve local overrides from the absolute directory containing the output lockfile.
    /// The reader returns `None` for an absent directory in a sparse checkout.
    ///
    /// # Errors
    /// Propagates reader errors and the errors of [`Self::merge_with_requests`].
    pub fn merge_with_linked_manifests(
        &self,
        context: &MergeContext<'_>,
        lockfile_dir: &std::path::Path,
        read_linked: impl Fn(&str) -> Result<Option<Value>, LockfileError>,
    ) -> Result<Lockfile, Vec<LockfileError>> {
        self.merge_with_verified_subtrees(context, lockfile_dir, read_linked, None)
    }

    /// Merge with linked manifests and an optional publication check on subtree reuse.
    /// A rejected fold keeps the normally resolved graph for the caller's final validation.
    ///
    /// # Errors
    /// Propagates publication-check errors and the errors of [`Self::merge_with_linked_manifests`].
    pub fn merge_with_verified_subtrees(
        &self,
        context: &MergeContext<'_>,
        lockfile_dir: &std::path::Path,
        read_linked: impl Fn(&str) -> Result<Option<Value>, LockfileError>,
        accepts_fold: Option<&crate::FoldPublicationCheck<'_>>,
    ) -> Result<Lockfile, Vec<LockfileError>> {
        self.requests(
            context,
            crate::resolve::directories::Inputs {
                lockfile_dir: Some(lockfile_dir),
                read_linked: Some(&read_linked),
            },
            context.registry.is_some(),
            self.selection(accepts_fold),
        )
    }

    fn requests(
        &self,
        context: &MergeContext<'_>,
        directories: crate::resolve::directories::Inputs<'_>,
        collect: bool,
        selection: crate::resolve::MergeSelection<'_>,
    ) -> Result<Lockfile, Vec<LockfileError>> {
        match self.inputs {
            [
                MergeInput::Parsed(b),
                MergeInput::Parsed(o),
                MergeInput::Parsed(t),
            ] if collect => {
                crate::resolve::resolve_with_requests([b, o, t], context, selection, directories)
            }
            _ => self
                .merge_inner(context, directories, selection)
                .map_err(|error| vec![error]),
        }
    }
}

impl MergeContext<'_> {
    /// Validate Git's clean text merge and reuse compatible subtrees from
    /// the preferred parent. Pass the common ancestor, ours, and theirs in that order.
    /// A borrowed result preserves the original YAML.
    /// `None` means the candidate needs resolution from the three inputs.
    ///
    /// # Errors
    /// Returns a workspace or graph error when the candidate cannot be verified.
    pub fn resolve_candidate<'a>(
        &self,
        candidate: &'a Lockfile,
        [base, ours, theirs]: [&Lockfile; 3],
        read_linked: impl Fn(&str) -> Result<Option<Value>, LockfileError>,
    ) -> Result<Option<Cow<'a, Lockfile>>, LockfileError> {
        let parents = [ours, theirs];
        let Some(required) =
            self.witnessed_candidate(candidate, Some(base), parents, &read_linked)?
        else {
            return Ok(None);
        };
        let mut result = candidate.clone();
        let sources = match self.target {
            crate::MergeTarget::Ours => parents,
            crate::MergeTarget::Theirs => [parents[1], parents[0]],
        };
        if !self.fold_toward_target(&mut result, sources)? || !required.preserved(&result, parents)
        {
            return Ok(Some(Cow::Borrowed(candidate)));
        }
        result.validate_workspace(
            self.manifests,
            &BTreeSet::new(),
            self.configuration,
            self.patches,
            crate::ValidateOptions::default(),
            read_linked,
        )?;
        Ok(Some(Cow::Owned(result)))
    }

    /// Check a text merge against the final workspace and its parsed parents
    /// (ours, theirs). The caller still applies peer policy. A rejected candidate
    /// needs resolution from the original inputs.
    ///
    /// # Errors
    /// Returns a validation error for invalid project data or an unreadable linked manifest.
    pub fn accepts_candidate(
        &self,
        candidate: &Lockfile,
        parents: [&Lockfile; 2],
        read_linked: impl Fn(&str) -> Result<Option<Value>, LockfileError>,
    ) -> Result<bool, LockfileError> {
        Ok(self
            .witnessed_candidate(candidate, None, parents, read_linked)?
            .is_some())
    }

    fn witnessed_candidate(
        &self,
        candidate: &Lockfile,
        ancestor: Option<&Lockfile>,
        parents @ [ours, theirs]: [&Lockfile; 2],
        read_linked: impl Fn(&str) -> Result<Option<Value>, LockfileError>,
    ) -> Result<Option<crate::resolve::PeerSources>, LockfileError> {
        if self.configuration.resolution.has_pnpmfile()
            || !ours.same_document(theirs, DocumentKind::Environment)
            || !candidate.same_document(ours, DocumentKind::Environment)
        {
            return Ok(None);
        }
        let [doc, left, right] = crate::resolve::project_documents([candidate, ours, theirs])?;
        if !self.inherited_records((candidate, doc), [(ours, left), (theirs, right)]) {
            return Ok(None);
        }
        candidate.validate_workspace(
            self.manifests,
            &BTreeSet::new(),
            self.configuration,
            self.patches,
            crate::ValidateOptions::default(),
            read_linked,
        )?;
        // Required paths can appear or disappear even when neither parent
        // changed the snapshot itself.
        if !graph::optional_flags_match(doc)? {
            return Ok(None);
        }
        let Ok(required) = crate::resolve::PeerSources::adopted(ancestor, parents, candidate, self)
        else {
            // A clean text merge can still splice two incompatible file peers.
            // Ask the full resolver to report the conflicting source evidence.
            return Ok(None);
        };
        Ok(required.preserved(candidate, parents).then_some(required))
    }

    // A whole record can still carry an old pin. Check the rules of the
    // branch that supplied it, without invalidating unrelated dependencies.
    fn inherited_records(
        &self,
        (candidate, doc): (&Lockfile, &Value),
        parents: [(&Lockfile, &Value); 2],
    ) -> bool {
        let [_, ours, theirs] = self.configurations;
        let config = self.configuration;
        let final_rules = &manifest::Overrides::new(doc, config);
        let inputs = [(parents[0], ours), (parents[1], theirs)];
        let witnesses = inputs.map(|((lock, source), settings)| {
            let same_runner = !settings.changes_pnpm_version(config);
            let policy = ResolutionCompatibility::for_documents(settings, config, source, doc);
            let compatible =
                manifest::Overrides::new(source, settings).record_compatibility(final_rules);
            move |section: &str, key: &str, record: &Value| {
                same_runner
                    && source[section].get(key) == Some(record)
                    && (section != "snapshots" || candidate.same_project_peers(lock, key))
                    && policy.unchanged(key)
                    && compatible(key, record)
            }
        });
        if !["packages", "snapshots"].into_iter().all(|section| {
            graph::section(doc, section)
                .into_iter()
                .flatten()
                .all(|(key, record)| {
                    witnesses
                        .iter()
                        .any(|accepts| accepts(section, key, record))
                })
        }) {
            return false;
        }
        inherited_peer_scopes(
            (doc, config.resolution.workspace_root_peers),
            inputs
                .map(|((_, source), settings)| (source, settings.resolution.workspace_root_peers)),
            witnesses,
        )
    }

    /// Merge parsed locks and report independent registry requests from the same resolution phase together.
    /// The caller can supply the requested registry metadata in one pass. A workspace loaded
    /// by [`crate::MergeTarget`] can reuse its bootstrap selection through [`crate::ContextualMerge::merge_with_requests`].
    ///
    /// # Errors
    /// Returns the errors of [`crate::merge`]. A failure unrelated to missing
    /// registry metadata is reported on its own.
    pub fn merge_with_requests(
        &self,
        locks: [&Lockfile; 3],
    ) -> Result<Lockfile, Vec<LockfileError>> {
        ContextualMerge {
            inputs: locks.map(MergeInput::Parsed),
            bootstrap: None,
        }
        .merge_with_requests(self)
    }
}

// A text merge can retain a plugin's old peer via an unrelated
// alias. The same parent must witness both the consumer and the
// providers visible to it, including inherited workspace peers.
fn inherited_peer_scopes(
    target: (&Value, bool),
    parents: [(&Value, bool); 2],
    witnesses: [impl Fn(&str, &str, &Value) -> bool; 2],
) -> bool {
    let mut scratch = String::new();
    let doc = target.0;
    let snapshots = graph::section(doc, "snapshots");
    for (id, project) in graph::section(doc, "importers").into_iter().flatten() {
        let [scope, left, right] = [target, parents[0], parents[1]].map(|(source, inherit)| {
            std::cell::LazyCell::new(move || {
                peer::importer_scope(&source["importers"], id, inherit)
            })
        });
        let prior = [left, right];
        for group in schema::DEPENDENCY_GROUPS {
            for (alias, dep) in graph::section(project, group).into_iter().flatten() {
                let Some(locator) = pin::ImporterReference::from_record(dep)
                    .and_then(pin::ImporterReference::snapshot)
                else {
                    continue;
                };
                let Some((key, record)) =
                    schema::resolve_snapshot_record(alias, locator, snapshots, &mut scratch)
                else {
                    return false;
                };
                let names =
                    graph::peer_names(doc, &doc["packages"][key.package().as_str()], record);
                if names.is_empty() {
                    continue;
                }
                if !witnesses.iter().enumerate().any(|(side, accepts)| {
                    let source = parents[side].0;
                    source["importers"][id][group][alias]["version"] == dep["version"]
                        && accepts("snapshots", key.as_str(), record)
                        && schema::resolve_snapshot_record(
                            alias,
                            locator,
                            graph::section(source, "snapshots"),
                            &mut scratch,
                        )
                        .is_some_and(|(old, _)| old == key)
                        && names
                            .iter()
                            .all(|&name| prior[side].get(name) == scope.get(name))
                }) {
                    return false;
                }
            }
        }
    }
    true
}

/// Merge two branches using their common ancestor. With context, resolve pins and
/// peers against the final manifests and workspace settings. Without context,
/// apply independent changes and report reachable disagreements.
///
/// Pass parsed lockfiles or YAML slices. Contextual merges of raw YAML can recover
/// duplicate snapshot keys when every interpretation yields the same result.
///
/// # Errors
/// Returns [`LockfileError::Conflicts`] for incompatible branch edits, or
/// [`LockfileError::ResolutionRequired`] when the supplied evidence cannot select compatible pins or settings.
/// Malformed inputs and invalid dependency graphs also return errors.
pub fn merge<'a>(
    base: impl Into<MergeInput<'a>>,
    ours: impl Into<MergeInput<'a>>,
    theirs: impl Into<MergeInput<'a>>,
    context: Option<&crate::MergeContext<'_>>,
) -> Result<Lockfile, LockfileError> {
    let inputs = [base.into(), ours.into(), theirs.into()];
    if let Some(context) = context {
        return ContextualMerge {
            inputs,
            bootstrap: None,
        }
        .merge(context);
    }
    let parse = |input| match input {
        MergeInput::Parsed(lock) => Ok(Cow::Borrowed(lock)),
        MergeInput::Yaml(text) => Lockfile::parse(text).map(Cow::Owned),
    };
    let [b, o, t] = inputs;
    three_way(&*parse(b)?, &*parse(o)?, &*parse(t)?)
}

/// Three-way merge, with `base` as the common ancestor.
///
/// Equal changes and changes made by only one side are accepted. Catalog entries,
/// package metadata and patch records are atomic. Snapshot dependencies merge by
/// edge. Independent peer-context changes compose into checked instances using
/// versions already present in the inputs. Changed registry declarations are
/// checked against the combined resolution.
/// Graph records deleted by one side remain available until reachability pruning,
/// since the other side may add a new reference to an unchanged record.
/// No merged lockfile is returned when a reachable conflict remains.
fn three_way(
    base: &Lockfile,
    ours: &Lockfile,
    theirs: &Lockfile,
) -> Result<Lockfile, LockfileError> {
    #[cfg(feature = "bench-profile")]
    let _span = crate::profile::span("three_way_merge");
    let mut documents = std::collections::BTreeMap::new();
    let mut conflicts = Vec::new();
    for kind in [DocumentKind::Environment, DocumentKind::Project] {
        let mut context = Context {
            kind,
            conflicts: Vec::new(),
            peers: peer::Merger::from_locks(kind, [Some(base), Some(ours), Some(theirs)]),
        };
        let document = context.value(
            &mut Vec::new(),
            base.document(kind),
            ours.document(kind),
            theirs.document(kind),
        );
        if let Some(mut document) = document {
            // Deleting the last pin omits the group even when equality or
            // one-sided shortcuts adopted an entire importer/document. Keep
            // pre-existing explicit empty maps (and bootstrap layout) intact.
            if kind == DocumentKind::Project
                && let Some(importers) =
                    document.get_mut("importers").and_then(Value::as_object_mut)
            {
                let original_importers = base
                    .project()
                    .and_then(|doc| graph::section(doc, "importers"));
                for (path, importer) in importers.iter_mut().filter_map(|(path, importer)| {
                    importer.as_object_mut().map(|record| (path, record))
                }) {
                    let original = original_importers.and_then(|map| map.get(path));
                    importer.retain(|name, value| {
                        !graph::DEPENDENCIES.contains(&name.as_str())
                            || !value.as_object().is_some_and(Map::is_empty)
                            || !original
                                .and_then(|record| graph::section(record, name))
                                .is_some_and(|group| !group.is_empty())
                    });
                }
            }
            for (key, value) in context.peers.take_generated() {
                let snapshots = document
                    .as_object_mut()
                    .expect("document mapping")
                    .entry("snapshots")
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .expect("snapshots mapping");
                if let Some(existing) = snapshots.get(&key) {
                    if existing != &value {
                        context.conflicts.push(Conflict {
                            document: kind,
                            path: vec!["snapshots".into(), key],
                            kind: ConflictKind::BothChanged,
                            base: None,
                            ours: Some(existing.clone()),
                            theirs: Some(value),
                        });
                    }
                } else {
                    snapshots.insert(key, value);
                }
            }
            if schema::is_v13(&document) {
                context.peers.close_cycles(&mut document);
            }
            let policy = graph::Policy {
                workspace: None,
                patches: ours.merged_patch_policy(
                    documents
                        .get(&DocumentKind::Environment)
                        .map(std::sync::Arc::as_ref),
                ),
            };
            graph::complete(&mut document, kind, None, policy, &mut context.conflicts)?;
            if kind == DocumentKind::Project && context.conflicts.is_empty() {
                graph::refresh_merged_optional(
                    &mut document,
                    [ours, theirs].into_iter().filter_map(Lockfile::project),
                )?;
            }
            documents.insert(kind, std::sync::Arc::new(document));
        }
        conflicts.extend(context.conflicts);
    }
    if !conflicts.is_empty() {
        return Err(LockfileError::Conflicts(conflicts));
    }
    if documents.is_empty() {
        return Err(LockfileError::InvalidDocument(
            "merge deleted all lockfile documents".into(),
        ));
    }
    let mut merged = Lockfile::with_documents(documents, &[ours, theirs, base]);
    for kind in [DocumentKind::Environment, DocumentKind::Project] {
        merged.merge_peer_bindings(kind, [base, ours, theirs], false)?;
    }
    merged.rekey_merged_v13()?;
    Ok(merged)
}

struct Context<'a> {
    kind: DocumentKind,
    conflicts: Vec<Conflict>,
    peers: crate::peer::Merger<'a>,
}

fn graph_record(path: &[String]) -> bool {
    path.len() == 2 && ["packages", "snapshots"].contains(&path[0].as_str())
}

fn atomic(path: &[String]) -> bool {
    graph_record(path)
        || (path.len() == 4
            && path[0] == "importers"
            && graph::DEPENDENCIES.contains(&path[2].as_str()))
        || (path.len() == 3 && path[0] == "catalogs")
        || (path.len() == 2 && path[0] == "patchedDependencies")
}

impl Context<'_> {
    fn value(
        &mut self,
        path: &mut Vec<String>,
        base: Option<&Value>,
        ours: Option<&Value>,
        theirs: Option<&Value>,
    ) -> Option<Value> {
        if graph_record(path) && (ours.is_none() || theirs.is_none()) {
            return ours.or(theirs).cloned();
        }
        // Always visit graph maps, even when one map is unchanged. Otherwise a
        // deletion could remove an entry that a new importer still references.
        let graph_section =
            path.len() == 1 && ["packages", "snapshots"].contains(&path[0].as_str());
        let container = path.is_empty() || graph_section;
        let ordered = path.len() == 1 && path[0] == "overrides";
        let equal = |left: Option<&Value>, right: Option<&Value>| {
            if ordered {
                schema::same_ordered_mapping(left, right)
            } else {
                left == right
                    && (!path.is_empty()
                        || left
                            .zip(right)
                            .is_none_or(|(a, b)| schema::same_override_order(a, b)))
            }
        };
        if equal(ours, theirs) {
            return ours.cloned();
        }
        if !container {
            if equal(ours, base) {
                return theirs.cloned();
            }
            if equal(theirs, base) {
                return ours.cloned();
            }
        }
        if path.len() == 2
            && path[0] == "snapshots"
            && let Some(value) = self.peers.snapshot(&path[1], base, ours, theirs)
        {
            return value;
        }
        if path.len() == 4
            && path[0] == "importers"
            && graph::DEPENDENCIES.contains(&path[2].as_str())
            && let Some(value) = self.peers.dependency(&path[3], base, ours, theirs)
        {
            return Some(value);
        }
        // pnpm omits empty graph sections and importer dependency groups. Merge
        // missing mappings by entry so deleting the last pin composes with a sibling edit.
        let importer_group = path.len() == 3
            && path[0] == "importers"
            && graph::DEPENDENCIES.contains(&path[2].as_str());
        let empty;
        let (ours, theirs) =
            if (graph_section || importer_group) && (ours.is_none() || theirs.is_none()) {
                empty = json!({});
                (ours.or(Some(&empty)), theirs.or(Some(&empty)))
            } else {
                (ours, theirs)
            };
        let recurse = !atomic(path)
            && ours.is_some_and(Value::is_object)
            && theirs.is_some_and(Value::is_object)
            && base.is_none_or(Value::is_object);
        if recurse {
            let mut result = Map::new();
            let (left, right) = (
                ours.unwrap().as_object().unwrap(),
                theirs.unwrap().as_object().unwrap(),
            );
            let base_map = base.and_then(Value::as_object);
            let names = if ordered {
                override_keys(base_map, left, right)
            } else {
                // Keep the first parent's field order. The writer sorts graph sections.
                let right_only = right.keys().filter(|key| !left.contains_key(*key));
                let base_only = base_map
                    .into_iter()
                    .flat_map(Map::keys)
                    .filter(|key| !left.contains_key(*key) && !right.contains_key(*key));
                Some(
                    left.keys()
                        .chain(right_only)
                        .chain(base_only)
                        .cloned()
                        .collect(),
                )
            };
            let Some(names) = names else {
                self.conflicts.push(Conflict {
                    document: self.kind,
                    path: path.clone(),
                    kind: ConflictKind::BothChanged,
                    base: base.cloned(),
                    ours: ours.cloned(),
                    theirs: theirs.cloned(),
                });
                return ours.cloned();
            };
            for name in names {
                path.push(name.clone());
                let value = self.value(
                    path,
                    base.and_then(|v| v.get(&name)),
                    ours.and_then(|v| v.get(&name)),
                    theirs.and_then(|v| v.get(&name)),
                );
                path.pop();
                if let Some(value) = value {
                    result.insert(name, value);
                }
            }
            return (!importer_group || !result.is_empty()).then_some(Value::Object(result));
        }
        if equal(ours, base) {
            return theirs.cloned();
        }
        if equal(theirs, base) {
            return ours.cloned();
        }
        self.conflicts.push(Conflict {
            document: self.kind,
            path: path.clone(),
            kind: if base.is_some() && (ours.is_none() || theirs.is_none()) {
                ConflictKind::DeleteModify
            } else {
                ConflictKind::BothChanged
            },
            base: base.cloned(),
            ours: ours.cloned(),
            theirs: theirs.cloned(),
        });
        // Only an internal candidate used to identify unreachable graph conflicts.
        // Conflicted candidates never escape through the public API.
        ours.or(theirs).cloned()
    }
}

// Merge precedence among surviving base rules separately from insertions.
// A deletion still participates in the value merge so delete/modify conflicts surface.
fn override_keys(
    base: Option<&Map<String, Value>>,
    ours: &Map<String, Value>,
    theirs: &Map<String, Value>,
) -> Option<Vec<String>> {
    if ours.keys().eq(theirs.keys()) {
        return Some(ours.keys().cloned().collect());
    }
    let mut names = Vec::new();
    let mut indices = std::collections::HashMap::new();
    let parents = [ours, theirs].map(|map| {
        map.keys()
            .map(|key| {
                *indices.entry(key.as_str()).or_insert_with(|| {
                    names.push(key);
                    names.len() - 1
                })
            })
            .collect::<Vec<_>>()
    });
    let surviving = |key: &&String| ours.contains_key(*key) && theirs.contains_key(*key);
    let original: Vec<_> = base
        .into_iter()
        .flat_map(Map::keys)
        .filter(surviving)
        .map(|key| indices[key.as_str()])
        .collect();
    let anchors: BTreeSet<_> = original.iter().copied().collect();
    let [left, right] = parents.each_ref().map(|keys| {
        keys.iter()
            .copied()
            .filter(|k| anchors.contains(k))
            .collect::<Vec<_>>()
    });
    let order = if left == right || right == original {
        &left
    } else if left == original {
        &right
    } else {
        return None;
    };

    // Each inserted run keeps its neighbors. Leading and trailing runs stay
    // at their respective ends when the other parent reorders existing rules.
    let mut successors = vec![BTreeSet::new(); names.len()];
    let mut incoming = vec![0; names.len()];
    let mut precedes = |a: usize, b: usize| {
        if successors[a].insert(b) {
            incoming[b] += 1;
        }
    };
    for pair in order.windows(2) {
        precedes(pair[0], pair[1]);
    }
    for mut keys in parents {
        keys.retain(|k| anchors.contains(k) || base.is_none_or(|m| !m.contains_key(names[*k])));
        for pair in keys.windows(2) {
            if !anchors.contains(&pair[0]) || !anchors.contains(&pair[1]) {
                precedes(pair[0], pair[1]);
            }
        }
        if let Some((&first, &last)) = order.first().zip(order.last()) {
            if let Some(&prefix) = keys.iter().take_while(|k| !anchors.contains(k)).last() {
                precedes(prefix, first);
            }
            if let Some(&suffix) = keys
                .iter()
                .rev()
                .take_while(|k| !anchors.contains(k))
                .last()
            {
                precedes(last, suffix);
            }
        }
    }

    // Indices break unconstrained ties in parent order. A cycle means the
    // insertions and the chosen precedence cannot both be honored.
    let mut ready: BTreeSet<_> = (0..names.len()).filter(|&i| incoming[i] == 0).collect();
    let mut result = Vec::with_capacity(names.len());
    while let Some(i) = ready.pop_first() {
        result.push(names[i].clone());
        for &next in &successors[i] {
            incoming[next] -= 1;
            if incoming[next] == 0 {
                ready.insert(next);
            }
        }
    }
    (result.len() == names.len()).then_some(result)
}
