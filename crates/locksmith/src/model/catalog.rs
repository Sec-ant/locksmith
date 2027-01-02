//! Match catalog declarations and resolved pins against dependency references.
use crate::{Value, WorkspaceConfig, model::graph, model::pin};

/// A catalog declaration paired with the effective registry interpretation.
/// Construct once from the runner or observed importer evidence; downstream
/// code must not re-normalize an already interpreted npm: selector.
#[derive(Clone, Copy)]
pub(crate) struct CatalogSpecifier<'a, 'c> {
    declared: &'a str,
    effective: &'a str,
    runner: crate::RunnerSemantics<'c>,
}

/// Identity of an ambiguous npm: declaration, independent of its release pin.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CatalogIdentity {
    Declared,
    OwnNameRange,
}

impl<'a, 'c> CatalogSpecifier<'a, 'c> {
    fn configured(declared: &'a str, config: Option<&'c WorkspaceConfig>) -> Self {
        let effective = config.map_or(declared, |config| config.registry_specifier(declared));
        Self::interpreted(declared, effective, config)
    }

    pub(super) fn with_pin(
        declared: &'a str,
        reference: &str,
        config: Option<&'c WorkspaceConfig>,
    ) -> Self {
        Self::interpreted(
            declared,
            pin::pinned_specifier(declared, reference, config),
            config,
        )
    }

    fn interpreted(
        declared: &'a str,
        effective: &'a str,
        config: Option<&'c WorkspaceConfig>,
    ) -> Self {
        Self {
            declared,
            effective,
            runner: config.map_or_else(
                || crate::RunnerSemantics::for_version(None),
                WorkspaceConfig::runner_semantics,
            ),
        }
    }

    /// A shared catalog must have one interpretation. When no registry
    /// importer has recorded evidence, use the configured default.
    pub(crate) fn from_pins<'b>(
        declared: &'a str,
        pins: impl Iterator<Item = &'b str>,
        config: &'c WorkspaceConfig,
    ) -> Option<Self> {
        Self::from_identities(
            declared,
            pins.filter(|pin| !pin.starts_with("link:"))
                .map(|reference| Self::with_pin(declared, reference, Some(config)).identity()),
            config,
        )
    }

    pub(crate) fn from_identities(
        declared: &'a str,
        mut identities: impl Iterator<Item = CatalogIdentity>,
        config: &'c WorkspaceConfig,
    ) -> Option<Self> {
        let configured = Self::configured(declared, Some(config));
        if config.pnpm_version.is_some() || configured.effective == declared {
            return Some(configured);
        }
        let identity = identities.next().unwrap_or(configured.identity());
        identities
            .all(|other| other == identity)
            .then(|| match identity {
                CatalogIdentity::Declared => Self::interpreted(declared, declared, Some(config)),
                CatalogIdentity::OwnNameRange => configured,
            })
    }

    fn identity(self) -> CatalogIdentity {
        if self.effective == self.declared {
            CatalogIdentity::Declared
        } else {
            CatalogIdentity::OwnNameRange
        }
    }

    /// A malformed importer record is not a registry identity witness. A
    /// stale but well-formed release still attests its package identity.
    pub(crate) fn evidence_identity(
        name: &str,
        declared: &str,
        record: &Value,
        config: &WorkspaceConfig,
    ) -> Option<CatalogIdentity> {
        let reference = pin::ImporterReference::from_record(record)?
            .snapshot()?
            .as_str();
        let interpreted = CatalogSpecifier::with_pin(declared, reference, Some(config));
        let (target, _) = interpreted.target_range(name);
        let version = pin::version_from_pin(name, target, pin::package_key(reference))?;
        config
            .valid_version(version)
            .then(|| interpreted.identity())
    }

    pub(crate) fn declared(self) -> &'a str {
        self.declared
    }

    /// Test a release against this already interpreted declaration, without
    /// inferring a new registry identity from the candidate pin.
    pub(crate) fn range_accepts(self, name: &str, reference: &str) -> bool {
        let (target, range) = pin::alias(self.effective).unwrap_or((name, self.effective));
        let Some(version) = pin::version_from_pin(name, target, pin::package_key(reference)) else {
            return false;
        };
        crate::DependencyRange::parse(range, self.runner)
            .zip(crate::DependencyVersion::parse(version, self.runner))
            .is_some_and(|(range, version)| range.matches(&version))
    }

    /// Return the header version together with retention evidence, so
    /// callers never need to reinterpret the alias-qualified reference.
    pub(crate) fn retained_version(
        self,
        source: &Value,
        name: &str,
        specifier: &str,
        reference: &'a str,
        recorded: Option<&str>,
        config: &WorkspaceConfig,
    ) -> Option<&'a str> {
        if self.effective.starts_with("file:") {
            // The catalog names the file. Only a complete source can attest
            // the package behind an aliased directory or archive.
            return file_artifact_matches(source, name, self.effective, reference, None)
                .then_some(self.effective);
        }
        let (target, _) = pin::alias(self.effective).unwrap_or((name, self.effective));
        let version = pin::version_from_pin(name, target, pin::package_key(reference))?;
        pin::retains_interpreted_release(
            name,
            specifier,
            self.effective,
            reference,
            recorded,
            config,
        )
        .then_some(version)
    }

    pub(crate) fn consumer_fits(
        self,
        document: &Value,
        name: &str,
        reference: &str,
        entry: Option<&Value>,
    ) -> bool {
        if let Some(entry) = entry {
            let Some(version) = self.entry_version(entry) else {
                return false;
            };
            if pin_matches(document, name, Some(self.effective), version, reference) {
                return true;
            }
            if self.shared_registry_release(name, reference).is_some() {
                return false;
            }
        }
        self.range_accepts(name, reference)
    }

    /// The release this runner compares with the catalog header on frozen install.
    pub(crate) fn shared_registry_release<'p>(
        self,
        name: &str,
        reference: &'p str,
    ) -> Option<&'p str> {
        let raw = pin::package_key(reference);
        let target = pin::alias(self.effective).map_or(name, |(target, _)| target);
        let release = pin::version_from_pin(name, target, raw)?;
        (self.runner.checks_catalog_release(raw != release)
            && crate::DependencyVersion::parse(release, self.runner).is_some())
        .then_some(release)
    }

    pub(crate) fn target_range(self, name: &'a str) -> (&'a str, &'a str) {
        pin::alias(self.effective).unwrap_or((name, self.effective))
    }

    pub(crate) fn registry_request(self, name: &str) -> Option<crate::RegistryRequest> {
        crate::RegistryRequest::version(name, self.effective, self.runner)
    }

    pub(crate) fn matches_header_pin(
        self,
        document: &Value,
        name: &str,
        entry: &Value,
        reference: &str,
    ) -> bool {
        entry["specifier"] == self.declared
            && entry["version"].as_str().is_some_and(|version| {
                pin_matches(document, name, Some(self.effective), version, reference)
            })
    }

    pub(crate) fn tarball_url(self) -> Option<&'a str> {
        is_tarball_url(self.effective).then_some(self.effective)
    }

    pub(crate) fn same_effective(self, other: CatalogSpecifier<'_, '_>) -> bool {
        self.effective == other.effective
    }

    pub(crate) fn version_fits(self, version: &str, recorded_matches: bool) -> bool {
        if let Some(path) = self.effective.strip_prefix("file:") {
            return file_version_matches(path, version);
        }
        let range = pin::alias(self.effective).map_or(self.effective, |(_, range)| range);
        match crate::DependencyRange::parse(range, self.runner) {
            Some(wanted) => crate::DependencyVersion::parse(version, self.runner)
                .is_some_and(|pin| range == "*" || wanted.matches(&pin)),
            None => recorded_matches,
        }
    }

    pub(crate) fn entry_version(self, entry: &Value) -> Option<&str> {
        let version = entry["version"].as_str()?;
        (entry["specifier"] == self.declared
            && self.version_fits(version, self.effective == self.declared))
        .then_some(version)
    }

    /// JavaScript writers can store the member release for a qualified
    /// directory. An unpinned reader accepts either writer's encoding.
    fn legacy_member_release(self, entry: &Value) -> bool {
        if self.runner.native_resolver() {
            return false;
        }
        let Some(version) = entry["version"].as_str() else {
            return false;
        };
        if let Some(request) = self.effective.strip_prefix("workspace:") {
            let request = request.trim();
            let range = if request.starts_with('.') {
                "*"
            } else {
                pin::workspace_request("", request).1
            };
            return !version.starts_with("file:")
                && !version.starts_with("link:")
                && super::workspace_links::frozen_member_version(self.runner, range, version);
        }
        crate::DependencyVersion::parse(version, self.runner).is_some()
            && self.version_fits(version, true)
    }

    pub(crate) fn link_entry_fits(self, entry: &Value) -> bool {
        (entry["specifier"] == self.declared && entry["version"] == self.declared)
            || (!self.runner.checks_catalog_link() && self.entry_version(entry).is_some())
    }
}

pub(crate) fn entry_version<'a>(
    specifier: &str,
    entry: &'a Value,
    configuration: Option<&WorkspaceConfig>,
) -> Option<&'a str> {
    CatalogSpecifier::configured(specifier, configuration).entry_version(entry)
}

pub(crate) type Consumers<'a> =
    std::collections::BTreeMap<(&'a str, &'a str), Vec<(&'a String, &'static str, &'a Value)>>;

pub(crate) fn consumers(document: &Value) -> Consumers<'_> {
    let mut consumers = Consumers::new();
    for (id, root) in super::schema::section(document, "importers")
        .into_iter()
        .flatten()
    {
        for group in super::schema::DEPENDENCY_GROUPS {
            for (name, dep) in super::schema::section(root, group).into_iter().flatten() {
                if let Some(catalog) = dep["specifier"]
                    .as_str()
                    .and_then(super::schema::catalog_name)
                {
                    consumers
                        .entry((catalog, name.as_str()))
                        .or_default()
                        .push((id, group, dep));
                }
            }
        }
    }
    consumers
}

/// An explicit update selects the installed header of the slot used by
/// the final importer. The runner decides which other consumers share it.
pub(crate) fn requested<'a>(
    consumers: &Consumers<'_>,
    catalog: &str,
    name: &str,
    keep: &'a std::collections::BTreeSet<(String, String)>,
) -> Option<&'a str> {
    keep.iter().find_map(|(id, alias)| {
        (alias == name
            && consumers
                .get(&(catalog, name))
                .is_some_and(|users| users.iter().any(|&(importer, _, _)| importer == id)))
        .then_some(id.as_str())
    })
}

/// pnpm strips the real name from a qualified directory locator for the
/// catalog header. Bare directories and links use the declaration instead.
#[derive(Clone, Copy)]
pub(crate) struct LocalConsumer<'d> {
    pub base: &'d str,
    pub path: &'d str,
    qualified_file: Option<&'d str>,
}

impl<'d> LocalConsumer<'d> {
    pub(crate) fn version(self, declared: &'d str) -> &'d str {
        self.qualified_file.unwrap_or(declared)
    }

    pub(crate) fn fits(self, spec: CatalogSpecifier<'_, '_>, entry: &Value) -> bool {
        match self.qualified_file {
            Some(version) => {
                entry["specifier"] == spec.declared()
                    && (entry["version"] == version || spec.legacy_member_release(entry))
            }
            None => spec.link_entry_fits(entry),
        }
    }
}

/// A file locator by itself is not evidence of an injected workspace member.
pub(crate) fn local_consumer<'d>(
    doc: &'d Value,
    importer: &'d str,
    name: &str,
    reference: &'d str,
    spec: Option<CatalogSpecifier<'_, '_>>,
) -> Option<LocalConsumer<'d>> {
    // An explicit artifact declaration takes precedence over injection
    // settings and any stale link left by a previous workspace selection.
    if spec.is_some_and(|s| s.declared().starts_with("file:")) {
        return None;
    }
    if let Some(path) = reference.strip_prefix("link:") {
        return Some(LocalConsumer {
            base: importer,
            path,
            qualified_file: None,
        });
    }
    if doc["settings"]["injectWorkspacePackages"] != true
        && doc["importers"][importer]["dependenciesMeta"][name]["injected"] != true
    {
        return None;
    }
    let (package, path) = super::workspace_links::directory_target(doc, name, reference)?;
    if let Some(spec) = spec {
        let matches =
            if let Some(request) = spec.declared().strip_prefix("workspace:").map(str::trim) {
                request.starts_with('.') || pin::workspace_request(name, request).0 == package
            } else {
                let (target, selector) = spec.target_range(name);
                target == package && spec.runner.implicit_workspace_selector(selector)
            };
        if !matches {
            return None;
        }
    }
    let qualified_file = reference
        .strip_prefix(package)
        .and_then(|s| s.strip_prefix('@'))
        .and_then(|s| s.get(..("file:".len() + path.len())));
    Some(LocalConsumer {
        base: ".",
        path,
        qualified_file,
    })
}

/// Keep the source declaration when every catalog consumer is local.
/// A fresh optional tag can also select a member without a registry pin.
pub(crate) fn record_linked_catalogs(
    doc: &mut Value,
    config: &WorkspaceConfig,
    source: Option<&Value>,
) {
    let platforms = config.resolution_platforms().is_some();
    if config.catalogs.is_empty() || (source.is_none() && !platforms) {
        return;
    }
    let mut updates = Vec::new();
    for ((slot, name), users) in consumers(doc) {
        let entry = &doc["catalogs"][slot][name];
        let original = source.map(|input| &input["catalogs"][slot][name]);
        let Some(spec) = entry["specifier"]
            .as_str()
            .or_else(|| original?["specifier"].as_str())
        else {
            continue;
        };
        let interpreted = CatalogSpecifier::configured(spec, Some(config));
        let mut versions = users.iter().map(|(id, _, dep)| {
            let pin = local_consumer(doc, id, name, dep["version"].as_str()?, Some(interpreted))?;
            Some(pin.version(spec))
        });
        let Some(Some(version)) = versions.next() else {
            continue;
        };
        if versions.any(|other| other != Some(version)) {
            continue;
        }
        let (_, selector) = config.registry_request(name, spec);
        let recorded = original.is_some_and(|old| {
            old["specifier"] == spec
                && old["version"] == version
                && config
                    .catalogs
                    .get(slot)
                    .and_then(|deps| deps.get(name))
                    .is_some_and(|declared| declared == spec)
        });
        let tagged = platforms
            && users
                .iter()
                .any(|(_, group, _)| *group == "optionalDependencies")
            && pin::is_dist_tag(selector)
            && !config.valid_range(selector);
        let linked = config.runner_semantics().checks_catalog_link() && entry.is_object();
        if entry["version"] != version && (linked || recorded || tagged) {
            updates.push((
                slot.to_owned(),
                name.to_owned(),
                spec.to_owned(),
                version.to_owned(),
            ));
        }
    }
    for (slot, name, spec, version) in updates {
        let pin = &mut doc["catalogs"][slot][name];
        pin["specifier"] = Value::String(spec);
        pin["version"] = Value::String(version);
    }
}

pub(crate) fn link_entry_fits(
    specifier: &str,
    entry: &Value,
    configuration: Option<&WorkspaceConfig>,
) -> bool {
    CatalogSpecifier::configured(specifier, configuration).link_entry_fits(entry)
}

/// pnpm can retain distinct catalog and importer pins within the declared range.
pub(crate) fn consumer_fits(
    document: &Value,
    name: &str,
    spec: &str,
    reference: &str,
    entry: Option<&Value>,
    configuration: Option<&WorkspaceConfig>,
) -> bool {
    CatalogSpecifier::with_pin(spec, reference, configuration)
        .consumer_fits(document, name, reference, entry)
}

pub(crate) fn accepts_pin(
    name: &str,
    specifier: &str,
    reference: &str,
    metadata: &Value,
    configuration: &WorkspaceConfig,
) -> bool {
    accepts_pin_from(
        name,
        specifier,
        reference,
        metadata,
        metadata,
        configuration,
    )
}

// A merge's final catalog header and the candidate's package record may come from different locks.
pub(crate) fn accepts_pin_from(
    name: &str,
    specifier: &str,
    reference: &str,
    metadata: &Value,
    source: &Value,
    configuration: &WorkspaceConfig,
) -> bool {
    if let Some(catalog) = super::schema::catalog_name(specifier) {
        let Some(entry) = metadata
            .get("catalogs")
            .and_then(|v| v.get(catalog))
            .and_then(|v| v.get(name))
        else {
            return false;
        };
        let Some(version) = entry.get("version").and_then(Value::as_str) else {
            return false;
        };
        let spec = entry["specifier"]
            .as_str()
            .map(|s| pin::pinned_specifier(s, reference, Some(configuration)));
        return pin_matches(source, name, spec, version, reference);
    }
    let specifier = pin::pinned_specifier(specifier, reference, Some(configuration));
    pin::range_accepts(name, specifier, reference, configuration)
        || pin::exact_legacy_release_matches(name, specifier, reference, configuration)
}

/// A locked local directory or archive must identify the same path in the
/// snapshot key and its package record. This does not consult the filesystem.
fn file_artifact_matches(
    document: &Value,
    name: &str,
    specifier: &str,
    reference: &str,
    file_roots: Option<crate::FileRoots<'_>>,
) -> bool {
    let Some(path) = specifier.strip_prefix("file:") else {
        return false;
    };
    let key = graph::snapshot_key(name, reference, graph::section(document, "snapshots"));
    if document["snapshots"].get(&key).is_none() {
        return false;
    }
    let resolution = &document["packages"][pin::package_key(&key)]["resolution"];
    pin::package_parts(&key)
        .and_then(|(_, locator)| super::workspace_links::recorded_file(resolution, locator))
        .is_some_and(|(recorded, _)| {
            super::workspace_links::same_file_target(path, recorded, file_roots)
        })
}

/// Non-registry artifact selectors require positive evidence for their
/// precise target. None means the selector is not a direct artifact selector.
pub(crate) fn direct_snapshot_artifact_matches(
    document: &Value,
    name: &str,
    specifier: &str,
    reference: &str,
    file_roots: Option<crate::FileRoots<'_>>,
) -> Option<bool> {
    if specifier.starts_with("link:") {
        return Some(super::workspace_links::same_link_target(
            specifier, reference,
        ));
    }
    if specifier.starts_with("file:") {
        return Some(file_artifact_matches(
            document, name, specifier, reference, file_roots,
        ));
    }
    if is_tarball_url(specifier) {
        let key = graph::snapshot_key(name, reference, graph::section(document, "snapshots"));
        if document["snapshots"].get(&key).is_none() {
            return Some(false);
        }
        return Some(
            tarball_snapshot_key(name, specifier, reference)
                .and_then(|key| document["packages"].get(pin::package_key(&key)))
                .and_then(|record| record["version"].as_str())
                .is_some_and(|version| {
                    tarball_record_matches(document, name, specifier, reference, version)
                        == Some(true)
                }),
        );
    }
    None
}

/// Check the actual locked artifact for non-registry selectors, rather than
/// interpreting an opaque spelling as a registry range.
pub(crate) fn snapshot_selector_matches(
    document: &Value,
    configuration: &WorkspaceConfig,
    name: &str,
    specifier: &str,
    reference: &str,
    file_roots: Option<crate::FileRoots<'_>>,
) -> bool {
    direct_snapshot_artifact_matches(document, name, specifier, reference, file_roots)
        .unwrap_or_else(|| accepts_pin(name, specifier, reference, document, configuration))
}

pub(crate) fn is_tarball_url(spec: &str) -> bool {
    spec.starts_with("https://") || spec.starts_with("http://")
}

// pnpm serializes the declared URL with the WHATWG URL parser and can escape
// literal parentheses in references. Keep the lock's spelling for key lookup.
fn http_url(text: &str) -> Option<url::Url> {
    is_tarball_url(text)
        .then(|| url::Url::parse(text).ok())
        .flatten()
}

fn unescaped_url(url: &url::Url) -> String {
    url.as_str().replace("%28", "(").replace("%29", ")")
}

/// Pool equivalent URL spellings even when a literal trailing group is
/// stripped from pnpm's package key. Exact URL and snapshot checks follow.
pub(crate) fn tarball_index_key(locator: &str) -> String {
    let normalized = http_url(locator).map(|url| unescaped_url(&url));
    pin::package_key(normalized.as_deref().unwrap_or(locator)).to_owned()
}

pub(crate) fn same_url(actual: &str, declared: &str) -> bool {
    actual == declared
        || http_url(actual)
            .zip(http_url(declared))
            .is_some_and(|(a, b)| a == b || unescaped_url(&a) == unescaped_url(&b))
}

// An immutable redirect may point at another HTTP origin. The lock binds that
// download to the declared package key with its recorded content digest.
pub(crate) fn content_digest(resolution: &Value) -> bool {
    resolution["integrity"].as_str().is_some_and(|s| {
        s.split_ascii_whitespace()
            .any(super::registry::valid_digest)
    })
}

/// URL-keyed importer references retain the lockfile spelling, including aliases.
pub(crate) fn tarball_references(
    doc: &Value,
) -> std::collections::HashMap<(&str, &str), Vec<&str>> {
    let mut refs = std::collections::HashMap::<_, Vec<_>>::new();
    for importer in super::schema::section(doc, "importers")
        .into_iter()
        .flat_map(|m| m.values())
    {
        for group in super::schema::DEPENDENCY_GROUPS {
            for (name, edge) in super::schema::section(importer, group)
                .into_iter()
                .flatten()
            {
                if let Some(catalog) = edge["specifier"]
                    .as_str()
                    .and_then(super::schema::catalog_name)
                    && let Some(pin) = edge["version"].as_str().filter(|s| s.contains("://"))
                {
                    refs.entry((catalog, name.as_str())).or_default().push(pin);
                }
            }
        }
    }
    refs
}

pub(crate) fn tarball_snapshot_key(name: &str, url: &str, reference: &str) -> Option<String> {
    // The declared URL determines where its path/query ends. A literal "(peer@1)"
    // in that URL is indistinguishable from a suffix without this evidence.
    let (package, mut candidate) =
        if reference.starts_with("http://") || reference.starts_with("https://") {
            (name, reference)
        } else {
            let (i, _) = reference.match_indices('@').find(|(i, _)| {
                let tail = &reference[i + 1..];
                tail.starts_with("http://") || tail.starts_with("https://")
            })?;
            if i == 0 {
                return None;
            }
            (&reference[..i], &reference[i + 1..])
        };
    let literal_prefix = candidate
        .strip_prefix(url)
        .is_some_and(|tail| tail.starts_with('('));
    while !(candidate == url || !literal_prefix && same_url(candidate, url)) {
        candidate = pin::without_last_peer_suffix(candidate)?;
    }
    Some(format!("{package}@{candidate}"))
}

fn file_version_matches(path: &str, version: &str) -> bool {
    version
        .strip_prefix("file:")
        .is_some_and(|v| super::workspace_links::same_path_target(path, v))
}

fn pin_matches(
    document: &Value,
    name: &str,
    spec: Option<&str>,
    version: &str,
    reference: &str,
) -> bool {
    if let Some(file) = spec
        && let Some(path) = file.strip_prefix("file:")
    {
        return file_version_matches(path, version)
            && file_artifact_matches(document, name, file, reference, None);
    }
    if let Some(url) = spec.filter(|s| is_tarball_url(s)) {
        return tarball_record_matches(document, name, url, reference, version) == Some(true);
    }
    let pin = pin::package_key(reference);
    if let Some(request) = spec.and_then(|s| s.strip_prefix("workspace:"))
        && let Some(path) = version.strip_prefix("file:")
    {
        return pin::file_pin(name, reference).is_some_and(|(package, pinned_path)| {
            pinned_path == path
                && (request.starts_with('.') || package == pin::workspace_request(name, request).0)
        });
    }
    let target = spec.and_then(pin::alias).map_or(name, |(target, _)| target);
    pin::version_from_pin(name, target, pin) == Some(version)
}

/// A direct tarball is keyed by its URL (or `real-package@URL` for aliases),
/// while the `packages` map key strips trailing `(...)` groups like pnpm does.
/// A matching key with an absent package record can still be filled by repair.
pub(crate) fn tarball_record_matches(
    document: &Value,
    name: &str,
    url: &str,
    reference: &str,
    version: &str,
) -> Option<bool> {
    let Some(snapshot_key) = tarball_snapshot_key(name, url, reference) else {
        return Some(false);
    };
    let matches = |package: &Value| {
        package["resolution"]["tarball"]
            .as_str()
            .is_some_and(|tarball| {
                same_url(tarball, url)
                    || http_url(tarball).is_some() && content_digest(&package["resolution"])
            })
            && (same_url(version, url) || package["version"].as_str() == Some(version))
    };
    let packages = &document["packages"];
    packages
        .get(pin::package_key(&snapshot_key))
        .or_else(|| packages.get(&snapshot_key))
        .map(matches)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn artifact_scope_and_protocol_are_part_of_snapshot_evidence() {
        let cfg = WorkspaceConfig::default();
        let doc = json!({"snapshots":{"leaf@file:vendor/leaf.tgz":{},"leaf@https://example.org/leaf.tgz":{},"leaf@1.0.0":{}},"packages":{
            "leaf@file:vendor/leaf.tgz":{"resolution":{"tarball":"file:vendor/leaf.tgz"},"version":"1.0.0"},
            "leaf@https://example.org/leaf.tgz":{"resolution":{"tarball":"https://example.org/leaf.tgz"},"version":"1.0.0"},
            "leaf@1.0.0":{"resolution":{}}}});
        for (spec, pin, expected) in [
            ("file:vendor\\leaf.tgz", "file:vendor/leaf.tgz", true),
            ("file:./vendor/leaf.tgz", "file:vendor/leaf.tgz", true),
            ("file:~/vendor/leaf.tgz", "file:vendor/leaf.tgz", false),
            ("file:/vendor/leaf.tgz", "file:vendor/leaf.tgz", false),
            (
                "https://example.org/leaf.tgz",
                "https://example.org/leaf.tgz",
                true,
            ),
            ("https://example.org/leaf.tgz", "1.0.0", false),
            (
                "https://example.org/elsewhere.tgz",
                "https://example.org/leaf.tgz",
                false,
            ),
            ("link:./vendor/leaf", "link:vendor/leaf", true),
            ("link:/../vendor/leaf", "link:/vendor/leaf", true),
            ("link:/vendor/..", "link:/", true),
            ("link:C:/vendor/./leaf", "link:C:/vendor/leaf", true),
            ("link:C:/vendor/leaf", "link:D:/vendor/leaf", false),
            ("link:C:vendor/leaf", "link:C:/vendor/leaf", false),
            (
                "link://server/share/../leaf",
                "link://server/share/leaf",
                cfg!(windows),
            ),
            (
                "link://server/share/../leaf",
                "link:/server/leaf",
                !cfg!(windows),
            ),
            ("link://server/share", "link://server/share/.", true),
            (
                "link://server/share/leaf",
                "link://server/other/leaf",
                false,
            ),
            (
                "link://server/share/leaf",
                "link:/server/share/leaf",
                !cfg!(windows),
            ),
            ("^1", "1.0.0", true),
        ] {
            assert_eq!(
                snapshot_selector_matches(&doc, &cfg, "leaf", spec, pin, None),
                expected,
                "{spec} {pin}"
            );
        }
    }

    #[test]
    fn http_artifact_evidence_requires_the_selected_peer_instance() {
        let url = "https://example.org/leaf.tgz";
        let release = format!("leaf@{url}");
        let selected = format!("{release}(peer@1.0.0)");
        let mut doc = json!({"packages":{&release:{"resolution":{"tarball":url},"version":"1.0.0"}},
            "snapshots":{&release:{},format!("{release}(peer@2.0.0)"): {}}});
        for (name, pin) in [
            ("leaf", format!("{url}(peer@1.0.0)")),
            ("alias", selected.clone()),
        ] {
            assert_eq!(
                direct_snapshot_artifact_matches(&doc, name, url, &pin, None),
                Some(false)
            );
            doc["snapshots"][&selected] = json!({});
            assert_eq!(
                direct_snapshot_artifact_matches(&doc, name, url, &pin, None),
                Some(true)
            );
            doc["snapshots"].as_object_mut().unwrap().remove(&selected);
        }
    }

    #[test]
    fn a_qualified_directory_only_accepts_compatible_legacy_releases() {
        let local = LocalConsumer {
            base: ".",
            path: "lib",
            qualified_file: Some("file:lib"),
        };
        let relative = "workspace:../lib";
        let spec = CatalogSpecifier::configured(relative, None);
        assert!(!local.fits(spec, &json!({"specifier":relative})));
        assert!(local.fits(spec, &json!({"specifier":relative,"version":"1.0.0"})));
        for (range, version, fits) in [
            ("1", "1", true),
            ("2", "1", false),
            ("*", "file:other", false),
        ] {
            let spec = format!("workspace:lib@{range}");
            let interpreted = CatalogSpecifier::configured(&spec, None);
            let entry = json!({"specifier":spec,"version":version});
            assert_eq!(local.fits(interpreted, &entry), fits);
        }
        for spec in ["workspace:lib@^1", "npm:lib@^1"] {
            let interpreted = CatalogSpecifier::configured(spec, None);
            for (header, fits) in [("1.0.0", true), ("2.0.0", false), ("file:other", false)] {
                let entry = json!({"specifier":spec,"version":header});
                assert_eq!(local.fits(interpreted, &entry), fits);
            }
        }
    }

    #[test]
    fn one_local_consumer_cannot_rewrite_a_shared_registry_header() {
        let config = WorkspaceConfig::from_pnpm_version(
            &json!({"catalog":{"lib":"^1"}}),
            &"12.31.0".parse().unwrap(),
        )
        .unwrap();
        for (first, second) in [("link:lib", "1.0.0"), ("1.0.0", "link:../lib")] {
            let mut doc = json!({
                "catalogs":{"default":{"lib":{"specifier":"^1","version":"1.0.0"}}},
                "importers":{
                    ".":{"dependencies":{"lib":{"specifier":"catalog:","version":first}}},
                    "app":{"dependencies":{"lib":{"specifier":"catalog:","version":second}}},
                    "lib":{}
                }
            });
            let original = doc.clone();
            record_linked_catalogs(&mut doc, &config, Some(&original));
            assert_eq!(doc, original);
        }
    }

    #[test]
    fn local_artifact_evidence_requires_the_selected_snapshot() {
        let doc = json!({"packages":{"leaf@file:vendor/leaf":{"resolution":{"type":"directory","directory":"vendor/leaf"}}},"snapshots":{}});
        assert!(!file_artifact_matches(
            &doc,
            "leaf",
            "file:vendor/leaf",
            "1.0.0",
            None
        ));
        assert!(!file_artifact_matches(
            &doc,
            "leaf",
            "file:vendor/leaf",
            "file:vendor/leaf",
            None
        ));
        assert!(!file_artifact_matches(
            &doc,
            "leaf",
            "^1",
            "file:vendor/leaf",
            None
        ));
        let mut complete = doc;
        complete["snapshots"]["leaf@file:vendor/leaf"] = json!({});
        assert!(file_artifact_matches(
            &complete,
            "leaf",
            "file:vendor/leaf",
            "file:vendor/leaf",
            None
        ));
    }

    #[test]
    fn shared_catalog_interpretation_requires_consistent_evidence() {
        let unknown = WorkspaceConfig::default();
        // Workspace links never identify the underlying registry package,
        // even when their authored declaration is an ambiguous npm shorthand.
        assert!(
            CatalogSpecifier::evidence_identity(
                "tool",
                "npm:1",
                &json!({"specifier":"catalog:", "version":"link:../tool"}),
                &unknown,
            )
            .is_none()
        );
        for (pins, expected) in [
            (vec![], Some(("tool", "1"))),
            (vec!["link:../tool"], Some(("tool", "1"))),
            (vec!["1@2.0.0", "1@2.1.0"], Some(("1", "*"))),
            (vec!["1.2.0", "1.3.0"], Some(("tool", "1"))),
            (vec!["1@2.0.0", "1.2.0"], None),
        ] {
            let actual = CatalogSpecifier::from_pins("npm:1", pins.into_iter(), &unknown)
                .map(|spec| spec.target_range("tool"));
            assert_eq!(actual, expected);
        }
        for (runner, expected) in [("10.34.9", ("1", "*")), ("12.21.0", ("tool", "1"))] {
            let config =
                WorkspaceConfig::from_pnpm_version(&json!({}), &runner.parse().unwrap()).unwrap();
            let actual =
                CatalogSpecifier::from_pins("npm:1", ["1@2.0.0", "1.2.0"].into_iter(), &config)
                    .unwrap();
            assert_eq!(actual.target_range("tool"), expected);
        }
    }

    #[test]
    fn recorded_catalog_entries_use_runner_membership() {
        // Native pnpm 10.34.9 and 11.28.12 preserve this catalog range
        // and local release pin; the native 12 resolver rejects the range.
        let spec = "> =1.0.0";
        let entry = json!({"specifier":spec,"version":"1.2.0"});
        let invalid = json!({"specifier":spec,"version":"0.9.0"});
        for runner in ["9.15.9", "10.34.9", "11.28.12", "12.21.0"] {
            let config =
                WorkspaceConfig::from_pnpm_version(&json!({}), &runner.parse().unwrap()).unwrap();
            let legacy = !runner.starts_with("12.");
            assert_eq!(
                entry_version(spec, &entry, Some(&config)),
                legacy.then_some("1.2.0")
            );
            assert!(entry_version(spec, &invalid, Some(&config)).is_none());
            assert_eq!(link_entry_fits(spec, &entry, Some(&config)), legacy);
            assert_eq!(
                consumer_fits(
                    &json!({}),
                    "leaf",
                    spec,
                    "1.2.0",
                    Some(&entry),
                    Some(&config)
                ),
                legacy
            );
            assert!(!consumer_fits(
                &json!({}),
                "leaf",
                spec,
                "0.9.0",
                Some(&invalid),
                Some(&config)
            ));
            assert!(
                CatalogSpecifier::configured("stable", Some(&config)).version_fits("1.2.0", true)
            );
        }
        assert!(entry_version(spec, &entry, None).is_none());
    }
}
