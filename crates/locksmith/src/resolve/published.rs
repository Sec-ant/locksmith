//! Add published releases to the set of graph sources under final workspace policy.
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashMap},
};

use indexmap::IndexMap;
use serde_json::{Map, json};

use super::MergeContext;
use crate::model::config::EXTENSION_GROUPS;
use crate::{
    LockfileError, RegistryMetadata, RegistryRequest, Value, WorkspaceConfig, model::graph,
    model::manifest, model::patch, model::pin, model::schema,
};
use crate::{
    model::catalog::accepts_pin, model::error::missing, model::patch::desired_hash,
    model::pin::reference,
};

// These pnpm releases started recording a declared peer even when only its
// ordinary dependency supplied it in the resolved graph (pnpm issue #17056).
fn records_fallback_peers(config: &WorkspaceConfig) -> bool {
    use node_semver::Version;
    config
        .pnpm_version
        .as_ref()
        .is_none_or(|v| match v.major() {
            11 => v >= &Version::from((11, 28, 7)),
            12 => v >= &Version::from((12, 15, 0)),
            major => major > 12,
        })
}

/// The edges and peers pnpm resolves from a published manifest once the
/// workspace overrides apply.
#[derive(Default)]
struct PublishedDeclarations {
    /// Group and selector by alias, in manifest order.
    ordinary: IndexMap<String, (&'static str, String)>,
    /// Range and optionality by peer name.
    peers: BTreeMap<String, (String, bool)>,
}

impl PublishedDeclarations {
    /// An ordinary dependency of the same name supplies the peer itself.
    fn external_peers(&self) -> impl Iterator<Item = (&String, &(String, bool))> {
        self.peers
            .iter()
            .filter(|(name, _)| !self.ordinary.contains_key(*name))
    }
}

fn published_declarations(
    raw: &Value,
    key: &str,
    rules: &manifest::Overrides<'_>,
    config: &WorkspaceConfig,
) -> Result<PublishedDeclarations, LockfileError> {
    let bundle = raw
        .get("bundledDependencies")
        .or_else(|| raw.get("bundleDependencies"));
    // pnpm 9.15.1 removed a package's own name from its peer requirements.
    let exclude_self = config
        .pnpm_version
        .as_ref()
        .is_none_or(|v| v >= &node_semver::Version::from((9, 15, 1)));
    // pnpm 12 before 12.17 used the promoted selector for an existing optional edge.
    let promotes_over_optional = config
        .pnpm_version
        .as_ref()
        .is_some_and(|v| v.major() == 12 && v < &node_semver::Version::from((12, 17, 0)));
    let own_name = raw["name"].as_str();
    let ignores_optional = rules.optional_exclusion()?;
    let mut declarations = PublishedDeclarations::default();
    let mut removed_dependencies = BTreeSet::new();
    let mut removed_optional = BTreeSet::new();
    let mut effective_optional = BTreeSet::new();
    for group in ["dependencies", "optionalDependencies", "peerDependencies"] {
        let Some(entries) = raw.get(group) else {
            continue;
        };
        for (name, value) in entries
            .as_object()
            .ok_or_else(|| missing(&[key, group], "expected a dependency mapping"))?
        {
            let value = value
                .as_str()
                .ok_or_else(|| missing(&[key, group, name], "expected a dependency selector"))?;
            let replacement = rules.select(raw, name, value)?;
            let spec = match replacement {
                Some(value) => rules.resolve(".", name, value)?,
                None => Some(Cow::Borrowed(value)),
            };
            let Some(mut spec) = spec else {
                if group == "dependencies" {
                    removed_dependencies.insert(name.as_str());
                }
                continue;
            };
            let promoted = group == "peerDependencies"
                && replacement.is_some()
                && !manifest::valid_peer_range(&spec);
            // pnpm drops a same-name ordinary edge when ignoring an optional
            // dependency. The peer's original range then applies again.
            let restore_peer = promoted && removed_optional.contains(name.as_str());
            if restore_peer {
                spec = Cow::Borrowed(value);
            }
            if group == "peerDependencies" && (!promoted || restore_peer) {
                if !exclude_self || own_name != Some(name) {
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
                    continue;
                }
                // Bundling removes the snapshot edge, but the declaration still applies.
                effective_optional.insert(name.as_str());
            }
            if (group == "dependencies" && raw["optionalDependencies"].get(name).is_some())
                || bundle.is_some_and(|v| {
                    v == true || v.as_array().is_some_and(|a| a.iter().any(|v| v == name))
                })
            {
                continue;
            }
            let group = if promoted {
                match declarations.ordinary.get(name) {
                    Some(("optionalDependencies", _)) if promotes_over_optional => {
                        "optionalDependencies"
                    }
                    Some(("optionalDependencies", _)) => continue,
                    _ => "dependencies",
                }
            } else {
                group
            };
            declarations
                .ordinary
                .insert(name.clone(), (group, spec.into_owned()));
        }
    }
    // Optional metadata alone can declare a peer without a selector.
    let fallback = records_fallback_peers(config);
    for (name, meta) in graph::section(raw, "peerDependenciesMeta")
        .into_iter()
        .flatten()
    {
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
        {
            declarations.peers.insert(name.clone(), ("*".into(), true));
        }
    }
    Ok(declarations)
}

fn request(error: LockfileError, lookup: Option<RegistryRequest>) -> LockfileError {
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
    RegistryRequest::version(name, config.registry_specifier(spec))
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

fn need_publication(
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

fn same_extension_rule_order(a: &Map<String, Value>, b: &Map<String, Value>) -> bool {
    if a.keys().eq(b.keys()) {
        return true;
    }
    let positions: HashMap<_, _> = b.keys().zip(0_usize..).collect();
    let mut seen: HashMap<_, BTreeMap<_, _>> = HashMap::new();
    for selector in a.keys() {
        let (name, range) = pin::selector(selector);
        let position = positions[selector];
        let earlier = seen.entry(name).or_default();
        // Only an inverted pair of rules that can match the same release
        // can change the order of inputs to readPackage.
        if earlier
            .range(position..)
            .any(|(_, &other)| range.is_none_or(|range| manifest::intersects(other, range)))
        {
            return false;
        }
        earlier.insert(position, range);
    }
    true
}

// The values are already structurally equal. JS enumerates array-index keys
// numerically regardless of insertion order, including in nested peer metadata.
fn same_hook_key_order(a: &Value, b: &Value, sorted: bool) -> bool {
    match (a, b) {
        (Value::Object(a), Value::Object(b)) => {
            let non_index = |k: &&String| schema::array_index(k).is_none();
            (sorted || a.keys().filter(non_index).eq(b.keys().filter(non_index)))
                && a.iter().all(|(k, v)| same_hook_key_order(v, &b[k], false))
        }
        (Value::Array(a), Value::Array(b)) => a
            .iter()
            .zip(b)
            .all(|(a, b)| same_hook_key_order(a, b, false)),
        _ => true,
    }
}

impl WorkspaceConfig {
    /// Compare extension inputs to readPackage using this workspace's pnpm version.
    pub fn matches_hook_extensions(&self, other: &Self) -> bool {
        let [left, right] = [self, other].map(|c| {
            c.resolution
                .package_extensions
                .as_ref()
                .filter(|v| !v.is_null() && !v.as_object().is_some_and(Map::is_empty))
        });
        if left != right {
            return false;
        }
        let (Some(a), Some(b)) = (
            left.and_then(Value::as_object),
            right.and_then(Value::as_object),
        ) else {
            return true;
        };
        if !same_extension_rule_order(a, b) {
            return false;
        }
        let sorted = self.sorted_extension_dependencies();
        a.iter().all(|(selector, rule)| {
            EXTENSION_GROUPS.iter().all(|field| {
                rule.get(*field)
                    .is_none_or(|v| same_hook_key_order(v, &b[selector][*field], sorted))
            })
        })
    }

    fn sorted_extension_dependencies(&self) -> bool {
        self.pnpm_version.as_ref().is_some_and(|v| v.major() >= 12)
    }

    /// Apply project package extensions to an authored manifest before readPackage.
    ///
    /// # Errors
    /// Returns an error when an extended dependency group is not a mapping.
    pub fn extend_manifest<'a>(&self, raw: &'a Value) -> Result<Cow<'a, Value>, LockfileError> {
        let mut result = Cow::Borrowed(raw);
        let Some(name) = raw["name"].as_str() else {
            return Ok(result);
        };
        let version = raw["version"].as_str().unwrap_or("");
        for (selector, extension) in self
            .resolution
            .package_extensions
            .as_ref()
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            if !manifest::parent_matches(selector, name, version) {
                continue;
            }
            for field in EXTENSION_GROUPS {
                if let Some(additions) = extension.get(field).and_then(Value::as_object) {
                    let mut merged = additions.clone();
                    // pnpm 12 enumerates extension fields in key order before spreading
                    // the existing manifest over them. Existing keys keep their values.
                    if self.sorted_extension_dependencies() {
                        merged.sort_keys();
                    }
                    if let Some(current) = result.get(field) {
                        merged.extend(
                            current
                                .as_object()
                                .ok_or_else(|| missing(&[name, field], "expected mapping"))?
                                .clone(),
                        );
                    }
                    result.to_mut()[field] = Value::Object(merged);
                }
            }
        }
        Ok(result)
    }
}

pub(super) fn original(
    sources: &super::GraphSources<'_>,
    package: &Value,
    key: &str,
    group: &str,
    name: &str,
    reason: &str,
) -> Result<Option<String>, LockfileError> {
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

pub(crate) fn declaration(
    registry: Option<&RegistryMetadata>,
    config: &WorkspaceConfig,
    package: &Value,
    key: &str,
    group: &str,
    name: &str,
    reason: &str,
) -> Result<Option<String>, LockfileError> {
    let key = pin::package_key(key);
    let path = if group == "peerDependencies" {
        vec!["packages", key, group, name]
    } else {
        vec!["snapshots", key, name]
    };
    let lookup = if !config.resolution.has_pnpmfile() || registry.is_some_and(|r| r.hook_processed)
    {
        RegistryRequest::manifest(key)
    } else {
        None
    };
    let publication = lookup
        .as_ref()
        .and_then(|_| registry?.releases.get(key))
        .ok_or_else(|| request(missing(&path, reason), lookup))?;
    if package["resolution"].get("integrity") != publication.resolution.get("integrity") {
        return Err(missing(
            &path,
            "published distribution integrity differs from the locked release",
        ));
    }
    let raw = if registry.is_some_and(|r| r.hook_processed) {
        Cow::Borrowed(&publication.manifest)
    } else {
        config.extend_manifest(&publication.manifest)?
    };
    raw[group]
        .get(name)
        .map(|v| {
            v.as_str()
                .map(str::to_owned)
                .ok_or_else(|| missing(&path, "invalid published dependency declaration"))
        })
        .transpose()
}

pub(super) fn catalog_version<'a>(
    config: &WorkspaceConfig,
    registry: Option<&'a RegistryMetadata>,
    name: &str,
    specifier: &str,
) -> Option<&'a str> {
    let (actual, range) = config.registry_request(name, specifier);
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
    let hash = desired_hash(key, doc, [doc; 4]).map_err(|_| {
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
    if bindings.remove("patch_hash") != hash {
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

pub(crate) fn records(
    context: &MergeContext<'_>,
    metadata: &Value,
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
    let mut keys: BTreeMap<_, bool> = registry
        .selected_releases()
        .map(|key| (key, true))
        .collect();
    if let Some(doc) = repair.filter(|_| keys.len() < registry.releases.len()) {
        // A manifest is evidence for an existing pin, never a range selection.
        let snapshots = graph::section(doc, "snapshots");
        let mut visited = std::collections::HashSet::new();
        let mut pending = Vec::new();
        for (id, manifest) in context.manifests {
            if let Some(record) = doc["importers"].get(id) {
                let declared = manifest::declarations(manifest, &rules, id)?;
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
                                        && accepts_pin(
                                            name,
                                            spec,
                                            reference,
                                            metadata,
                                            Some(config),
                                        )
                            })
                    }),
                );
            }
        }
        while let Some((_, name, reference)) = pending.pop() {
            if reference.starts_with("link:") {
                continue;
            }
            let key = graph::repair_snapshot_key(name, reference, snapshots);
            if visited.contains(&key) {
                continue;
            }
            let release = pin::package_key(&key);
            let snapshot = doc["snapshots"].get(&key);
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
                    &key,
                    false,
                    &mut Vec::new(),
                ));
            }
            visited.insert(key);
        }
    }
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
            let hash = desired_hash(key, metadata, [docs[0], docs[1], docs[2], &Value::Null])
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
                .map(|(n, (_, s))| (n, s))
                .chain(declarations.external_peers().map(|(n, (s, _))| (n, s)))
            {
                if let Some(request) = lookup(name, spec, config) {
                    needed.insert(request.name().to_owned());
                }
            }
            releases.push((key, instance, declarations));
        }
    }
    let mut index: HashMap<&str, Vec<&str>> = HashMap::new();
    if !needed.is_empty() {
        for side in order {
            let compatible = crate::model::config::ResolutionCompatibility::new(
                &context.configurations[side].resolution,
                &config.resolution,
                docs[side],
            );
            for key in graph::section(docs[side], "snapshots")
                .into_iter()
                .flat_map(|m| m.keys())
            {
                if let Some((name, _)) = pin::package_key(key).rsplit_once('@')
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
            (accepts_pin(name, spec, &value, metadata, Some(config))
                && desired_hash(key, metadata, [docs[0], docs[1], docs[2], &Value::Null])
                    == Ok(patch::hash_in_key(key)))
            .then_some(value)
        })
    };
    if let Some(overrides) = metadata.get("overrides") {
        output["overrides"] = overrides.clone();
    }
    if let Some(patches) = metadata.get("patchedDependencies") {
        output["patchedDependencies"] = patches.clone();
    }
    let mut missing_requests = super::MissingRequests::new(additional);
    let mut missing_peers = Vec::new();
    for (key, instance, declarations) in releases {
        let mut body = json!({});
        for (name, field, spec, peer) in declarations
            .ordinary
            .iter()
            .map(|(name, (group, spec))| (name, *group, spec, None))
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
                        accepts_pin(name, spec, &reference(name, key), metadata, Some(config))
                    })
                })?;
                let hash =
                    desired_hash(locator, metadata, [docs[0], docs[1], docs[2], &Value::Null])
                        .ok()?;
                let locator =
                    hash.map_or_else(|| locator.clone(), |h| format!("{locator}(patch_hash={h})"));
                Some(reference(name, &locator))
            };
            let value = lookup(name, spec, config)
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
                let error = need_version(
                    &["snapshots", key, name],
                    name,
                    spec,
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

impl WorkspaceConfig {
    /// Check that converged package and snapshot records are witnessed by the installed
    /// lock or by original publications processed with the target workspace's pnpmfile.
    ///
    /// # Errors
    /// Returns a resolution error, or one missing-manifest request per independent release.
    pub fn verify_converged_publications(
        &self,
        result: &crate::Lockfile,
        baseline: &crate::Lockfile,
        installed: &crate::Lockfile,
        registry: Option<&RegistryMetadata>,
    ) -> Result<(), Vec<LockfileError>> {
        let (Some(doc), Some(baseline), Some(installed)) =
            (result.project(), baseline.project(), installed.project())
        else {
            return Err(vec![missing(&["importers"], "expected a project lockfile")]);
        };
        if self.has_identity_pnpmfile(installed.get("pnpmfileChecksum")) {
            return Ok(());
        }
        let mut closure = None;
        let mut bindings = None;
        let mut required: IndexMap<&str, Vec<&str>> = IndexMap::new();
        let packages = graph::section(doc, "packages");
        let changed_packages: IndexMap<&str, _> = packages
            .into_iter()
            .flatten()
            .filter(|(key, record)| {
                !installed["packages"]
                    .get(*key)
                    .is_some_and(|p| graph::same_package(p, record))
            })
            .map(|(key, record)| (key.as_str(), record))
            .collect();
        for (key, record) in graph::section(doc, "snapshots").into_iter().flatten() {
            let release = pin::package_key(key);
            let installed_instance = installed["snapshots"]
                .get(key)
                .is_some_and(|s| graph::same_snapshot(s, record));
            if installed_instance
                && !changed_packages.contains_key(release)
                && packages.is_some_and(|p| p.contains_key(release))
            {
                continue;
            }
            if baseline["snapshots"].get(key) == Some(record)
                && baseline["packages"].get(release) == doc["packages"].get(release)
                && !closure
                    .get_or_insert_with(|| graph::reachable(doc))
                    .snapshots
                    .contains(key)
            {
                continue;
            }
            // The manifest describes dependency ranges. Only the installed lock can
            // witness an existing peer/patch binding for the same artifact.
            let witness = installed["snapshots"].get(key);
            if key != release
                || record.get("transitivePeerDependencies").is_some()
                || witness.is_some_and(|s| s.get("transitivePeerDependencies").is_some())
            {
                if witness.is_none()
                    || doc["packages"][release]["resolution"]
                        != installed["packages"][release]["resolution"]
                {
                    return Err(vec![unwitnessed_record("snapshots", key)]);
                }
                if !installed_instance {
                    let peers = bindings.get_or_insert_with(|| {
                        crate::peer::Merger::new([Some(installed), Some(doc), None])
                    });
                    let scope = BTreeMap::new();
                    if patch::hash_in_key(key).is_some()
                        || record.get("transitivePeerDependencies")
                            != witness.and_then(|s| s.get("transitivePeerDependencies"))
                        || peers
                            .binding_context(0, key, &scope)
                            .zip(peers.binding_context(1, key, &scope))
                            .is_none_or(|(a, b)| a != b)
                    {
                        return Err(vec![unwitnessed_record("snapshots", key)]);
                    }
                }
            }
            required.entry(release).or_default().push(key);
        }
        for (key, record) in changed_packages {
            if baseline["packages"].get(key) != Some(record)
                || closure
                    .get_or_insert_with(|| graph::reachable(doc))
                    .packages
                    .contains(key)
            {
                required.entry(key).or_default();
            }
        }
        if required.is_empty() {
            return Ok(());
        }
        let rules = manifest::Overrides::new(doc, self);
        let mut requests = Vec::new();
        for (key, snapshots) in required {
            match verify_hook_record(registry, doc, installed, key, &snapshots, self, &rules) {
                Ok(()) => {}
                Err(
                    e @ LockfileError::ResolutionRequired {
                        request: Some(_), ..
                    },
                ) => requests.push(e),
                Err(error) => return Err(vec![error]),
            }
        }
        if requests.is_empty() {
            Ok(())
        } else {
            Err(requests)
        }
    }
}

/// Even a checksum-less global readPackage can remove an extension edge. A pin
/// witnessed elsewhere establishes the child artifact. Its parent still needs a declaration.
pub(crate) fn hook_requires_dependency(
    registry: Option<&RegistryMetadata>,
    config: &WorkspaceConfig,
    rules: &manifest::Overrides<'_>,
    installed: &Value,
    parent: &str,
    name: &str,
    spec: &str,
) -> Result<bool, LockfileError> {
    let Some(data) = registry.filter(|r| r.hook_processed) else {
        return Ok(false);
    };
    let Some(publication) = data.releases.get(parent) else {
        if data.unavailable_manifests.contains(parent) {
            return Ok(false);
        }
        return Err(request(
            unwitnessed_record("packages", parent),
            RegistryRequest::manifest(parent),
        ));
    };
    let integrity = &installed["packages"][parent]["resolution"]["integrity"];
    if !integrity.is_string() || *integrity != publication.resolution["integrity"] {
        return Ok(false);
    }
    let declarations = published_declarations(&publication.manifest, parent, rules, config)?;
    Ok(declarations
        .ordinary
        .get(name)
        .is_some_and(|(group, range)| *group == "dependencies" && range == spec)
        && !declarations.peers.contains_key(name))
}

fn unwitnessed_record(section: &str, key: &str) -> LockfileError {
    missing(
        &[section, key],
        "pnpmfile: the installed graph does not witness this record",
    )
}

fn verify_hook_record(
    registry: Option<&RegistryMetadata>,
    doc: &Value,
    installed: &Value,
    key: &str,
    snapshots: &[&str],
    config: &WorkspaceConfig,
    rules: &manifest::Overrides<'_>,
) -> Result<(), LockfileError> {
    let unresolved = || match snapshots.first() {
        Some(instance) => unwitnessed_record("snapshots", instance),
        None => unwitnessed_record("packages", key),
    };
    let registry = registry
        .filter(|r| r.hook_processed)
        .ok_or_else(unresolved)?;
    if pin::package_key(key) != key {
        return Err(unresolved());
    }
    let publication = registry.releases.get(key).ok_or_else(|| {
        if registry.unavailable_manifests.contains(key) {
            unresolved()
        } else {
            request(unresolved(), RegistryRequest::manifest(key))
        }
    })?;
    let raw = &publication.manifest;
    let declarations = published_declarations(raw, key, rules, config)?;
    let mut package = package_record(raw, &publication.resolution, &declarations);
    if !matches_publication(&doc["packages"][key], &mut package, raw) {
        return Err(unresolved());
    }
    for &instance in snapshots {
        verify_hook_edges(doc, installed, instance, &declarations, config, registry)?;
    }
    Ok(())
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

fn verify_hook_edges(
    doc: &Value,
    installed: &Value,
    key: &str,
    declarations: &PublishedDeclarations,
    config: &WorkspaceConfig,
    registry: &RegistryMetadata,
) -> Result<(), LockfileError> {
    let unresolved = || unwitnessed_record("snapshots", key);
    let record = doc["snapshots"][key].as_object().ok_or_else(unresolved)?;
    if record.keys().any(|k| {
        !matches!(
            k.as_str(),
            "dependencies" | "optionalDependencies" | "optional" | "transitivePeerDependencies"
        )
    }) {
        return Err(unresolved());
    }
    let release = pin::package_key(key);
    let witness = &installed["snapshots"][key];
    for (name, (_, optional)) in declarations.external_peers() {
        for group in ["dependencies", "optionalDependencies"] {
            let binding = doc["snapshots"][key][group].get(name);
            let installed_binding = witness[group].get(name);
            if (*optional || !config.resolution.lock.auto_install_peers)
                && binding.is_none()
                && installed_binding.is_none()
            {
                continue;
            }
            if witness.is_null()
                || binding != installed_binding
                || installed["packages"][release]["resolution"]
                    != doc["packages"][release]["resolution"]
            {
                return Err(unresolved());
            }
        }
    }
    for group in ["dependencies", "optionalDependencies"] {
        if let Some(edges) = record.get(group) {
            for name in edges.as_object().ok_or_else(unresolved)?.keys() {
                if let Some((expected, _)) = declarations.ordinary.get(name) {
                    if group != *expected {
                        return Err(unresolved());
                    }
                } else if !declarations.peers.contains_key(name) {
                    return Err(unresolved());
                }
            }
        }
    }
    for (name, (group, spec)) in &declarations.ordinary {
        let locked = doc["snapshots"][key][*group][name]
            .as_str()
            .ok_or_else(unresolved)?;
        if crate::model::catalog::is_tarball_url(spec) {
            if !pin::version_from_pin(name, name, locked)
                .is_some_and(|url| crate::model::catalog::same_url(url, spec))
                || installed["snapshots"][key][*group][name] != locked
                || installed["packages"][release]["resolution"]
                    != doc["packages"][release]["resolution"]
            {
                return Err(unresolved());
            }
            continue;
        }
        if accepts_pin(name, spec, locked, doc, Some(config)) {
            continue;
        }
        let (target, selector) = config.registry_request(name, spec);
        if selector != "*"
            && (!pin::is_dist_tag(selector) || selector.parse::<node_semver::Range>().is_ok())
        {
            return Err(unresolved());
        }
        let version = pin::version_from_pin(name, target, pin::package_key(locked))
            .filter(|v| v.parse::<node_semver::Version>().is_ok())
            .ok_or_else(unresolved)?;
        let selected = registry
            .selected(target, selector)
            .ok_or_else(|| request(unresolved(), RegistryRequest::version(target, selector)))?;
        if selected.rsplit_once('@') != Some((target, version)) {
            return Err(unresolved());
        }
    }
    Ok(())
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
