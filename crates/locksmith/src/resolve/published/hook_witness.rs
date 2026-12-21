//! Verify converged records against the installed graph and hook-processed publications.
use super::{
    PublishedDeclarations, matches_publication, package_record, published_declarations, request,
};
use crate::{
    LockfileError, RegistryMetadata, RegistryRequest, Value, WorkspaceConfig,
    model::{catalog::accepts_pin, error::missing, graph, manifest, patch, pin},
};
use indexmap::IndexMap;
use std::collections::BTreeMap;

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
            if !native_peer_context(doc, installed, key, installed_instance, &mut bindings) {
                return Err(vec![unwitnessed_record("snapshots", key)]);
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

// A publication describes declarations; only the original lock records the
// concrete peer/patch identity selected during this installation.
fn native_peer_context<'a>(
    doc: &'a Value,
    installed: &'a Value,
    key: &str,
    installed_instance: bool,
    bindings: &mut Option<crate::peer::Merger<'a>>,
) -> bool {
    let release = pin::package_key(key);
    let before = installed["snapshots"].get(key);
    let record = &doc["snapshots"][key];
    if key == release
        && record.get("transitivePeerDependencies").is_none()
        && before.is_none_or(|r| r.get("transitivePeerDependencies").is_none())
    {
        return true;
    }
    if before.is_none()
        || doc["packages"][release]["resolution"] != installed["packages"][release]["resolution"]
    {
        return false;
    }
    if installed_instance {
        return true;
    }
    if patch::hash_in_key(key).is_some()
        || record.get("transitivePeerDependencies")
            != before.and_then(|r| r.get("transitivePeerDependencies"))
    {
        return false;
    }
    let peers = bindings
        .get_or_insert_with(|| crate::peer::Merger::new([Some(installed), Some(doc), None]));
    let scope = BTreeMap::new();
    peers
        .binding_context(0, key, &scope)
        .zip(peers.binding_context(1, key, &scope))
        .is_some_and(|(a, b)| a == b)
}

/// Evidence available when recovery considers reusing a locked record under
/// the target workspace's readPackage hook.
pub(crate) struct HookWitness<'a> {
    pub(crate) installed: &'a Value,
    selections: Option<&'a graph::PeerSelections>,
    config: &'a WorkspaceConfig,
    registry: Option<&'a RegistryMetadata>,
    rules: manifest::Overrides<'a>,
}

impl<'a> HookWitness<'a> {
    pub(crate) fn new(
        lock: &'a crate::Lockfile,
        config: &'a WorkspaceConfig,
        registry: Option<&'a RegistryMetadata>,
    ) -> Self {
        let installed = lock.project().expect("native project witness");
        Self {
            installed,
            selections: lock.peer_selections(crate::DocumentKind::Project),
            config,
            registry,
            rules: manifest::Overrides::new(installed, config),
        }
    }

    /// The original hook output witnesses exact records. A different
    /// record needs the same concrete peer context and proof of its ordinary
    /// edges from the publication processed by this hook.
    pub(crate) fn admits(&self, doc: &Value, key: &str) -> Result<bool, LockfileError> {
        let release = pin::package_key(key);
        let installed_instance = self.installed["snapshots"]
            .get(key)
            .is_some_and(|r| graph::same_snapshot(r, &doc["snapshots"][key]));
        if installed_instance
            && graph::same_package(
                &self.installed["packages"][release],
                &doc["packages"][release],
            )
        {
            return Ok(true);
        }
        if !self.registry.is_some_and(|r| r.hook_processed)
            || !native_peer_context(doc, self.installed, key, installed_instance, &mut None)
        {
            return Ok(false);
        }
        self.publication_admits(doc, release, &[key])
    }

    pub(crate) fn has_peer_identity(
        &self,
        key: &str,
        body: &Value,
        bindings: Option<&graph::InstancePeers>,
    ) -> bool {
        self.selections.and_then(|table| table.get(key)) == bindings
            && (self.installed["snapshots"].get(key).is_some()
                || (key == pin::package_key(key)
                    && body.get("transitivePeerDependencies").is_none()))
    }

    /// A peer substitution can create new identities in distant consumers or
    /// make a former orphan live. Check the records that this substitution
    /// would publish before committing any of its importer or snapshot edges.
    pub(crate) fn admits_fold(
        &self,
        before: &crate::Lockfile,
        after: &crate::Lockfile,
    ) -> Result<bool, LockfileError> {
        let [old, next] = [before, after].map(|lock| lock.project().expect("fold project"));
        let [old_live, live] = [old, next].map(|doc| {
            graph::reachable_snapshots_from(
                doc,
                graph::section(doc, "importers").into_iter().flatten(),
            )
        });
        let mut changed = Vec::new();
        for key in live {
            let key = key.into_str();
            let record = &next["snapshots"][key];
            if old_live.contains(key)
                && graph::same_snapshot(record, &old["snapshots"][key])
                && after.same_project_peers(before, key)
            {
                continue;
            }
            if !self.has_peer_identity(key, record, after.project_peer_selection(key)) {
                return Ok(false);
            }
            changed.push(key);
        }
        // Request a publication only after every changed peer has a native identity.
        changed.sort_unstable();
        for key in changed {
            if !self.admits(next, key)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn publication_admits(
        &self,
        doc: &Value,
        release: &str,
        snapshots: &[&str],
    ) -> Result<bool, LockfileError> {
        match verify_hook_record(
            self.registry,
            doc,
            self.installed,
            release,
            snapshots,
            self.config,
            &self.rules,
        ) {
            Ok(()) => Ok(true),
            Err(
                e @ LockfileError::ResolutionRequired {
                    request: Some(_), ..
                },
            ) => Err(e),
            Err(_) => Ok(false),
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
        if data.manifest_unavailable(parent) {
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
    Ok(declarations.ordinary.get(name).is_some_and(|declaration| {
        declaration.group == "dependencies" && declaration.specifier == spec
    }) && !declarations.peers.contains_key(name))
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
    verify_publication_record(registry, doc, installed, key, snapshots, config, rules)
}

pub(crate) fn admits_source_record(
    registry: &RegistryMetadata,
    doc: &Value,
    installed: &Value,
    instance: &str,
    config: &WorkspaceConfig,
    rules: &manifest::Overrides<'_>,
) -> Result<bool, LockfileError> {
    if config.resolution.has_pnpmfile() && !registry.hook_processed {
        return Ok(false);
    }
    match verify_publication_record(
        registry,
        doc,
        installed,
        pin::package_key(instance),
        &[instance],
        config,
        rules,
    ) {
        Ok(()) => Ok(true),
        Err(
            e @ LockfileError::ResolutionRequired {
                request: Some(_), ..
            },
        ) => Err(e),
        Err(_) => Ok(false),
    }
}

fn verify_publication_record(
    registry: &RegistryMetadata,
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
    if pin::package_key(key) != key {
        return Err(unresolved());
    }
    let publication = registry.releases.get(key).ok_or_else(|| {
        if registry.manifest_unavailable(key) {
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
                if let Some(declaration) = declarations.ordinary.get(name) {
                    if group != declaration.group {
                        return Err(unresolved());
                    }
                } else if !declarations.peers.contains_key(name) {
                    return Err(unresolved());
                }
            }
        }
    }
    for (name, declaration) in &declarations.ordinary {
        let group = declaration.group;
        let spec = &declaration.specifier;
        let locked = doc["snapshots"][key][group][name]
            .as_str()
            .ok_or_else(unresolved)?;
        if crate::model::catalog::is_tarball_url(spec) {
            if !pin::version_from_pin(name, name, locked)
                .is_some_and(|url| crate::model::catalog::same_url(url, spec))
                || installed["snapshots"][key][group][name] != locked
                || installed["packages"][release]["resolution"]
                    != doc["packages"][release]["resolution"]
            {
                return Err(unresolved());
            }
            continue;
        }
        if accepts_pin(name, spec, locked, doc, config) {
            continue;
        }
        let (target, selector) = config.registry_request(name, spec);
        if selector != "*" && (!pin::is_dist_tag(selector) || config.valid_registry_range(selector))
        {
            return Err(unresolved());
        }
        let version = pin::version_from_pin(name, target, pin::package_key(locked))
            .filter(|v| config.valid_version(v))
            .ok_or_else(unresolved)?;
        let selected = registry.selected(target, selector).ok_or_else(|| {
            request(
                unresolved(),
                RegistryRequest::version(target, selector, config.runner_semantics()),
            )
        })?;
        if selected.rsplit_once('@') != Some((target, version)) {
            return Err(unresolved());
        }
    }
    Ok(())
}

#[cfg(test)]
mod availability_contracts {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_unavailable_processed_publication_cannot_establish_a_dependency() {
        let mut registry = RegistryMetadata::for_pnpmfile();
        registry.skip_manifest("host", "1.0.0");
        let config = WorkspaceConfig::default();
        let doc = json!({"packages":{"host@1.0.0":{"resolution":{}}}});
        let rules = manifest::Overrides::new(&doc, &config);
        assert!(
            !hook_requires_dependency(
                Some(&registry),
                &config,
                &rules,
                &doc,
                "host@1.0.0",
                "leaf",
                "^1"
            )
            .unwrap()
        );
    }
}
