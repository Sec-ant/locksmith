//! Explain declaration constraints separately from choosing one admissible pin.
use std::collections::{BTreeMap, BTreeSet};

use super::{
    ChangeSet, ConvergeDecision, ConvergeOptions, DecisionKind, Selection, edges::Edge, shown,
};
use crate::{
    DependencyRange, DependencyVersion, RegistryMetadata, Value, WorkspaceConfig,
    model::{graph, graph::impact::Site, manifest, patch, pin, schema},
    resolve::published::{ExposedDependency, KnownDependencyRole, PublicationProjectionCache},
};

pub(super) struct Evidence<'a> {
    config: &'a WorkspaceConfig,
    pub(super) manifests: BTreeMap<&'a str, &'a Value>,
    docs: [&'a Value; 3],
    pub(super) required: BTreeMap<Vec<String>, (Vec<String>, String)>,
    labels: BTreeMap<(&'a str, &'a str), &'a Selection>,
    updates: &'a super::super::updates::Reasons<'a>,
    pub(super) keep: &'a BTreeSet<(String, String)>,
    registry: Option<&'a RegistryMetadata>,
    rules: manifest::Overrides<'a>,
    publications: PublicationProjectionCache,
}

impl ConvergeDecision {
    pub(super) fn new(
        path: Vec<String>,
        values: [Option<&str>; 3],
        kind: DecisionKind,
        reason: impl Into<String>,
    ) -> Self {
        let [baseline, installed, converged] = values.map(|s| s.map(shown));
        Self {
            kind,
            path,
            parent_decision: None,
            reason: reason.into(),
            baseline,
            installed,
            converged,
            alternatives: Vec::new(),
            limited: false,
        }
    }
}

impl<'a> Evidence<'a> {
    pub(super) fn new(
        docs: [&'a Value; 3],
        config: &'a WorkspaceConfig,
        inputs: ChangeSet<'a>,
        options: ConvergeOptions<'a>,
        selections: &'a [Selection],
        updates: &'a super::super::updates::Reasons<'a>,
    ) -> Self {
        Self {
            docs,
            required: Default::default(),
            config,
            manifests: inputs
                .manifests
                .iter()
                .filter_map(|m| Some((m.importer, m.after?)))
                .collect(),
            keep: inputs.keep_installed,
            updates,
            registry: options.registry,
            rules: manifest::Overrides::new(docs[2], config),
            publications: PublicationProjectionCache::with_patches(
                patch::ManifestNeutralPatches::from_recorded(config, options.patches, docs[2]),
            ),
            labels: selections
                .iter()
                .map(|s| ((s.importer.as_str(), s.name.as_str()), s))
                .collect(),
        }
    }

    fn declaration(&self, name: &str, spec: &'a str) -> (&'a str, Option<Vec<String>>) {
        let [base, installed, result] = self.docs;
        if let Some(catalog) = schema::catalog_name(spec) {
            let record = &result["catalogs"][catalog][name];
            let effective = record["specifier"]
                .as_str()
                .or_else(|| self.config.catalog_specifier(name, spec))
                .unwrap_or(spec);
            let cause = [base, installed]
                .iter()
                .any(|doc| &doc["catalogs"][catalog][name] != record)
                .then(|| vec!["catalogs".into(), catalog.into(), name.into()]);
            (effective, cause)
        } else {
            let cause = (result["overrides"][name] == spec && base["overrides"][name] != spec)
                .then(|| vec!["overrides".into(), name.into()]);
            (spec, cause)
        }
    }

    /// A test against the old pinned release establishes exclusion, never
    /// uniqueness of the selected release or its peer context.
    fn excludes(&self, alias: &str, spec: &str, before: &str) -> bool {
        let (target, range) = self.config.registry_request(alias, spec);
        let runner = self.config.runner_semantics();
        let Some((old_name, version)) = pin::package_parts(pin::package_key(before)) else {
            return false;
        };
        old_name == target
            && range != "*"
            && DependencyRange::parse(range, runner)
                .zip(DependencyVersion::parse(version, runner))
                .is_some_and(|(r, v)| !r.matches(&v))
    }

    pub(super) fn importer(
        &self,
        id: &str,
        name: &str,
        path: &[String],
        entries: [Option<&Edge<'a>>; 3],
        decisions: &mut Vec<ConvergeDecision>,
    ) -> Option<Vec<String>> {
        let values = entries.map(|edge| edge.map(|e| e.target.as_ref()));
        let specs = entries.map(|edge| edge.and_then(|e| e.specifier));
        let (effective, cause) = self.declaration(name, specs[2].unwrap_or_default());
        let excluded = values[0]
            .filter(|old| self.excludes(name, effective, old))
            .map(|old| {
                format!(
                    "The effective declaration {} excludes {}.",
                    shown(effective),
                    shown(pin::package_or_link(old))
                )
            });
        // A catalog can select a different release while every importer
        // still declares the same catalog reference.
        if specs[0] != specs[1] || specs[0] != specs[2] {
            let (kind, reason) = if specs[0] == specs[2] {
                (
                    DecisionKind::Restored,
                    "The baseline declaration still matches the workspace.".into(),
                )
            } else if let Some(reason) = &excluded {
                (DecisionKind::Required, reason.clone())
            } else if specs[2].is_none() {
                (
                    DecisionKind::Required,
                    "The final workspace no longer declares this dependency.".into(),
                )
            } else {
                (
                    DecisionKind::Required,
                    format!("The final workspace declares {}.", shown(effective)),
                )
            };
            let mut field = path.to_vec();
            field.push("specifier".into());
            decisions.push(ConvergeDecision::new(field, specs, kind, reason));
        }
        if values[0] == values[1] && values[0] == values[2] {
            return cause;
        }
        let mut field = path.to_vec();
        field.push("version".into());
        let decision = if self.keep.contains(&(id.into(), name.into())) {
            ConvergeDecision::new(
                field,
                values,
                DecisionKind::Choice,
                "An explicit request preserves the installed target.",
            )
        } else if let Some(reason) = self.updates.get(&(Site::Importer(id), name)) {
            ConvergeDecision::new(field, values, DecisionKind::Choice, reason.description())
        } else if let Some(selection) = self.labels.get(&(id, name)) {
            let kind = if selection.alternatives.len() > 1 {
                DecisionKind::Choice
            } else {
                DecisionKind::Unresolved
            };
            let mut decision = ConvergeDecision::new(field, values, kind, &selection.reason);
            decision.limited = selection.limited;
            decision.alternatives = selection.alternatives.iter().map(|s| shown(s)).collect();
            decision
        } else if values[0] == values[2] {
            ConvergeDecision::new(
                field,
                values,
                DecisionKind::Restored,
                "The baseline target satisfies the final declaration and retained provider context.",
            )
        } else if values[2].is_none() {
            ConvergeDecision::new(
                field,
                values,
                DecisionKind::Required,
                "The removed dependency has no remaining importer edge.",
            )
        } else if specs[0] == specs[2]
            && let Some(reason) = excluded
        {
            ConvergeDecision::new(field, values, DecisionKind::Required, reason)
        } else {
            let (package, range) = self.config.registry_request(name, effective);
            let selected = values[2]
                .map(pin::package_or_link)
                .and_then(pin::package_parts);
            let (kind, reason) = if selected == Some((package, range))
                && self.config.valid_version(range)
                && values[0].map(pin::package_or_link) != values[2].map(pin::package_or_link)
            {
                (DecisionKind::Required, "The declaration pins this release.")
            } else if entries[0].and_then(Edge::snapshot).map(pin::package_key)
                == entries[2].and_then(Edge::snapshot).map(pin::package_key)
                && entries[2].and_then(Edge::snapshot).is_some()
            {
                (
                    DecisionKind::Unresolved,
                    "The selected instance has a different peer or patch context.",
                )
            } else {
                (
                    DecisionKind::Unresolved,
                    "No alternative assignment was established for this target.",
                )
            };
            ConvergeDecision::new(field, values, kind, reason)
        };
        decisions.push(decision);
        cause
    }

    pub(super) fn snapshot(
        &mut self,
        key: &str,
        path: Vec<String>,
        entries: [Option<&Edge<'_>>; 3],
        scope: bool,
    ) -> ConvergeDecision {
        let values = entries.map(|edge| edge.map(|e| e.target.as_ref()));
        let release = pin::package_key(key);
        let peer = entries.iter().flatten().any(|edge| edge.peer);
        let name = path.last().expect("snapshot dependency");
        if values[1] == values[2]
            && values[0] != values[2]
            && let Some(&reason) = self.updates.get(&(Site::Snapshot(key), name))
        {
            return ConvergeDecision::new(path, values, reason.kind(), reason.description());
        }
        let mut reused =
            "Reused the baseline target in the accepted dependency closure.".to_owned();
        let mut unknown =
            "No verified parent declaration establishes whether the baseline target can be reused."
                .to_owned();
        if !peer && let Some(registry) = self.registry {
            if registry.manifest_unavailable(release) {
                unknown =
                    "The parent publication was unavailable. Retained the installed dependency."
                        .into();
            } else if registry.releases.contains_key(release) {
                let declared = self.publications.dependency(
                    (self.registry, self.config, &self.rules),
                    &self.docs[2]["packages"][release],
                    key,
                    name,
                    "The parent declaration is unavailable.",
                );
                if let Ok(declaration) = declared
                    && let KnownDependencyRole::Present(ExposedDependency::Ordinary {
                        group,
                        specifier,
                        peer_metadata: None,
                    }) = declaration.role
                    && let Some(edge) = entries[2].filter(|edge| edge.group == group)
                    && pin::range_accepts(name, &specifier, &edge.target, self.config)
                {
                    if values[0].is_some_and(|old| self.excludes(name, &specifier, old)) {
                        let reason = format!(
                            "The verified parent declaration {} excludes the baseline target.",
                            shown(&specifier)
                        );
                        return ConvergeDecision::new(path, values, DecisionKind::Required, reason);
                    }
                    reused = format!(
                        "The verified parent declaration {} accepts the baseline target.",
                        shown(&specifier)
                    );
                    unknown = format!(
                        "The verified parent declaration {} permits this target. The choice depends on the installed context.",
                        shown(&specifier)
                    );
                }
            }
        }
        let (kind, reason) = if values[0] == values[2] {
            (DecisionKind::Restored, reused)
        } else if scope {
            (
                DecisionKind::Required,
                "The peer must use the concrete provider selected in this workspace.".into(),
            )
        } else if peer {
            (DecisionKind::Unresolved,"The selected instance records this binding. No alternative peer assignment was established.".into())
        } else if values[0].map(pin::package_or_link) == values[2].map(pin::package_or_link) {
            (DecisionKind::Unresolved,"The installed and baseline instances of this child have different peer or patch contexts.".into())
        } else {
            (DecisionKind::Unresolved, unknown)
        };
        ConvergeDecision::new(path, values, kind, reason)
    }

    /// A patched artifact is a different instance of the same release. A
    /// matching semver range alone cannot authorize the old artifact.
    pub(super) fn patch_rule(&self, keys: [Option<&str>; 3]) -> Option<Vec<String>> {
        let (before, after) = (keys[0]?, keys[2]?);
        let release = pin::package_key(after);
        let [base, _, result] = self.docs;
        let hash = patch::hash_in_key(after);
        if release != pin::package_key(before)
            || patch::hash_in_key(before) == hash
            || base["patchedDependencies"] == result["patchedDependencies"]
            || patch::desired_hash(after, result, [result; 4], self.config) != Ok(hash)
        {
            return None;
        }
        let mut path = vec!["patchedDependencies".into()];
        if [base, result]
            .iter()
            .any(|doc| doc["patchedDependencies"].get(release).is_some())
        {
            path.push(release.to_owned());
        }
        Some(path)
    }

    /// A single unconditional override needs no inference about an unknown
    /// original declaration. Qualified or overlapping rules need more evidence.
    pub(super) fn override_change(
        &self,
        key: &str,
        name: &str,
        entries: [Option<&Edge<'_>>; 3],
    ) -> Option<Vec<String>> {
        let release = pin::package_key(key);
        let (owner, version) = pin::manifest_identity(release, &self.docs[2]["packages"][release])?;
        let rules = self.rules.relevant(name, owner, version);
        let [rule] = rules.as_slice() else {
            return None;
        };
        let spec = rule.value.as_str()?;
        (!rule.is_conditional()
            && self.docs[0]["overrides"][rule.selector] != spec
            && self.excludes(name, spec, &entries[0]?.target)
            && pin::range_accepts(name, spec, &entries[2]?.target, self.config))
        .then(|| vec!["overrides".into(), rule.selector.into()])
    }

    /// Look at the accepted consumer, even if that consumer is new and
    /// consequently has no matching edge in the old graph. Use the same
    /// forwarding and workspace exception checks as provider selection.
    pub(super) fn required_providers(
        &mut self,
        id: &str,
        root: &'a str,
        cause: &[String],
        bindings: &mut crate::resolve::DirectBindings<'_>,
    ) -> Option<Vec<String>> {
        let [base, _, doc] = self.docs;
        let package = &doc["packages"][pin::package_key(root)];
        let mut witness = None;
        for name in graph::peer_names(doc, package, &doc["snapshots"][root]) {
            let owner = if self.config.resolution.workspace_root_peers
                && super::super::importer_dependency(doc, id, name).is_none()
            {
                "."
            } else {
                id
            };
            let Some((group, entry)) = super::super::importer_dependency(doc, owner, name) else {
                continue;
            };
            let previous = &base["importers"][owner][group][name];
            let Some((old, new)) = previous["version"].as_str().zip(entry["version"].as_str())
            else {
                continue;
            };
            if old == new || previous["specifier"] != entry["specifier"] {
                continue;
            }
            let mut prior = BTreeMap::new();
            let Some((requester, range)) =
                super::super::manifest_changes::required_providers::required_by(
                    doc,
                    root,
                    name,
                    [old, new],
                    self.config,
                    bindings,
                    |key, child| {
                        prior.insert(child, key);
                    },
                )
            else {
                continue;
            };
            let reason = format!(
                "{} requires {} {}, which excludes {}.",
                shown(pin::package_key(requester)),
                shown(name),
                shown(range),
                shown(pin::package_key(old))
            );
            self.required
                .entry(vec![
                    "importers".into(),
                    owner.into(),
                    group.into(),
                    name.into(),
                ])
                .or_insert_with(|| (cause.to_vec(), reason));
            witness.get_or_insert_with(|| {
                let mut path = vec![graph::snapshot_key(
                    name,
                    new,
                    graph::section(doc, "snapshots"),
                )];
                let mut current = requester;
                path.push(current.into());
                while let Some(&parent) = prior.get(current) {
                    path.push(parent.into());
                    current = parent;
                }
                path.reverse();
                path
            });
        }
        witness
    }

    /// Follow a concrete importer provider, including a configured root
    /// provider. A nearer supplier on the incoming path takes precedence.
    pub(super) fn supplying_root(
        &self,
        id: &str,
        name: &str,
        entries: [Option<&Edge<'a>>; 3],
    ) -> Option<Vec<String>> {
        let selected = entries[2].filter(|edge| edge.peer)?;
        let final_doc = self.docs[2];
        let owner = |root: &str| {
            graph::DEPENDENCIES.into_iter().find_map(|group| {
                let record = &final_doc["importers"][root][group][name];
                let raw = record["version"].as_str()?;
                let target = if raw.starts_with("link:") {
                    crate::peer::root_provider(root, raw)
                } else {
                    graph::snapshot_key(name, raw, graph::section(final_doc, "snapshots"))
                };
                (selected.target == target
                    && record != &self.docs[0]["importers"][root][group][name])
                    .then(|| vec!["importers".into(), root.into(), group.into(), name.into()])
            })
        };
        owner(id).or_else(|| {
            (self.config.resolution.workspace_root_peers
                && id != "."
                && graph::DEPENDENCIES
                    .iter()
                    .all(|group| final_doc["importers"][id][*group].get(name).is_none()))
            .then(|| owner("."))
            .flatten()
        })
    }
}
