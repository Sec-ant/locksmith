//! Add published releases to the set of graph sources under final workspace policy.
mod hook_witness;
pub(crate) use hook_witness::{HookWitness, admits_source_record, hook_requires_dependency};

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashMap},
};

use indexmap::IndexMap;
use serde_json::{Map, json};

use super::MergeContext;
use crate::{
    LockfileError, RegistryMetadata, RegistryRequest, Value, WorkspaceConfig, model::graph,
    model::manifest, model::patch, model::pin, model::schema,
};
use crate::{
    model::catalog::accepts_pin, model::error::missing, model::patch::desired_hash,
    model::pin::reference,
};

/// The edges and peers pnpm resolves from a published manifest once the
/// workspace overrides apply.
#[derive(Default)]
struct PublishedDeclarations {
    /// Ordinary declarations by alias, in manifest order.
    ordinary: IndexMap<String, OrdinaryDeclaration>,
    /// Range and optionality by peer name.
    peers: BTreeMap<String, (String, bool)>,
    authored_peers: BTreeSet<String>,
}

struct OrdinaryDeclaration {
    group: &'static str,
    specifier: String,
    /// Authored selector provenance is independent of the recorded group.
    /// A native duplicate prod/optional edge uses the prod selector and
    /// optional storage; promoted peers retain peer provenance.
    authored_group: &'static str,
    /// Older native runners record the original peer instead of walking the promoted
    /// registry alias when the parent scope supplies it.
    supplied_peer: Option<(String, bool)>,
    overridden: bool,
}

impl PublishedDeclarations {
    /// An ordinary dependency of the same name supplies the peer itself.
    fn external_peers(&self) -> impl Iterator<Item = (&String, &(String, bool))> {
        self.peers
            .iter()
            .filter(|(name, _)| !self.ordinary.contains_key(*name))
    }
}

fn bundles(raw: &Value, name: &str) -> bool {
    raw.get("bundledDependencies")
        .or_else(|| raw.get("bundleDependencies"))
        .is_some_and(|v| v == true || v.as_array().is_some_and(|a| a.iter().any(|v| v == name)))
}

fn published_declarations(
    raw: &Value,
    key: &str,
    rules: &manifest::Overrides<'_>,
    config: &WorkspaceConfig,
) -> Result<PublishedDeclarations, LockfileError> {
    project_declarations(raw, key, rules, config, None)
}

fn declaration_entries<'a>(
    entries: &'a serde_json::Map<String, Value>,
    name: Option<&str>,
) -> impl Iterator<Item = (&'a String, &'a Value)> + use<'a> {
    let selected = name.and_then(|name| entries.get_key_value(name));
    let all = name.is_none().then_some(entries);
    selected.into_iter().chain(all.into_iter().flatten())
}

fn project_declarations(
    raw: &Value,
    key: &str,
    rules: &manifest::Overrides<'_>,
    config: &WorkspaceConfig,
    only: Option<&str>,
) -> Result<PublishedDeclarations, LockfileError> {
    // pnpm 9.15.1 removed a package's own name from its peer requirements.
    let exclude_self = config.runner_semantics().excludes_self_peer();
    // pnpm 12 before 12.17 used the promoted selector for an existing optional edge.
    let promotes_over_optional = manifest::promotes_over_optional(config);
    let native_duplicate = config.runner_semantics().native_resolver();
    let own_name = raw["name"].as_str();
    let ignores_optional = rules.optional_exclusion()?;
    let mut declarations = PublishedDeclarations::default();
    let mut removed_dependencies = BTreeSet::new();
    let mut removed_optional = BTreeSet::new();
    let mut effective_optional = BTreeSet::new();
    let mut removed_ordinary = BTreeSet::new();
    for group in ["dependencies", "optionalDependencies", "peerDependencies"] {
        let Some(entries) = raw.get(group) else {
            continue;
        };
        let entries = entries
            .as_object()
            .ok_or_else(|| missing(&[key, group], "expected a dependency mapping"))?;
        for (name, value) in declaration_entries(entries, only) {
            let value = value
                .as_str()
                .ok_or_else(|| missing(&[key, group, name], "expected a dependency selector"))?;
            if group == "peerDependencies" {
                declarations.authored_peers.insert(name.clone());
            }
            // Native transitive child extraction applies overrides to both
            // fields first, then takes the production selector and optional
            // flag when the name appears in both. Legacy/inferred policy
            // retains its previous optional-shadow interpretation.
            if !native_duplicate
                && group == "dependencies"
                && raw["optionalDependencies"].get(name).is_some()
            {
                removed_dependencies.insert(name.as_str());
                continue;
            }
            let replacement = rules.select(raw, name, value, Some(group))?;
            let spec = match replacement {
                Some(value) => rules.resolve(".", name, value)?,
                None => Some(Cow::Borrowed(value)),
            };
            let Some(mut spec) = spec else {
                if group != "peerDependencies" {
                    removed_ordinary.insert(name.as_str());
                }
                if group == "dependencies" || (native_duplicate && group == "optionalDependencies")
                {
                    removed_dependencies.insert(name.as_str());
                    if group == "optionalDependencies" {
                        declarations.ordinary.shift_remove(name);
                    }
                }
                continue;
            };
            let promoted = group == "peerDependencies"
                && replacement.is_some()
                && !manifest::valid_peer_range(&spec, config);
            // pnpm drops a same-name ordinary edge when ignoring an optional
            // dependency. The peer's original range then applies again.
            let restore_peer = promoted
                && (removed_optional.contains(name.as_str())
                    || !manifest::promotes_nonrange_peers(config));
            if restore_peer {
                spec = Cow::Borrowed(value);
            }
            if group == "peerDependencies" && (!promoted || restore_peer) {
                if (!exclude_self || own_name != Some(name))
                    && !effective_optional.contains(name.as_str())
                {
                    let optional = raw["peerDependenciesMeta"][name]["optional"] == true;
                    declarations
                        .peers
                        .insert(name.clone(), (spec.into_owned(), optional));
                }
                continue;
            }
            if group == "optionalDependencies" {
                if ignores_optional(name) {
                    removed_optional.insert(name.as_str());
                    if native_duplicate {
                        declarations.ordinary.shift_remove(name);
                    }
                    continue;
                }
                // Bundling removes the snapshot edge, but the declaration still applies.
                effective_optional.insert(name.as_str());
                if native_duplicate && let Some(ordinary) = declarations.ordinary.get_mut(name) {
                    if super::unresolvable_optional_release(group, &ordinary.specifier, config) {
                        declarations.ordinary.shift_remove(name);
                    } else {
                        ordinary.group = "optionalDependencies";
                    }
                    continue;
                }
                if super::unresolvable_optional_release(group, &spec, config) {
                    continue;
                }
            }
            if bundles(raw, name) {
                continue;
            }
            let authored_group = group;
            let group = if promoted {
                // Modern pnpm resolves optional declaration precedence
                // before attempting the release. A bundled or unresolvable
                // optional still suppresses a same-name promoted peer.
                if effective_optional.contains(name.as_str()) && !promotes_over_optional {
                    continue;
                }
                // Recent runners retain the authored peer metadata when a
                // promoted dependency itself supplies that peer. It remains
                // package metadata, not an external scope requirement.
                if manifest::records_fallback_peers(config)
                    && !effective_optional.contains(name.as_str())
                    && (!exclude_self || own_name != Some(name))
                {
                    declarations.peers.insert(
                        name.clone(),
                        (
                            value.to_owned(),
                            raw["peerDependenciesMeta"][name]["optional"] == true,
                        ),
                    );
                }
                if effective_optional.contains(name.as_str()) {
                    // Earlier native runners promote into the optional
                    // group rather than turning it into a required edge.
                    if super::unresolvable_optional_release("optionalDependencies", &spec, config) {
                        declarations.ordinary.shift_remove(name);
                        continue;
                    }
                    "optionalDependencies"
                } else {
                    "dependencies"
                }
            } else {
                group
            };
            declarations.ordinary.insert(
                name.clone(),
                OrdinaryDeclaration {
                    group,
                    authored_group,
                    supplied_peer: (promoted
                        && native_duplicate
                        && !manifest::records_fallback_peers(config)
                        && group == "dependencies"
                        && own_name != Some(name)
                        && pin::alias(&spec).is_some())
                    .then(|| {
                        (
                            value.to_owned(),
                            raw["peerDependenciesMeta"][name]["optional"] == true,
                        )
                    }),
                    specifier: spec.into_owned(),
                    overridden: replacement.is_some(),
                },
            );
        }
    }
    for (name, declaration) in &mut declarations.ordinary {
        // A removed sibling can change the surviving storage role even
        // when its own selector did not match a rule.
        declaration.overridden |= removed_ordinary.contains(name.as_str());
    }
    // Optional metadata alone can declare a peer without a selector.
    let fallback = manifest::records_fallback_peers(config);
    for (name, meta) in graph::section(raw, "peerDependenciesMeta")
        .into_iter()
        .flat_map(|entries| declaration_entries(entries, only))
    {
        if meta["optional"] == true {
            declarations.authored_peers.insert(name.clone());
        }
        // Bundled dependencies still supply the peer without a snapshot edge.
        let suppress_fallback = !fallback
            && raw["dependencies"].get(name).is_some()
            && !removed_dependencies.contains(name.as_str())
            && !removed_optional.contains(name.as_str());
        if meta["optional"] == true
            && raw["peerDependencies"].get(name).is_none()
            && (!exclude_self || own_name != Some(name))
            && !effective_optional.contains(name.as_str())
            && !suppress_fallback
            && !(manifest::removes_metadata_only_peers(config)
                && rules.select(raw, name, "*", Some("peerDependencies"))? == Some("-"))
        {
            declarations.peers.insert(name.clone(), ("*".into(), true));
        }
    }
    Ok(declarations)
}

pub(super) fn request(error: LockfileError, lookup: Option<RegistryRequest>) -> LockfileError {
    match error {
        LockfileError::ResolutionRequired { path, message, .. } => {
            LockfileError::ResolutionRequired {
                path,
                message,
                request: lookup.map(Box::new),
            }
        }
        _ => error,
    }
}

fn lookup(name: &str, spec: &str, config: &WorkspaceConfig) -> Option<RegistryRequest> {
    let spec = config.catalog_specifier(name, spec)?;
    RegistryRequest::version(
        name,
        config.registry_specifier(spec),
        config.runner_semantics(),
    )
}

pub(crate) fn need_version(
    path: &[&str],
    name: &str,
    spec: &str,
    config: &WorkspaceConfig,
    registry: Option<&RegistryMetadata>,
    reason: String,
) -> LockfileError {
    let lookup = lookup(name, spec, config);
    need_publication(path, lookup, config, registry, reason)
}

/// Resolve a registry tag only when an ordinary selector requires selection.
pub(crate) fn registry_tag<'a>(
    config: &WorkspaceConfig,
    name: &'a str,
    spec: &'a str,
) -> Option<(&'a str, &'a str)> {
    let (target, selector) = pin::alias(spec).unwrap_or((name, spec));
    (pin::is_dist_tag(selector)
        && !config.valid_registry_range(selector)
        && !config.valid_version(selector))
    .then_some((target, selector))
}

/// Registry tags require the exact release selected by the registry. A
/// matching package name alone cannot establish the chosen version.
pub(crate) fn selected_tag(
    registry: Option<&crate::RegistryMetadata>,
    config: &WorkspaceConfig,
    path: &[&str],
    name: &str,
    spec: &str,
) -> Result<Option<String>, LockfileError> {
    let Some((target, selector)) = registry_tag(config, name, spec) else {
        return Ok(None);
    };
    let selected = registry
        .and_then(|r| r.selected(target, selector))
        .ok_or_else(|| {
            need_version(
                path,
                name,
                spec,
                config,
                registry,
                format!("registry selection is needed to verify {spec}"),
            )
        })?;
    Ok(Some(format!("npm:{selected}")))
}

// A missing instance identifies its release even when a different peer
// binding or patch must be reconstructed from the original publication.
pub(crate) fn missing_locked(
    path: &[&str],
    key: &str,
    config: &WorkspaceConfig,
    registry: Option<&RegistryMetadata>,
) -> Option<LockfileError> {
    if registry.is_some_and(|r| r.releases.contains_key(pin::package_key(key))) {
        return None;
    }
    Some(need_publication(
        path,
        Some(RegistryRequest::manifest(key)?),
        config,
        registry,
        "missing locked release".into(),
    ))
}

pub(crate) fn need_publication(
    path: &[&str],
    lookup: Option<RegistryRequest>,
    config: &WorkspaceConfig,
    registry: Option<&RegistryMetadata>,
    reason: String,
) -> LockfileError {
    if lookup.is_some()
        && config.resolution.has_pnpmfile()
        && !registry.is_some_and(|r| r.hook_processed)
    {
        return missing(
            path,
            format!(
                "{reason}; the project's pnpmfile may rewrite published dependency declarations"
            ),
        );
    }
    request(missing(path, reason), lookup)
}

/// Shared publication projection for ordinary edge selection. Its output
/// already incorporates the runner's authored-group selector and stored group.
pub(super) fn effective_role(
    sources: &super::GraphSources<'_>,
    package: &Value,
    key: &str,
    name: &str,
    reason: &str,
) -> Result<KnownDependencyRole, LockfileError> {
    sources
        .final_publications
        .borrow_mut()
        .dependency(
            (
                sources.registry,
                sources.configuration,
                &sources.final_rules,
            ),
            package,
            key,
            name,
            reason,
        )
        .map(|value| value.role)
}

pub(super) fn original(
    sources: &super::GraphSources<'_>,
    package: &Value,
    key: &str,
    group: &str,
    name: &str,
    reason: &str,
) -> Result<Option<String>, LockfileError> {
    let key = sources
        .neutral_patches
        .publication_key(key)
        .ok_or_else(|| missing(&["snapshots", key, name], reason))?;
    declaration(
        sources.registry,
        sources.configuration,
        package,
        key,
        group,
        name,
        reason,
    )
}

fn declaration(
    registry: Option<&RegistryMetadata>,
    config: &WorkspaceConfig,
    package: &Value,
    key: &str,
    group: &str,
    name: &str,
    reason: &str,
) -> Result<Option<String>, LockfileError> {
    let instance = key;
    let key = pin::package_key(instance);
    let path = if group == "peerDependencies" {
        vec!["packages", key, group, name]
    } else {
        vec!["snapshots", key, name]
    };
    let raw = published_manifest(registry, config, package, instance, &path, reason)?;
    dependency_declaration(&raw, group, name, &path)
}

/// The same artifact must omit the edge and its peer metadata on both sides.
/// This can justify retaining an absence, never adding or rewriting an edge.
pub(crate) fn retains_omission(
    [base, donor]: [&Value; 2],
    [before, after]: [&manifest::Overrides<'_>; 2],
    [old, next]: [&str; 2],
    (parent, version): (&str, &str),
    name: &str,
) -> bool {
    let release = pin::package_key(old);
    if pin::package_key(next) != release
        || patch::hash_in_key(old) != patch::hash_in_key(next)
        || base["packages"][release]["resolution"] != donor["packages"][release]["resolution"]
    {
        return false;
    }
    if [(base, old), (donor, next)].into_iter().any(|(doc, key)| {
        doc["snapshots"].get(key).is_none()
            || graph::dependency(&doc["snapshots"][key], name).is_some()
            || doc["packages"][release]["peerDependencies"]
                .get(name)
                .is_some()
            || doc["packages"][release]["peerDependenciesMeta"]
                .get(name)
                .is_some()
    }) {
        return false;
    }
    let locator = release
        .strip_prefix(parent)
        .and_then(|tail| tail.strip_prefix('@'));
    let previous = before.relevant(name, parent, version);
    let current = after.relevant(name, parent, version);
    if locator.is_some_and(|spec| spec.starts_with("file:")) {
        return (!previous.is_empty() || !current.is_empty())
            && previous.iter().chain(&current).all(|rule| {
                rule.requires_authored_group() && !rule.excludes_group("optionalDependencies")
            });
    }
    // A new production-only override cannot introduce an undeclared
    // dependency. An earlier rule could have suppressed a required edge.
    locator == Some(version)
        && after.configuration().valid_version(version)
        && previous.is_empty()
        && !current.is_empty()
        && current
            .iter()
            .all(|rule| rule.requires_authored_group() && !rule.excludes_group("dependencies"))
}

/// Effective role of a declaration, as computed by the same publication
/// projection used for newly introduced releases.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum ExposedDependency {
    Peer(String, bool),
    Ordinary {
        group: &'static str,
        specifier: String,
        peer_metadata: Option<(String, bool)>,
    },
}

/// A role established by publication or installed evidence. Confirmed
/// absence is distinct from the caller having no decision/evidence.
pub(crate) enum KnownDependencyRole {
    Absent,
    Present(ExposedDependency),
}

impl From<Option<ExposedDependency>> for KnownDependencyRole {
    fn from(role: Option<ExposedDependency>) -> Self {
        match role {
            Some(role) => Self::Present(role),
            None => Self::Absent,
        }
    }
}

/// The shared projected role is authoritative even when a bound peer is
/// stored under snapshot dependencies. The override marker is separate from
/// the role's equality: identical effective declarations need not be edited
/// merely because their provenance changed.
pub(crate) struct EffectiveDependencyDeclaration {
    pub(crate) role: KnownDependencyRole,
    pub(crate) overridden: bool,
    /// The publication actually declared a peer, so its projected absence is evidence of removal.
    pub(crate) peer_metadata_authoritative: bool,
}

/// Distinguish ordinary local fallback from a peer supplied by the verified
/// instance binding. An unavailable opaque context is not evidence of absence.
pub(crate) fn verified_peer_binding(
    key: &str,
    name: &str,
    reference: Option<&str>,
    hashed_bindings: impl FnOnce() -> Option<BTreeMap<String, String>>,
) -> Result<bool, LockfileError> {
    let Some(reference) = reference else {
        return Ok(false);
    };
    let (actual, _) = crate::peer::canonical_binding(name, reference);
    let mismatch = || {
        missing(
            &["snapshots", key, name],
            "recorded peer edge differs from the verified binding",
        )
    };
    if let Some(bindings) = crate::peer::explicit_bindings(key) {
        let binding = bindings
            .get_key_value(name)
            .or_else(|| bindings.get_key_value(actual));
        match binding {
            None => Ok(false),
            Some((&target, &token))
                if crate::peer::token_matches(name, reference, target, token) =>
            {
                Ok(true)
            }
            Some(_) => Err(mismatch()),
        }
    } else {
        let bindings = hashed_bindings().ok_or_else(|| {
            missing(
                &["snapshots", key, name],
                "cannot verify the effective peer binding",
            )
        })?;
        match crate::peer::bound_reference(name, reference, |n| bindings.get(n).map(String::as_str))
        {
            None => Ok(false),
            Some(bound) => {
                let (actual, pin) = crate::peer::canonical_binding(name, reference);
                let (target, expected) = crate::peer::canonical_binding(name, &bound);
                if actual == target && crate::peer::same_binding(pin, expected, true) {
                    Ok(true)
                } else {
                    Err(mismatch())
                }
            }
        }
    }
}

/// A peer-supplied ordinary fallback retains the exact link target: the
/// suffix token is a derived identity, not the authoritative location.
pub(crate) fn verified_ordinary_peer_binding(
    key: &str,
    name: &str,
    specifier: &str,
    reference: Option<&str>,
    hashed_bindings: impl FnOnce() -> Option<BTreeMap<String, String>>,
) -> Result<bool, LockfileError> {
    let bound = verified_peer_binding(key, name, reference, hashed_bindings)?;
    if bound
        && specifier.starts_with("link:")
        && reference
            .is_some_and(|pin| !crate::model::workspace_links::same_link_target(specifier, pin))
    {
        return Err(missing(
            &["snapshots", key, name],
            "recorded link differs from the effective ordinary workspace target",
        ));
    }
    Ok(bound)
}

impl EffectiveDependencyDeclaration {
    pub(crate) fn check_peer_metadata(
        &self,
        baseline: Option<&Value>,
        package: &Value,
        instance: &str,
        name: &str,
    ) -> Result<(), LockfileError> {
        let expected = match &self.role {
            KnownDependencyRole::Present(ExposedDependency::Peer(range, optional)) => {
                Some((range, *optional))
            }
            KnownDependencyRole::Present(ExposedDependency::Ordinary { peer_metadata, .. }) => {
                peer_metadata
                    .as_ref()
                    .map(|(range, optional)| (range, *optional))
            }
            KnownDependencyRole::Absent => None,
        };
        let actual = package["peerDependencies"][name].as_str().map(|range| {
            (
                range,
                package["peerDependenciesMeta"][name]["optional"] == true,
            )
        });
        // An unchanged peer on the same recorded artifact can have separate
        // baseline evidence. Publication evidence never authorizes inventing
        // new peer metadata for an ordinary declaration.
        let same_recorded_peer = || {
            baseline.is_some_and(|old| {
                old["resolution"] == package["resolution"]
                    && old["peerDependencies"].get(name) == package["peerDependencies"].get(name)
                    && old["peerDependenciesMeta"].get(name)
                        == package["peerDependenciesMeta"].get(name)
            })
        };
        let retained = !self.peer_metadata_authoritative
            && expected.is_none()
            && matches!(
                self.role,
                KnownDependencyRole::Present(ExposedDependency::Ordinary { .. })
            )
            && same_recorded_peer();
        // pnpm records only optional:true, omitting metadata for required
        // peers. Keep other fields only when the same artifact witnesses them.
        let unexpected_metadata = package["peerDependenciesMeta"]
            .get(name)
            .is_some_and(|entry| match expected {
                None => true,
                Some((_, optional)) => {
                    (!optional || entry.as_object().is_none_or(|m| m.len() != 1))
                        && !same_recorded_peer()
                }
            });
        if (actual != expected.map(|(range, optional)| (range.as_str(), optional))
            || unexpected_metadata)
            && !retained
        {
            return Err(missing(
                &["snapshots", instance, name],
                "recorded peer metadata differs from the verified publication",
            ));
        }
        Ok(())
    }
}

/// Scoped to one immutable registry/rule context. Cache release-level roles,
/// but recheck each instance identity and locked artifact before using them.
#[derive(Default)]
pub(crate) struct PublicationProjectionCache {
    releases: HashMap<String, (Option<Value>, ReleaseProjection)>,
    neutral_patches: patch::ManifestNeutralPatches,
}

// Whole-release projection is reused on the normal path. If one declaration
// cannot be projected, narrow queries still evaluate the requested name under
// exactly the same rules, ignoring only entry-local errors for unrelated names.
enum ReleaseProjection {
    Complete(PublishedDeclarations),
    Individual(Value),
}

pub(crate) type PublicationContext<'a, 'b> = (
    Option<&'a RegistryMetadata>,
    &'a WorkspaceConfig,
    &'a manifest::Overrides<'b>,
);

/// The exact source instance and old/new edge for a historical tag.
pub(crate) struct TagHistory<'a> {
    pub path: [&'a str; 4],
    pub edges: [Option<(&'a str, &'a str)>; 2],
}

/// Previous instances of one release/patch identity. Exact instances take
/// precedence; after a peer-context change, every possible source must agree.
/// A different historical pin is never promoted into evidence by a lookup.
pub(crate) struct PriorInstances<'a> {
    document: &'a Value,
    tag_checks: std::cell::RefCell<HashMap<TagAgreement, bool>>,
    by_release: std::cell::OnceCell<HashMap<&'a str, Vec<(&'a str, &'a Value)>>>,
}
#[derive(Eq, Hash, PartialEq)]
struct TagAgreement {
    release: String,
    patch: Option<String>,
    dependency: String,
    group: String,
    selector: String,
    pin: String,
}

impl<'a> PriorInstances<'a> {
    pub(crate) fn new(document: &'a Value) -> Self {
        Self {
            document,
            tag_checks: Default::default(),
            by_release: Default::default(),
        }
    }

    pub(crate) fn sources<'b>(
        &'b self,
        key: &'b str,
    ) -> impl Iterator<Item = (&'a str, &'a Value)> + 'b {
        let exact = graph::section(self.document, "snapshots")
            .and_then(|m| m.get_key_value(key))
            .map(|(name, body)| (name.as_str(), body));
        let other = exact
            .is_none()
            .then(|| {
                self.by_release
                    .get_or_init(|| {
                        let mut index = HashMap::<_, Vec<_>>::new();
                        for (key, body) in graph::section(self.document, "snapshots")
                            .into_iter()
                            .flatten()
                        {
                            index
                                .entry(pin::package_key(key))
                                .or_default()
                                .push((key.as_str(), body));
                        }
                        index
                    })
                    .get(pin::package_key(key))
            })
            .flatten();
        exact.into_iter().chain(
            other
                .into_iter()
                .flatten()
                .copied()
                .filter(move |(old, _)| patch::hash_in_key(old) == patch::hash_in_key(key)),
        )
    }
}

impl PublicationProjectionCache {
    pub(crate) fn with_patches(neutral_patches: patch::ManifestNeutralPatches) -> Self {
        Self {
            neutral_patches,
            ..Default::default()
        }
    }
    pub(crate) fn publication_key<'a>(&self, instance: &'a str) -> Option<&'a str> {
        self.neutral_patches.publication_key(instance)
    }
    /// A historical tag selection remains authoritative only if the exact
    /// edge, artifact and projected ordinary declaration are unchanged.
    /// All convergence paths use this same witness contract.
    pub(crate) fn retains_tag(
        &mut self,
        context: PublicationContext<'_, '_>,
        after: &WorkspaceConfig,
        packages: (&Value, &Value),
        TagHistory {
            path: [instance, name, group, spec],
            edges,
        }: TagHistory<'_>,
        previous_bindings: impl FnOnce() -> Option<BTreeMap<String, String>>,
    ) -> bool {
        let (registry, before, _) = context;
        let Some((target, tag)) = registry_tag(after, name, spec) else {
            return false;
        };
        let [Some(old), Some(new)] = edges else {
            return false;
        };
        if old != new
            || new.0 != group
            || registry_tag(before, name, spec) != Some((target, tag))
            || before.resolution.has_pnpmfile()
            || registry.is_none_or(|r| {
                r.hook_processed || !r.releases.contains_key(pin::package_key(instance))
            })
            || packages.0["resolution"] != packages.1["resolution"]
            || !pin::version_from_pin(name, target, pin::package_key(new.1))
                .is_some_and(|v| after.valid_version(v))
        {
            return false;
        }
        self.dependency(
            context, packages.0, instance, name,
            "original declaration is needed to verify a retained tag",
        ).is_ok_and(|declaration| matches!(declaration.role, KnownDependencyRole::Present(ExposedDependency::Ordinary { group: prior, specifier, peer_metadata }) if prior == group && specifier == spec && (peer_metadata.is_none() || verified_peer_binding(instance,name,Some(old.1),previous_bindings).is_ok_and(|bound| !bound))))
    }

    pub(crate) fn retains_tag_from_baseline(
        &mut self,
        context: PublicationContext<'_, '_>,
        after: &WorkspaceConfig,
        prior: &PriorInstances<'_>,
        package: &Value,
        (path, edge): ([&str; 4], Option<(&str, &str)>),
        mut previous_bindings: impl FnMut(&str) -> Option<BTreeMap<String, String>>,
    ) -> bool {
        let [key, name, group, spec] = path;
        let release = pin::package_key(key);
        let mut verify = || {
            let mut sources = prior.sources(key).peekable();
            sources.peek().is_some()
                && sources.all(|(old, record)| {
                    self.retains_tag(
                        context,
                        after,
                        (&prior.document["packages"][release], package),
                        TagHistory {
                            path: [old, name, group, spec],
                            edges: [graph::dependency(record, name), edge],
                        },
                        || previous_bindings(old),
                    )
                })
        };
        if prior.document["snapshots"].get(key).is_some() {
            return verify();
        }
        let Some((recorded_group, pin)) = edge else {
            return false;
        };
        if recorded_group != group
            || prior.document["packages"][release]["resolution"] != package["resolution"]
        {
            return false;
        }
        // The caller keeps the baseline, registry and both rule configurations
        // fixed for this pass. After a suffix miss only the release, patch and
        // requested edge can change which historical sources agree.
        let agreement = TagAgreement {
            release: release.into(),
            patch: patch::hash_in_key(key).map(str::to_owned),
            dependency: name.into(),
            group: group.into(),
            selector: spec.into(),
            pin: pin.into(),
        };
        *prior
            .tag_checks
            .borrow_mut()
            .entry(agreement)
            .or_insert_with(verify)
    }

    pub(crate) fn dependency(
        &mut self,
        context: PublicationContext<'_, '_>,
        package: &Value,
        instance: &str,
        name: &str,
        reason: &str,
    ) -> Result<EffectiveDependencyDeclaration, LockfileError> {
        self.dependency_with_supplied_peer(context, package, instance, name, reason, |_| Ok(false))
    }

    pub(crate) fn dependency_with_supplied_peer(
        &mut self,
        (registry, config, rules): PublicationContext<'_, '_>,
        package: &Value,
        instance: &str,
        name: &str,
        reason: &str,
        supplied: impl FnOnce(&str) -> Result<bool, LockfileError>,
    ) -> Result<EffectiveDependencyDeclaration, LockfileError> {
        let path = ["snapshots", instance, name];
        let key = self
            .neutral_patches
            .publication_key(instance)
            .ok_or_else(|| missing(&path, reason))?;
        let integrity = package["resolution"].get("integrity");
        let projected = match self.releases.entry(key.to_owned()) {
            std::collections::hash_map::Entry::Occupied(entry) => {
                let (recorded, projected) = entry.into_mut();
                if recorded.as_ref() != integrity {
                    return Err(missing(
                        &path,
                        "published distribution integrity differs from the locked release",
                    ));
                }
                projected
            }
            std::collections::hash_map::Entry::Vacant(entry) => {
                let path = ["snapshots", key, name];
                let raw = published_manifest(registry, config, package, key, &path, reason)?;
                let projected = match published_declarations(&raw, key, rules, config) {
                    Ok(projected) => ReleaseProjection::Complete(projected),
                    Err(_) => ReleaseProjection::Individual(raw.into_owned()),
                };
                &mut entry.insert((integrity.cloned(), projected)).1
            }
        };
        let individual;
        let projected = match projected {
            ReleaseProjection::Complete(projected) => projected,
            ReleaseProjection::Individual(raw) => {
                individual = project_declarations(raw, key, rules, config, Some(name))?;
                &individual
            }
        };
        let mut role = projected.role(name);
        if let Some(ExposedDependency::Ordinary {
            specifier,
            peer_metadata,
            ..
        }) = &mut role
            && let Some(original) = projected.ordinary[name].supplied_peer.as_ref()
            && supplied(specifier)?
        {
            *peer_metadata = Some(original.clone());
        }
        Ok(EffectiveDependencyDeclaration {
            role: role.into(),
            peer_metadata_authoritative: projected.authored_peers.contains(name),
            overridden: projected
                .ordinary
                .get(name)
                .is_some_and(|decl| decl.overridden),
        })
    }
}

impl PublishedDeclarations {
    fn role(&self, name: &str) -> Option<ExposedDependency> {
        if let Some(declaration) = self.ordinary.get(name) {
            Some(ExposedDependency::Ordinary {
                group: declaration.group,
                specifier: declaration.specifier.clone(),
                peer_metadata: self.peers.get(name).cloned(),
            })
        } else {
            self.peers
                .get(name)
                .map(|(range, optional)| ExposedDependency::Peer(range.clone(), *optional))
        }
    }
}

/// Reconstruct the final declaration role from the same publication used
/// for registry expansion.
pub(super) fn exposed_peer(
    sources: &super::GraphSources<'_>,
    package: &Value,
    key: &str,
    name: &str,
) -> Result<KnownDependencyRole, LockfileError> {
    let instance = key;
    let key = pin::package_key(instance);
    let verified = sources.neutral_patches.publication_key(instance).ok_or_else(|| missing(&["packages",key,"peerDependencies",name],"original peer declaration is required after removing an ordinary optional dependency"))?;
    let raw = published_manifest(
        sources.registry,
        sources.configuration,
        package,
        verified,
        &["packages", key, "peerDependencies", name],
        "original peer declaration is required after removing an ordinary optional dependency",
    )?;
    Ok(
        published_declarations(&raw, key, &sources.final_rules, sources.configuration)?
            .role(name)
            .into(),
    )
}

/// Compare publication roles under both rule/runner contexts once per
/// affected release. Each locked edge must still select its own witness and
/// resolve its pin in its own provider scope.
pub(super) struct PublishedRoleTransitions {
    before: PublishedDeclarations,
    after: PublishedDeclarations,
    optional: BTreeSet<String>,
    peers: BTreeSet<String>,
}

impl PublishedRoleTransitions {
    pub(super) fn load(
        sources: &super::GraphSources<'_>,
        side: usize,
        package: &Value,
        key: &str,
        name: &str,
    ) -> Result<Self, LockfileError> {
        let instance = key;
        let key = pin::package_key(instance);
        let path = ["snapshots", instance, name];
        let verified = sources.neutral_patches.publication_key(instance).ok_or_else(|| missing(&path,"original dependency declaration is needed to project the final workspace rules"))?;
        let raw_after = published_manifest(
            sources.registry,
            sources.configuration,
            package,
            verified,
            &path,
            "original dependency declaration is needed to project the final workspace rules",
        )?;
        // Preserve the precise edge diagnostic for malformed input before
        // computing release-wide projections.
        for group in ["optionalDependencies", "peerDependencies"] {
            dependency_declaration(&raw_after, group, name, &path)?;
        }
        let source = &sources.inputs[side].rules;
        let raw_before = published_manifest(
            sources.registry,
            source.configuration(),
            package,
            verified,
            &path,
            "original dependency declaration is required to project the source policy",
        )?;
        let before = published_declarations(&raw_before, key, source, source.configuration())?;
        let after =
            published_declarations(&raw_after, key, &sources.final_rules, sources.configuration)?;
        let declared_names = |group| -> BTreeSet<String> {
            [&raw_before, &raw_after]
                .into_iter()
                .flat_map(|raw| graph::section(raw, group).into_iter().flatten())
                .map(|(name, _)| name.clone())
                .collect()
        };
        Ok(Self {
            before,
            after,
            optional: declared_names("optionalDependencies"),
            peers: declared_names("peerDependencies")
                .into_iter()
                .chain(
                    [&raw_before, &raw_after]
                        .into_iter()
                        .flat_map(|raw| {
                            graph::section(raw, "peerDependenciesMeta")
                                .into_iter()
                                .flatten()
                        })
                        .filter(|(_, meta)| meta["optional"] == true)
                        .map(|(name, _)| name.clone()),
                )
                .collect(),
        })
    }

    pub(super) fn transition(
        &self,
        name: &str,
        recorded_group: Option<&str>,
    ) -> Option<KnownDependencyRole> {
        let before = self.before.role(name);
        let after = self.after.role(name);
        if !self.optional.contains(name) && !self.peers.contains(name) {
            // A removed production override can make an authored required edge
            // disappear entirely. Restore that edge when its final role reappears.
            return (recorded_group.is_none() && before.is_none() && after.is_some())
                .then(|| after.into());
        }
        // Only a recorded promoted edge needs role recovery when its role
        // is otherwise unchanged: ordinary repair cannot find its authored
        // declaration. An authored ordinary optional must retain its locked
        // compatible pin, even when the manifest also declared a peer.
        let ordinary_peer_role = self.after.ordinary.get(name).is_some_and(|declaration| {
            declaration.authored_group == "peerDependencies"
                && recorded_group == Some(declaration.group)
        });
        let external_peer_role = matches!(after, Some(ExposedDependency::Peer(..)));
        (before != after || ordinary_peer_role || external_peer_role).then(|| after.into())
    }

    pub(super) fn retains_optional_omission(
        &self,
        name: &str,
        recorded_group: Option<&str>,
    ) -> bool {
        recorded_group.is_none()
            && self.optional.contains(name)
            && !self.peers.contains(name)
            && [self.before.role(name), self.after.role(name)]
                .into_iter()
                .all(|role| {
                    matches!(
                        role,
                        Some(ExposedDependency::Ordinary {
                            group: "optionalDependencies",
                            peer_metadata: None,
                            ..
                        })
                    )
                })
    }

    /// Keep a compatible locked ordinary optional pin as a preference even
    /// when its range changes. The resolver validates the final selector.
    pub(super) fn prefers_recorded_pin(&self, name: &str, recorded_group: Option<&str>) -> bool {
        self.retains_promoted_pin(name, recorded_group)
            || (recorded_group == Some("optionalDependencies")
                && [self.before.role(name), self.after.role(name)]
                    .into_iter()
                    .all(|role| {
                        matches!(
                            role,
                            Some(ExposedDependency::Ordinary {
                                group: "optionalDependencies",
                                ..
                            })
                        )
                    }))
    }

    /// A promoted ordinary edge with the same authored group and selector
    /// retains its prior pin preference, even if its fallback peer metadata
    /// changes. The resolver still verifies that pin in the final policy.
    pub(super) fn retains_promoted_pin(&self, name: &str, recorded_group: Option<&str>) -> bool {
        self.before
            .ordinary
            .get(name)
            .zip(self.after.ordinary.get(name))
            .is_some_and(|(before, after)| {
                before.authored_group == "peerDependencies"
                    && after.authored_group == "peerDependencies"
                    && before.group == after.group
                    && before.specifier == after.specifier
                    && recorded_group == Some(after.group)
            })
    }
}

/// Metadata can record a local peer fallback even though the ordinary edge
/// supplies that dependency. Export only external peer requirements when
/// installing a newly materialized publication.
pub(super) fn external_requirements(
    sources: &super::GraphSources<'_>,
    doc: &Value,
    key: &str,
    mut names: BTreeSet<String>,
) -> Result<BTreeSet<String>, LockfileError> {
    if names.is_empty() {
        return Ok(names);
    }
    let release = pin::package_key(key);
    let raw = published_manifest(
        sources.registry,
        sources.configuration,
        &doc["packages"][release],
        // This call is restricted to registry-projected records, not a
        // preexisting patched input. Its recorded declarations originate in
        // this exact release manifest, irrespective of the instance key.
        release,
        &["packages", release, "peerDependencies"],
        "published declarations are required to identify external peer requirements",
    )?;
    let declarations =
        published_declarations(&raw, release, &sources.final_rules, sources.configuration)?;
    names.retain(|name| !declarations.ordinary.contains_key(name));
    Ok(names)
}

fn verified_publication<'a>(
    registry: Option<&'a RegistryMetadata>,
    config: &WorkspaceConfig,
    package: &Value,
    key: &str,
    path: &[&str],
    reason: &str,
) -> Result<&'a crate::model::registry::Publication, LockfileError> {
    require_unpatched(key, path, reason)?;
    let key = pin::package_key(key);
    let lookup = if !config.resolution.has_pnpmfile() || registry.is_some_and(|r| r.hook_processed)
    {
        RegistryRequest::manifest(key)
    } else {
        None
    };
    let publication = lookup
        .as_ref()
        .and_then(|_| registry?.releases.get(key))
        .ok_or_else(|| {
            if registry.is_some_and(|r| r.manifest_unavailable(key)) {
                missing(path, "required publication manifest is unavailable")
            } else {
                request(missing(path, reason), lookup)
            }
        })?;
    if package["resolution"].get("integrity") != publication.resolution.get("integrity") {
        return Err(missing(
            path,
            "published distribution integrity differs from the locked release",
        ));
    }
    Ok(publication)
}

pub(super) fn frozen_file_declaration(
    registry: Option<&RegistryMetadata>,
    rules: &manifest::Overrides<'_>,
    package: &Value,
    key: &str,
    group: &'static str,
    name: &str,
    neutral_patches: &patch::ManifestNeutralPatches,
) -> Result<Option<(&'static str, String)>, LockfileError> {
    let path = &["snapshots", key, name];
    let reason = "the original dependency range is needed to check competing local overrides";
    let config = rules.configuration();
    let release = neutral_patches
        .publication_key(key)
        .ok_or_else(|| missing(path, reason))?;
    let publication = verified_publication(registry, config, package, release, path, reason)?;
    let raw = registry
        .and_then(|r| r.original_manifest(release, publication))
        .ok_or_else(|| missing(path, reason))?;
    // Storage and selection can differ. In particular, pnpm can store a
    // production selector under optionalDependencies. A bound peer can also
    // occupy an ordinary snapshot edge without an ordinary declaration.
    let projected = project_declarations(raw, release, rules, config, Some(name))?;
    let authored = match projected.ordinary.get(name) {
        Some(edge) if edge.group == group => edge.authored_group,
        None if group == "dependencies"
            && package["peerDependencies"].get(name).is_some()
            && projected.peers.contains_key(name) =>
        {
            "peerDependencies"
        }
        _ => return Ok(None),
    };
    Ok(dependency_declaration(raw, authored, name, path)?.map(|spec| (authored, spec)))
}

fn published_manifest<'a>(
    registry: Option<&'a RegistryMetadata>,
    config: &WorkspaceConfig,
    package: &Value,
    key: &str,
    path: &[&str],
    reason: &str,
) -> Result<Cow<'a, Value>, LockfileError> {
    let publication = verified_publication(registry, config, package, key, path, reason)?;
    let raw = if registry.is_some_and(|r| r.hook_processed) {
        Cow::Borrowed(&publication.manifest)
    } else {
        config.extend_manifest(&publication.manifest)?
    };
    Ok(raw)
}

fn require_unpatched(key: &str, path: &[&str], reason: &str) -> Result<(), LockfileError> {
    if patch::hash_in_key(key).is_some() {
        return Err(missing(path, reason));
    }
    Ok(())
}

fn dependency_declaration(
    raw: &Value,
    group: &str,
    name: &str,
    path: &[&str],
) -> Result<Option<String>, LockfileError> {
    let Some(entries) = raw.get(group) else {
        return Ok(None);
    };
    let entries = entries
        .as_object()
        .ok_or_else(|| missing(path, "invalid published dependency declaration"))?;
    entries
        .get(name)
        .map(|v| {
            v.as_str()
                .map(str::to_owned)
                .ok_or_else(|| missing(path, "invalid published dependency declaration"))
        })
        .transpose()
}

pub(super) fn catalog_version<'a>(
    registry: Option<&'a RegistryMetadata>,
    (actual, range): (&str, &str),
) -> Option<&'a str> {
    registry?
        .selected_direct(actual, range)?
        .rsplit_once('@')
        .map(|(_, v)| v)
}

fn check_publication_hooks(
    doc: &Value,
    config: &WorkspaceConfig,
    registry: &RegistryMetadata,
) -> Result<(), LockfileError> {
    if (config.resolution.has_pnpmfile() || doc.get("pnpmfileChecksum").is_some())
        && !registry.hook_processed
    {
        return Err(missing(
            &["pnpmfileChecksum"],
            "new releases require the project's effective hook output",
        ));
    }
    Ok(())
}

// Package metadata and the declared selectors come from the publication. Neither
// requires selecting a version for a child.
fn project_package(
    key: &str,
    registry: &RegistryMetadata,
    config: &WorkspaceConfig,
    rules: &manifest::Overrides<'_>,
    locked: Option<&Value>,
) -> Result<(Value, PublishedDeclarations), LockfileError> {
    let publication = &registry.releases[key];
    let raw = if registry.hook_processed {
        Cow::Borrowed(&publication.manifest)
    } else {
        config.extend_manifest(&publication.manifest)?
    };
    let declarations = published_declarations(&raw, key, rules, config)?;
    let mut package = package_record(&raw, &publication.resolution, &declarations);
    if locked.is_some_and(|locked| !matches_publication(locked, &mut package, &raw)) {
        return Err(missing(
            &["packages", key],
            "published manifest differs from the locked package",
        ));
    }
    Ok((package, declarations))
}

pub(crate) fn locked_record(
    doc: &Value,
    config: &WorkspaceConfig,
    rules: &manifest::Overrides<'_>,
    registry: &RegistryMetadata,
    section: &str,
    key: &str,
) -> Result<Option<Value>, LockfileError> {
    check_publication_hooks(doc, config, registry)?;
    let release = pin::package_key(key);
    let (package, declarations) = project_package(
        release,
        registry,
        config,
        rules,
        doc["packages"].get(release),
    )?;
    if section == "packages" {
        return Ok(Some(package));
    }
    if !declarations.ordinary.is_empty() {
        return Ok(None);
    }
    // A leaf's explicit peer bindings identify its snapshot without resolving
    // the rest of the graph. Hashed and transitive scopes need the resolver.
    let hash = desired_hash(key, doc, [doc; 4], config).map_err(|_| {
        missing(
            &["patchedDependencies", release],
            "competing patch selectors",
        )
    })?;
    Ok(peer_only_snapshot(key, &declarations, hash))
}

fn peer_only_snapshot(
    key: &str,
    declarations: &PublishedDeclarations,
    hash: Option<&str>,
) -> Option<Value> {
    let mut bindings = crate::peer::explicit_bindings(key)?;
    if crate::model::patch::checked_hash_in_key(key).ok()? != hash {
        return None;
    }
    let mut result = json!({});
    for (name, (range, optional)) in &declarations.peers {
        let Some(version) = bindings.remove(name.as_str()) else {
            if *optional {
                continue;
            } else {
                return None;
            }
        };
        if !pin::matches_version(range, Some(pin::package_key(version))) {
            return None;
        }
        let group = if *optional {
            "optionalDependencies"
        } else {
            "dependencies"
        };
        result[group][name] = json!(version);
    }
    bindings.is_empty().then_some(result)
}

// Only reachable gaps may use manifest evidence. A range selected from the
// registry can also supply a snapshot for a new dependency.
fn required_releases<'r>(
    registry: &'r RegistryMetadata,
    repair: Option<&Value>,
    context: &MergeContext<'_>,
    rules: &manifest::Overrides<'_>,
    metadata: &Value,
) -> Result<BTreeMap<&'r String, bool>, LockfileError> {
    let mut keys: BTreeMap<_, bool> = registry
        .selected_releases()
        .map(|key| (key, true))
        .collect();
    let Some(doc) = repair.filter(|_| keys.len() < registry.releases.len()) else {
        return Ok(keys);
    };
    let config = context.configuration;
    let mut visited = std::collections::HashSet::new();
    let mut pending = Vec::new();
    for (id, manifest) in context.manifests {
        if let Some(record) = doc["importers"].get(id) {
            let declared = manifest::declarations(manifest, rules, id)?;
            pending.extend(
                graph::references(
                    record,
                    crate::DocumentKind::Project,
                    "importers",
                    id,
                    true,
                    &mut Vec::new(),
                )
                .into_iter()
                .filter(|(group, name, reference)| {
                    !schema::DEPENDENCY_GROUPS.contains(group)
                        || declared.get(*name).is_some_and(|(_, spec)| {
                            let recorded = record[*group][*name]["specifier"].as_str();
                            recorded == Some(spec.as_ref())
                                || config.catalog_specifier(name, spec).is_some_and(|range| {
                                    pin::retains_declared_release(
                                        name, spec, range, reference, recorded, config,
                                    )
                                })
                                || spec.starts_with("catalog:")
                                    && accepts_pin(name, spec, reference, metadata, config)
                        })
                }),
            );
        }
    }
    while let Some((_, name, reference)) = pending.pop() {
        let Some(locator) = pin::SnapshotLocator::from_raw(reference) else {
            continue;
        };
        let key = graph::repair_snapshot_key(name, locator, doc);
        if visited.contains(&key) {
            continue;
        }
        let package = key.package();
        let release = package.as_str();
        let snapshot = doc["snapshots"].get(key.as_str());
        if (snapshot.is_none() || doc["packages"].get(release).is_none())
            && let Some((release, _)) = registry.releases.get_key_value(release)
        {
            *keys.entry(release).or_default() |= snapshot.is_none();
        }
        if let Some(snapshot) = snapshot {
            pending.extend(graph::references(
                snapshot,
                crate::DocumentKind::Project,
                "snapshots",
                key.as_str(),
                false,
                &mut Vec::new(),
            ));
        }
        visited.insert(key);
    }
    Ok(keys)
}

pub(super) fn records(
    context: &MergeContext<'_>,
    metadata: &Value,
    catalogs: &super::metadata::CatalogInterpretations<'_>,
    docs: [&Value; 3],
    order: [usize; 3],
    repair: Option<&Value>,
    additional: Option<&mut Vec<LockfileError>>,
) -> Result<Value, LockfileError> {
    let Some(registry) = context.registry.filter(|r| !r.releases.is_empty()) else {
        return Ok(Value::Null);
    };
    let config = context.configuration;
    let rules = manifest::Overrides::new(metadata, config);
    let keys = required_releases(registry, repair, context, &rules, metadata)?;
    if keys.is_empty() {
        return Ok(Value::Null);
    }
    check_publication_hooks(metadata, config, registry)?;
    let reuse_target = std::cell::OnceCell::new();
    let mut output = json!({"packages":{},"snapshots":{}});
    let mut releases = Vec::new();
    let mut needed = BTreeSet::new();
    for (key, needs_snapshot) in keys {
        let publication = &registry.releases[key];
        if docs
            .iter()
            .filter_map(|doc| doc["packages"][key]["resolution"].get("integrity"))
            .any(|integrity| Some(integrity) != publication.resolution.get("integrity"))
        {
            return Err(missing(
                &["packages", key, "resolution", "integrity"],
                "published distribution integrity differs from the locked release",
            ));
        }
        let (package, declarations) = project_package(
            key,
            registry,
            config,
            &rules,
            repair.and_then(|doc| doc["packages"].get(key)),
        )?;
        output["packages"][key] = package;
        if needs_snapshot {
            let hash = desired_hash(
                key,
                metadata,
                [docs[0], docs[1], docs[2], &Value::Null],
                config,
            )
            .map_err(|_| missing(&["patchedDependencies", key], "competing patch selectors"))?;
            let instance = hash.map_or_else(|| key.clone(), |h| format!("{key}(patch_hash={h})"));
            // A version selection identifies the release; it need not rebuild a
            // snapshot already witnessed under the target resolution policy.
            if let Some(doc) = repair
                && let Some(snapshot) = doc["snapshots"].get(&instance)
                && *reuse_target.get_or_init(|| {
                    context.configurations[context.target.index()] == config
                        && super::metadata::check_repair_configuration(doc, metadata, config)
                            .is_ok()
                })
            {
                output["snapshots"][instance] = snapshot.clone();
                continue;
            }
            for (name, spec) in declarations
                .ordinary
                .iter()
                .map(|(n, declaration)| (n, &declaration.specifier))
                .chain(declarations.external_peers().map(|(n, (s, _))| (n, s)))
            {
                if let Some(request) = catalogs.registry_request(name, spec, config) {
                    needed.insert(request.name().to_owned());
                }
            }
            releases.push((key, instance, declarations));
        }
    }
    let mut index: HashMap<&str, Vec<&str>> = HashMap::new();
    if !needed.is_empty() {
        for side in order {
            let compatible = crate::model::config::ResolutionCompatibility::for_documents(
                context.configurations[side],
                config,
                docs[side],
                metadata,
            );
            for key in graph::section(docs[side], "snapshots")
                .into_iter()
                .flat_map(|m| m.keys())
            {
                if let Some((name, _)) = pin::package_parts(pin::package_key(key))
                    && needed.contains(name)
                    && compatible.accepts(key)
                {
                    index.entry(name).or_default().push(key);
                }
            }
        }
    }
    let locked = |name: &str, spec: &str, request: &RegistryRequest| -> Option<String> {
        index.get(request.name())?.iter().find_map(|key| {
            let value = reference(name, key);
            (catalogs.accepts_pin_from(name, spec, &value, metadata, metadata, config)
                && desired_hash(
                    key,
                    metadata,
                    [docs[0], docs[1], docs[2], &Value::Null],
                    config,
                ) == Ok(patch::hash_in_key(key)))
            .then_some(value)
        })
    };
    // Published snapshots are resolved for this output. Its header and
    // settings determine effective defaults such as optional exclusions.
    for field in [
        "lockfileVersion",
        "settings",
        "overrides",
        "patchedDependencies",
        "pnpmfileChecksum",
    ] {
        if let Some(value) = metadata.get(field) {
            output[field] = value.clone();
        }
    }
    let mut missing_requests = super::MissingRequests::new(additional);
    let mut missing_peers = Vec::new();
    for (key, instance, declarations) in releases {
        let mut body = json!({});
        for (name, field, spec, peer) in declarations
            .ordinary
            .iter()
            .map(|(name, declaration)| (name, declaration.group, &declaration.specifier, None))
            .chain(
                declarations
                    .external_peers()
                    .map(|(name, (spec, optional))| {
                        let field = if *optional {
                            "optionalDependencies"
                        } else {
                            "dependencies"
                        };
                        (name, field, spec, Some(*optional))
                    }),
            )
        {
            let spec = config.registry_specifier(spec);
            let published = |req: &RegistryRequest| {
                let locator = registry.selected(req.name(), req.selector()).or_else(|| {
                    peer?;
                    // Another importer may supply this peer under a different
                    // selector. The workspace resolver applies its actual scope.
                    registry.peer_selections(req.name()).find(|key| {
                        catalogs.accepts_pin_from(
                            name,
                            spec,
                            &reference(name, key),
                            metadata,
                            metadata,
                            config,
                        )
                    })
                })?;
                let hash = desired_hash(
                    locator,
                    metadata,
                    [docs[0], docs[1], docs[2], &Value::Null],
                    config,
                )
                .ok()?;
                let locator =
                    hash.map_or_else(|| locator.clone(), |h| format!("{locator}(patch_hash={h})"));
                Some(reference(name, &locator))
            };
            let value = catalogs
                .registry_request(name, spec, config)
                .and_then(|request| locked(name, spec, &request).or_else(|| published(&request)));
            if let Some(optional) = peer
                && value.is_none()
                && (optional
                    || !config.resolution.lock.auto_install_peers
                    || context.manifests.values().any(|m| {
                        schema::DEPENDENCY_GROUPS
                            .iter()
                            .any(|g| m[g].get(name).is_some())
                    }))
            {
                continue;
            }
            let Some(value) = value else {
                let error = need_publication(
                    &["snapshots", key, name],
                    catalogs.registry_request(name, spec, config),
                    config,
                    Some(registry),
                    format!("no locked resolution satisfies {spec}"),
                );
                if peer.is_some()
                    && matches!(
                        error,
                        LockfileError::ResolutionRequired {
                            request: Some(_),
                            ..
                        }
                    )
                {
                    // Ordinary dependencies, including aliases, can supply this peer on the next pass.
                    missing_peers.push(error);
                } else {
                    missing_requests.record(error)?;
                }
                continue;
            };
            body[field][name] = value.into();
        }
        output["snapshots"][instance] = body;
    }
    if missing_requests.first.is_none() {
        for error in missing_peers {
            missing_requests.record(error)?;
        }
    }
    missing_requests.finish()?;
    Ok(output)
}

// A lock may include a default tarball URL that the registry projection omits.
fn matches_publication(locked: &Value, package: &mut Value, raw: &Value) -> bool {
    if let Some(url) = locked["resolution"].get("tarball") {
        if Some(url) != raw["dist"].get("tarball") {
            return false;
        }
        package["resolution"]["tarball"] = url.clone();
    }
    graph::same_package(locked, package)
}

fn package_record(raw: &Value, resolution: &Value, declarations: &PublishedDeclarations) -> Value {
    let mut package = json!({"resolution":resolution});
    for field in ["os", "cpu", "libc", "deprecated"] {
        if let Some(v) = raw.get(field).filter(|v| {
            !v.is_null() && v.as_str() != Some("") && (field != "deprecated" || *v != false)
        }) {
            package[field] = v.clone();
        }
    }
    if let Some(engines) = graph::section(raw, "engines") {
        let values: Map<_, _> = engines
            .iter()
            .filter(|(_, v)| *v != "*")
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if !values.is_empty() {
            package["engines"] = values.into();
        }
    }
    if raw.get("bin").is_some_and(|v| {
        v.as_str().is_some_and(|v| !v.is_empty()) || v.as_object().is_some_and(|v| !v.is_empty())
    }) || raw["directories"]["bin"].is_string()
    {
        package["hasBin"] = true.into();
    }
    let bundle = raw
        .get("bundledDependencies")
        .or_else(|| raw.get("bundleDependencies"));
    if let Some(bundle) = bundle.filter(|v| v.is_array() || v.as_bool() == Some(true)) {
        package["bundledDependencies"] = bundle.clone();
    }
    for (name, (spec, optional)) in &declarations.peers {
        package["peerDependencies"][name] = spec.as_str().into();
        if *optional {
            package["peerDependenciesMeta"][name] = json!({"optional":true});
        }
    }
    package
}

#[cfg(test)]
mod declaration_contracts {
    use super::*;

    #[test]
    fn tag_history_does_not_witness_a_numeric_selector() {
        let config = WorkspaceConfig::default();
        let doc = json!({});
        let rules = manifest::Overrides::new(&doc, &config);
        let package = json!({"resolution":{}});
        let edge = Some(("dependencies", "1.0.0"));
        let mut cache = PublicationProjectionCache::default();
        assert!(!cache.retains_tag(
            (None, &config, &rules),
            &config,
            (&package, &package),
            TagHistory {
                path: ["host@1.0.0", "leaf", "dependencies", "^1"],
                edges: [edge, edge]
            },
            || None
        ));
    }

    #[test]
    fn historical_tag_agreement_preserves_exact_instance_and_artifact_evidence() {
        let config = WorkspaceConfig::default();
        let package = json!({"resolution":{"integrity":"sha512-host"}});
        let doc = json!({
            "packages":{"host@1.0.0":package},
            "snapshots":{
                "host@1.0.0(peer@1.0.0)":{"dependencies":{"leaf":"1.0.0"}},
                "host@1.0.0(peer@2.0.0)":{"dependencies":{"leaf":"1.0.0"}}
            }
        });
        let rules = manifest::Overrides::new(&doc, &config);
        let mut registry = RegistryMetadata::default();
        registry.releases.insert(
            "host@1.0.0".into(),
            crate::model::registry::Publication {
                manifest: json!({"name":"host","version":"1.0.0","dependencies":{"leaf":"latest"}}),
                resolution: package["resolution"].clone(),
            },
        );
        let mut cache = PublicationProjectionCache::default();
        let prior = PriorInstances::new(&doc);
        let check = |cache: &mut PublicationProjectionCache,
                     prior: &PriorInstances<'_>,
                     key: &str,
                     pin: Option<&str>,
                     package: &Value| {
            cache.retains_tag_from_baseline(
                (Some(&registry), &config, &rules),
                &config,
                prior,
                package,
                (
                    [key, "leaf", "dependencies", "latest"],
                    pin.map(|pin| ("dependencies", pin)),
                ),
                |_| None,
            )
        };
        for key in ["host@1.0.0(peer@3.0.0)", "host@1.0.0(peer@4.0.0)"] {
            assert!(check(&mut cache, &prior, key, Some("1.0.0"), &package));
        }
        assert!(!check(
            &mut cache,
            &prior,
            "host@1.0.0(peer@4.0.0)",
            None,
            &package
        ));
        assert!(!check(
            &mut cache,
            &prior,
            "host@1.0.0(peer@4.0.0)",
            Some("2.0.0"),
            &package
        ));
        assert!(!check(
            &mut cache,
            &prior,
            "host@1.0.0(peer@4.0.0)",
            Some("1.0.0"),
            &json!({"resolution":{"integrity":"sha512-other"}})
        ));
        assert!(!check(
            &mut cache,
            &prior,
            "host@1.0.0(patch_hash=other)(peer@4.0.0)",
            Some("1.0.0"),
            &package
        ));

        let mut mixed = doc.clone();
        mixed["snapshots"]["host@1.0.0(peer@2.0.0)"]["dependencies"]["leaf"] = "2.0.0".into();
        let mixed = PriorInstances::new(&mixed);
        assert!(!check(
            &mut cache,
            &mixed,
            "host@1.0.0(peer@3.0.0)",
            Some("1.0.0"),
            &package
        ));
        assert!(check(
            &mut cache,
            &mixed,
            "host@1.0.0(peer@1.0.0)",
            Some("1.0.0"),
            &package
        ));
    }

    #[test]
    fn published_ordinary_evidence_retains_override_selection_and_authored_role() {
        let key = "consumer@1.0.0";
        let doc = json!({"overrides":{"consumer>leaf:prod":"2.0.0",
            "consumer>optional:optional":"3.0.0", "consumer>other:peer":"4.0.0"}});
        let config = WorkspaceConfig::from_pnpm_version(&doc, &"12.25.1".parse().unwrap()).unwrap();
        let rules = manifest::Overrides::new(&doc, &config);
        let package = json!({"resolution":{"integrity":"sha512-test"}});
        let mut registry = RegistryMetadata::default();
        registry.releases.insert(
            key.into(),
            crate::model::registry::Publication {
                manifest: json!({"name":"consumer","version":"1.0.0",
                "dependencies":{"leaf":"1.0.0","other":"1.0.0"},
                "optionalDependencies":{"optional":"1.0.0"},"peerDependencies":{"external":"^1"}}),
                resolution: package["resolution"].clone(),
            },
        );
        let mut cache = PublicationProjectionCache::default();
        let context = (Some(&registry), &config, &rules);
        for (name, group, spec, overridden) in [
            ("leaf", "dependencies", "2.0.0", true),
            ("optional", "optionalDependencies", "3.0.0", true),
            ("other", "dependencies", "1.0.0", false),
        ] {
            let declared = cache
                .dependency(context, &package, key, name, "test original role")
                .unwrap();
            assert!(matches!(
                declared.role,
                KnownDependencyRole::Present(ExposedDependency::Ordinary{
                    group: actual_group, specifier, ..
                }) if actual_group == group && specifier == spec
            ));
            assert_eq!(declared.overridden, overridden);
        }
        assert!(matches!(
            cache.dependency(context, &package, key, "external", "test original role").unwrap().role,
            KnownDependencyRole::Present(ExposedDependency::Peer(range, false)) if range == "^1"
        ));
        assert!(matches!(
            cache
                .dependency(context, &package, key, "missing", "test original role")
                .unwrap()
                .role,
            KnownDependencyRole::Absent
        ));
        let declared = cache
            .dependency(context, &package, key, "leaf", "test original role")
            .unwrap();
        assert!(
            declared
                .check_peer_metadata(None, &package, key, "leaf")
                .is_ok()
        );
        let with_metadata = json!({"resolution":package["resolution"],"peerDependenciesMeta":{"leaf":{"optional":true}}});
        assert!(
            declared
                .check_peer_metadata(None, &with_metadata, key, "leaf")
                .is_err()
        );
        assert!(
            declared
                .check_peer_metadata(Some(&with_metadata), &with_metadata, key, "leaf")
                .is_ok()
        );
        assert_eq!(cache.releases.len(), 1);
        let wrong = json!({"resolution":{"integrity":"different"}});
        assert!(
            cache
                .dependency(context, &wrong, key, "leaf", "test original role")
                .is_err()
        );
        let patched = "consumer@1.0.0(patch_hash=abc)";
        assert!(
            cache
                .dependency(context, &package, patched, "leaf", "test original role")
                .is_err()
        );
        assert!(
            published_manifest(
                Some(&registry),
                &config,
                &package,
                patched,
                &["snapshots", patched, "leaf"],
                "test original role"
            )
            .is_err()
        );
    }

    #[test]
    fn a_catalog_tag_header_can_witness_a_reachable_missing_release() {
        let config = WorkspaceConfig::from_pnpm(&json!({"catalog":{"leaf":"latest"}})).unwrap();
        let manifests =
            BTreeMap::from([("app".into(), json!({"dependencies":{"leaf":"catalog:"}}))]);
        let patches = BTreeMap::new();
        let mut registry = RegistryMetadata::default();
        registry.releases.insert(
            "leaf@1.2.0".into(),
            crate::model::registry::Publication {
                manifest: json!({"name":"leaf","version":"1.2.0"}),
                resolution: json!({"integrity":"sha512-test"}),
            },
        );
        let context = MergeContext {
            target: crate::MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&config; 3],
            configuration: &config,
            patches: &patches,
            registry: Some(&registry),
        };
        let doc = json!({"importers":{"app":{"dependencies":{
            "leaf":{"specifier":"^1.0.0","version":"1.2.0"}
        }}}});
        let rules = manifest::Overrides::new(&doc, &config);
        for (version, expected) in [("1.2.0", true), ("1.3.0", false)] {
            let metadata =
                json!({"catalogs":{"default":{"leaf":{"specifier":"latest","version":version}}}});
            let required =
                required_releases(&registry, Some(&doc), &context, &rules, &metadata).unwrap();
            assert_eq!(
                required.get(&"leaf@1.2.0".to_owned()).copied(),
                expected.then_some(true)
            );
        }
    }

    #[test]
    fn peer_override_range_classification_uses_the_runner_grammar() {
        let legacy_only = "1.0.900719925474100";
        let raw = json!({"name":"consumer","version":"1.0.0","peerDependencies":{"leaf":"^1"}});
        let document = json!({"settings":{"autoInstallPeers":false},"overrides":{"consumer>leaf":legacy_only}});
        for (runner, expected_peer, ordinary) in [
            ("10.34.9", Some(legacy_only), false),
            ("11.28.12", Some(legacy_only), false),
            ("12.14.0", None, true),
            ("12.21.0", Some("^1"), false),
        ] {
            let config =
                WorkspaceConfig::from_pnpm_version(&document, &runner.parse().unwrap()).unwrap();
            let rules = manifest::Overrides::new(&document, &config);
            let declarations =
                published_declarations(&raw, "consumer@1.0.0", &rules, &config).unwrap();
            assert_eq!(
                declarations.ordinary.contains_key("leaf"),
                ordinary,
                "{runner}"
            );
            assert_eq!(
                manifest::declarations(&raw, &rules, ".")
                    .unwrap()
                    .contains_key("leaf"),
                ordinary,
                "{runner} importer"
            );
            assert_eq!(
                declarations.peers.get("leaf").map(|(s, _)| s.as_str()),
                expected_peer,
                "{runner}"
            );
        }
        let legacy =
            WorkspaceConfig::from_pnpm_version(&document, &"10.34.9".parse().unwrap()).unwrap();
        let native =
            WorkspaceConfig::from_pnpm_version(&document, &"12.14.0".parse().unwrap()).unwrap();
        let legacy_rules = manifest::Overrides::new(&document, &legacy);
        let native_rules = manifest::Overrides::new(&document, &native);
        assert!(!legacy_rules.same_applicable_rules(&native_rules, "leaf", "consumer", "1.0.0"));
        assert!(!native_rules.same_applicable_rules(&legacy_rules, "leaf", "consumer", "1.0.0"));
    }

    #[test]
    fn role_proof_preserves_unchanged_promoted_peers_without_creating_optional_edges() {
        let key = "consumer@1.0.0";
        let raw = json!({"name":"consumer","version":"1.0.0",
            "dependencies":{"ordinary":"1.0.0"},
            "optionalDependencies":{"both":"1.2.0","optional":"1.2.0"},
            "peerDependencies":{"both":"^0.5","peer-only":"^0.5"}});
        let doc = json!({"overrides":{
            "consumer>both@^0.5":"npm:replacement@0.5.0",
            "consumer>peer-only@^0.5":"npm:replacement@0.5.0"
        }});
        let project = |runner: &str| {
            let configuration =
                WorkspaceConfig::from_pnpm_version(&doc, &runner.parse().unwrap()).unwrap();
            let rules = manifest::Overrides::new(&doc, &configuration);
            published_declarations(&raw, key, &rules, &configuration).unwrap()
        };
        let transition = |before, after| PublishedRoleTransitions {
            before: project(before),
            after: project(after),
            optional: BTreeSet::from(["both".into(), "optional".into()]),
            peers: BTreeSet::from(["both".into(), "peer-only".into()]),
        };
        // A changed runner policy can leave a peer-only promoted edge exactly
        // the same. Preserve the effective alias even though the original
        // publication never authored it as an ordinary dependency.
        let early = transition("11.28.12", "12.15.0");
        assert!(early.before.role("peer-only") == early.after.role("peer-only"));
        assert!(early.retains_promoted_pin("peer-only", Some("dependencies")));
        assert!(!early.retains_promoted_pin("peer-only", None));
        assert!(!early.retains_promoted_pin("both", Some("optionalDependencies")));
        assert!(!early.retains_promoted_pin("ordinary", Some("dependencies")));
        // New fallback peer metadata does not redefine the ordinary edge.
        assert!(
            transition("11.28.6", "11.28.12")
                .retains_promoted_pin("peer-only", Some("dependencies"))
        );
        assert!(
            matches!(early.transition("peer-only", Some("dependencies")),
            Some(KnownDependencyRole::Present(ExposedDependency::Ordinary {group:"dependencies",specifier,peer_metadata:Some((range,false))}))
                if specifier=="npm:replacement@0.5.0" && range=="^0.5")
        );
        assert!(
            matches!(early.transition("both", Some("optionalDependencies")),
            Some(KnownDependencyRole::Present(ExposedDependency::Ordinary {group:"optionalDependencies",specifier,..}))
                if specifier=="npm:replacement@0.5.0")
        );
        assert!(early.transition("optional", None).is_none());
        assert!(early.retains_optional_omission("optional", None));
        assert!(!early.retains_optional_omission("optional", Some("optionalDependencies")));
        assert!(!early.retains_optional_omission("both", None));
        assert!(!early.retains_optional_omission("ordinary", None));
        assert!(early.transition("ordinary", Some("dependencies")).is_none());

        // Before 12.17, a peer promotion can supply the optional group.
        // Its provenance, rather than the group name, makes recovery necessary.
        let promoted_optional = transition("12.15.0", "12.16.0");
        assert!(promoted_optional.before.role("both") == promoted_optional.after.role("both"));
        assert!(promoted_optional.retains_promoted_pin("both", Some("optionalDependencies")));
        assert!(
            matches!(promoted_optional.transition("both", Some("optionalDependencies")),
            Some(KnownDependencyRole::Present(ExposedDependency::Ordinary {group:"optionalDependencies",specifier,..}))
                if specifier=="npm:replacement@0.5.0")
        );
        assert!(promoted_optional.transition("both", None).is_none());

        let late = transition("11.28.12", "12.21.0");
        assert!(!late.retains_promoted_pin("peer-only", Some("dependencies")));
        assert!(matches!(late.transition("peer-only", Some("dependencies")),
            Some(KnownDependencyRole::Present(ExposedDependency::Peer(range,false))) if range=="^0.5"));
        // An unchanged optional fallback is not an instruction to synthesize
        // a pin if an earlier installation omitted it for unrelated reasons.
        assert!(late.before.role("both") == late.after.role("both"));
        assert!(late.transition("both", None).is_none());
        assert!(late.transition("both", Some("dependencies")).is_none());
        assert!(
            late.transition("both", Some("optionalDependencies"))
                .is_none()
        );
        assert!(late.transition("optional", None).is_none());
    }

    #[test]
    fn removed_production_override_restores_absent_authored_role() {
        let raw = json!({"name":"consumer","version":"1.0.0","dependencies":{"leaf":"^1"}});
        let before_doc = json!({"overrides":{"consumer>leaf:prod":"-"}});
        let after_doc = json!({});
        let runner = "12.25.1".parse().unwrap();
        let before_cfg = WorkspaceConfig::from_pnpm_version(&before_doc, &runner).unwrap();
        let after_cfg = WorkspaceConfig::from_pnpm_version(&after_doc, &runner).unwrap();
        let before = published_declarations(
            &raw,
            "consumer@1.0.0",
            &manifest::Overrides::new(&before_doc, &before_cfg),
            &before_cfg,
        )
        .unwrap();
        let after = published_declarations(
            &raw,
            "consumer@1.0.0",
            &manifest::Overrides::new(&after_doc, &after_cfg),
            &after_cfg,
        )
        .unwrap();
        let roles = PublishedRoleTransitions {
            before,
            after,
            optional: Default::default(),
            peers: Default::default(),
        };
        assert!(
            matches!(roles.transition("leaf",None),Some(KnownDependencyRole::Present(ExposedDependency::Ordinary{group:"dependencies",specifier,..})) if specifier=="^1")
        );
        assert!(roles.transition("leaf", Some("dependencies")).is_none());
    }

    #[test]
    fn early_native_promotion_that_cannot_resolve_omits_the_optional_edge() {
        let legacy_only = "1.0.900719925474100";
        let raw = json!({"name":"consumer","version":"1.0.0",
            "optionalDependencies":{"leaf":"1.2.0"},"peerDependencies":{"leaf":"^0.5"}});
        let document = json!({"overrides":{"consumer>leaf@^0.5":legacy_only}});
        // 12.15 promotes the non-range selector into the optional group;
        // the selected release is outside the native resolver's grammar.
        // 12.21 preserves the original ordinary optional declaration.
        for (runner, omitted) in [("12.15.0", true), ("12.21.0", false)] {
            let config =
                WorkspaceConfig::from_pnpm_version(&document, &runner.parse().unwrap()).unwrap();
            let rules = manifest::Overrides::new(&document, &config);
            let declarations =
                published_declarations(&raw, "consumer@1.0.0", &rules, &config).unwrap();
            if omitted {
                assert!(declarations.role("leaf").is_none());
            } else {
                assert!(
                    matches!(declarations.role("leaf"),Some(ExposedDependency::Ordinary{group:"optionalDependencies",specifier,..}) if specifier=="1.2.0")
                );
            }
            assert!(declarations.peers.is_empty());
        }
    }

    #[test]
    fn native_publication_uses_production_selector_with_optional_storage() {
        let raw = json!({"name":"consumer","version":"1.0.0","dependencies":{"leaf":"1.0.0"},"optionalDependencies":{"leaf":"2.0.0"}});
        let runner = "12.29.0".parse().unwrap();
        for (role, replacement, selector, authored) in [
            ("prod", "3.0.0", Some("3.0.0"), Some("dependencies")),
            ("optional", "3.0.0", Some("1.0.0"), Some("dependencies")),
            ("prod", "-", Some("2.0.0"), Some("optionalDependencies")),
            ("optional", "-", None, None),
            ("prod", "1.0.900719925474100", None, None),
        ] {
            let doc = json!({"overrides":{format!("consumer>leaf:{role}"):replacement}});
            let config = WorkspaceConfig::from_pnpm_version(&doc, &runner).unwrap();
            let declarations = published_declarations(
                &raw,
                "consumer@1.0.0",
                &manifest::Overrides::new(&doc, &config),
                &config,
            )
            .unwrap();
            let ordinary = declarations.ordinary.get("leaf");
            assert_eq!(ordinary.map(|r| r.specifier.as_str()), selector);
            assert_eq!(ordinary.map(|r| r.authored_group), authored);
            assert_eq!(
                ordinary.map(|r| r.group),
                selector.map(|_| "optionalDependencies")
            );
        }
    }

    #[test]
    fn projected_role_is_independent_of_unrelated_publication_declarations() {
        let key = "host@1.0.0";
        let doc = json!({"overrides":{"host>leaf:prod":"-"}});
        let config = WorkspaceConfig::from_pnpm_version(&doc, &"12.29.0".parse().unwrap()).unwrap();
        let rules = manifest::Overrides::new(&doc, &config);
        let package = json!({"resolution":{"integrity":"sha512-test"}});
        let mut registry = RegistryMetadata::default();
        registry.releases.insert(key.into(),crate::model::registry::Publication{
            manifest:json!({"name":"host","version":"1.0.0","dependencies":{"leaf":"^1"},"optionalDependencies":{"leaf":"^2","other":false},"peerDependenciesMeta":{"independent":{"optional":true}}}),
            resolution:package["resolution"].clone(),
        });
        let mut cache = PublicationProjectionCache::default();
        let context = (Some(&registry), &config, &rules);
        let leaf = cache
            .dependency(context, &package, key, "leaf", "role")
            .unwrap();
        assert!(leaf.overridden);
        assert!(
            matches!(leaf.role,KnownDependencyRole::Present(ExposedDependency::Ordinary{group:"optionalDependencies",specifier,..}) if specifier=="^2")
        );
        assert!(
            cache
                .dependency(context, &package, key, "other", "role")
                .is_err()
        );
        assert!(matches!(
            cache
                .dependency(context, &package, key, "absent", "role")
                .unwrap()
                .role,
            KnownDependencyRole::Absent
        ));
    }

    #[test]
    fn local_optional_omission_only_witnesses_unchanged_artifacts() {
        let runner = "12.29.0".parse().unwrap();
        let key = "local@file:vendor/local";
        let base = json!({"snapshots":{(key):{}},
            "packages":{(key):{"version":"1.0.0","resolution":{"type":"directory","directory":"vendor/local"}}}});
        let before = json!({});
        let after = json!({"overrides":{"leaf:optional":"2.0.0"}});
        let before_cfg = WorkspaceConfig::from_pnpm_version(&before, &runner).unwrap();
        let check = |donor: &Value, after: &Value, instance: &str| {
            let cfg = WorkspaceConfig::from_pnpm_version(after, &runner).unwrap();
            retains_omission(
                [&base, donor],
                [
                    &manifest::Overrides::new(&before, &before_cfg),
                    &manifest::Overrides::new(after, &cfg),
                ],
                [key, instance],
                ("local", "1.0.0"),
                "leaf",
            )
        };
        assert!(check(&base, &after, key));
        let after_cfg = WorkspaceConfig::from_pnpm_version(&after, &runner).unwrap();
        assert!(!retains_omission(
            [&base, &base],
            [
                &manifest::Overrides::new(&before, &before_cfg),
                &manifest::Overrides::new(&after, &after_cfg)
            ],
            ["local@1.0.0", "local@1.0.0"],
            ("local", "1.0.0"),
            "leaf",
        ));
        assert!(!check(
            &base,
            &json!({"overrides":{"leaf:prod":"2.0.0"}}),
            key
        ));
        assert!(!check(&base, &before, key));
        assert!(!check(&base, &after, "local@file:vendor/other"));
        let mut different = base.clone();
        different["packages"][key]["resolution"]["directory"] = "vendor/other".into();
        assert!(!check(&different, &after, key));
        for field in ["dependencies", "optionalDependencies"] {
            let mut donor = base.clone();
            donor["snapshots"][key][field]["leaf"] = "1.0.0".into();
            assert!(!check(&donor, &after, key));
        }
        let mut donor = base.clone();
        donor["packages"][key]["peerDependencies"]["leaf"] = "^1".into();
        assert!(!check(&donor, &after, key));
        donor["packages"][key]
            .as_object_mut()
            .unwrap()
            .remove("peerDependencies");
        donor["packages"][key]["peerDependenciesMeta"]["leaf"] = json!({"optional":true});
        assert!(!check(&donor, &after, key));
        donor["snapshots"].as_object_mut().unwrap().remove(key);
        assert!(!check(&donor, &after, key));
    }

    #[test]
    fn published_dependency_group_distinguishes_absence_from_invalidity() {
        let lookup = |raw: Value| {
            dependency_declaration(&raw, "optionalDependencies", "leaf", &["consumer", "leaf"])
        };
        for raw in [
            json!({}),
            json!({"optionalDependencies": {"other":"1.0.0"}}),
        ] {
            assert_eq!(lookup(raw).unwrap(), None);
        }
        assert_eq!(
            lookup(json!({"optionalDependencies":{"leaf":"1.2.0"}})).unwrap(),
            Some("1.2.0".into())
        );
        for group in [
            json!(null),
            json!(["leaf"]),
            json!(false),
            json!("leaf"),
            json!({"leaf":false}),
        ] {
            assert!(lookup(json!({"optionalDependencies":group})).is_err());
        }
    }
}
