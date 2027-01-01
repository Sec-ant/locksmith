//! Resolve local dependencies against the final workspace manifests.
mod directory;
pub(crate) use directory::Directory;

use crate::{
    LockfileError, Value, WorkspaceConfig,
    model::error::{mismatch, missing},
    model::graph,
    model::pin,
    model::pin::workspace_request,
};
use std::{
    borrow::Cow,
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet, HashMap},
};

pub(crate) fn same_link_pin(left: &str, right: &str) -> bool {
    left == right || matches!((left, right), ("link:", "link:.") | ("link:.", "link:"))
}

// An extension declaration can retain the author's relative path spelling.
pub(crate) fn same_link_target(spec: &str, pin: &str) -> bool {
    if same_link_pin(spec, pin) {
        return true;
    }
    let (Some(left), Some(right)) = (spec.strip_prefix("link:"), pin.strip_prefix("link:")) else {
        return false;
    };
    same_path_target(left, right)
}

/// Local path evidence has distinct roots. A host-specific absolute path
/// cannot be re-anchored to a workspace or home directory without more evidence.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum LocalPathIdentity {
    Workspace(String),
    Home(String),
    Absolute(String),
}

pub(crate) fn local_path_identity(path: &str) -> LocalPathIdentity {
    let path = path.replace('\\', "/");
    if let Some(below) = path.strip_prefix("~/") {
        return LocalPathIdentity::Home(graph::linked_importer(".", below));
    }

    // Use host path semantics: on POSIX, even "a:" is an ordinary directory.
    let native = std::path::Path::new(&path);
    let end = match native.components().next() {
        Some(std::path::Component::RootDir) => 0,
        #[cfg(windows)]
        Some(std::path::Component::Prefix(prefix)) => {
            if !native.is_absolute() {
                // Drive-relative paths depend on that drive's working directory.
                return LocalPathIdentity::Absolute(path);
            }
            prefix.as_os_str().len()
        }
        _ => return LocalPathIdentity::Workspace(graph::linked_importer(".", &path)),
    };
    let (root, rest) = path.split_at(end);
    let normal = graph::linked_importer(".", rest);
    let below = match normal.trim_start_matches("../") {
        "." | ".." => "",
        below => below,
    };
    LocalPathIdentity::Absolute(format!("{root}/{below}"))
}

pub(crate) fn same_path_target(left: &str, right: &str) -> bool {
    left == right || local_path_identity(left) == local_path_identity(right)
}

/// Absolute directories used to interpret local file selectors from a workspace.
/// No files are opened and symlinks are not followed.
#[derive(Debug, Clone, Copy)]
pub struct FileRoots<'a> {
    /// Directory containing pnpm-lock.yaml.
    pub lockfile_dir: &'a std::path::Path,
    /// Home directory used by pnpm for `~/` selectors, when known.
    pub home_dir: Option<&'a std::path::Path>,
}

impl FileRoots<'_> {
    fn resolve(self, id: LocalPathIdentity) -> LocalPathIdentity {
        let (root, relative) = match &id {
            LocalPathIdentity::Workspace(path) => (self.lockfile_dir, path),
            LocalPathIdentity::Home(path) if let Some(home) = self.home_dir => (home, path),
            _ => return id,
        };
        root.join(relative)
            .to_str()
            .map(local_path_identity)
            .unwrap_or(id)
    }
}

pub(crate) fn same_file_target(left: &str, right: &str, roots: Option<FileRoots<'_>>) -> bool {
    if left == right {
        return true;
    }
    let (left, right) = (local_path_identity(left), local_path_identity(right));
    left == right || roots.is_some_and(|roots| roots.resolve(left) == roots.resolve(right))
}

/// Split a file locator at the recorded path. pnpm can strip literal trailing
/// parentheses from a package key, including groups that look like peers.
pub(crate) fn recorded_file<'a>(
    resolution: &Value,
    locator: &'a str,
) -> Option<(&'a str, &'a str)> {
    let path = locator.strip_prefix("file:")?;
    let recorded = if resolution["type"] == "directory" {
        resolution["directory"].as_str()?
    } else {
        resolution["tarball"].as_str()?.strip_prefix("file:")?
    };
    let mut candidate = path;
    while !same_path_target(recorded, candidate) {
        candidate = pin::without_last_peer_suffix(candidate)?;
    }
    Some(path.split_at(candidate.len()))
}

pub(crate) fn injected(name: &str, manifest: &Value, configuration: &WorkspaceConfig) -> bool {
    manifest["dependenciesMeta"][name]["injected"] == true
        || (configuration.resolution.inject_workspace_packages
            && configuration
                .runner_semantics()
                .records_injected_workspace_packages())
}

pub(crate) struct WorkspaceLinks<'a> {
    manifests: &'a BTreeMap<String, Value>,
    config: &'a WorkspaceConfig,
    by_name: HashMap<&'a str, Vec<&'a str>>,
}

/// An importer from one locked source. Legacy link-only evidence belongs
/// to this exact record, and computing it scans all of its dependency groups.
pub(crate) struct RecordedImporter<'a> {
    document: &'a Value,
    id: &'a str,
    link_only: OnceCell<bool>,
}

impl<'a> RecordedImporter<'a> {
    pub(crate) fn new(document: &'a Value, id: &'a str) -> Self {
        Self {
            document,
            id,
            link_only: OnceCell::new(),
        }
    }

    fn witnesses_injection(&self, name: &str, config: &WorkspaceConfig) -> bool {
        let project = &self.document["importers"][self.id];
        if self.document["settings"]["injectWorkspacePackages"] == true
            || project["dependenciesMeta"][name]["injected"] == true
        {
            return true;
        }
        // Legacy pnpm can omit the whole map, but only on a link-only
        // importer. Never infer an injection from a single missing entry.
        config.runner_semantics().may_omit_link_only_metadata()
            && project.get("dependenciesMeta").is_none()
            && config
                .resolution
                .parameters
                .get("dedupeInjectedDeps")
                .is_none_or(|v| v != false)
            && *self.link_only.get_or_init(|| {
                super::schema::DEPENDENCY_GROUPS.into_iter().all(|group| {
                    graph::section(project, group)
                        .into_iter()
                        .flatten()
                        .all(|(_, dep)| {
                            pin::ImporterReference::from_record(dep)
                                .and_then(|pin| pin.link_path())
                                .is_some()
                        })
                })
            })
    }
}

type LocalLink<'a> = (String, Option<&'a Value>);

/// An explicit workspace request needs either the selected directory or
/// a locked injection. Only ordinary requests can use registry fallbacks.
pub(crate) enum PinSearch<'a> {
    RequiredLink(Option<LocalLink<'a>>),
    InjectedWorkspace,
    Ordinary(Option<LocalLink<'a>>),
}

impl<'a> PinSearch<'a> {
    pub(crate) fn into_link(self) -> Option<LocalLink<'a>> {
        match self {
            Self::RequiredLink(link) | Self::Ordinary(link) => link,
            Self::InjectedWorkspace => None,
        }
    }
}

fn normalized_wildcard(config: &WorkspaceConfig, selector: &str) -> bool {
    config.runner_semantics().npm_compatible_ranges()
        && super::manifest::NpmRange::parse(selector).is_some_and(|range| range.is_any())
}

fn local_version_matches(config: &WorkspaceConfig, selector: &str, version: Option<&str>) -> bool {
    if matches!(selector, "" | "*") || normalized_wildcard(config, selector) {
        return true;
    }
    if config.valid_range(selector) {
        config.version_matches(selector, version.or(Some("0.0.0")))
    } else {
        // pnpm accepts a tag when encodeURIComponent leaves the selector unchanged.
        pin::is_dist_tag(selector)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Lookup {
    Fresh,
    Frozen,
}

/// Tags and workspace shorthands admit any version and carry no spelling
/// that could give a member with a literal version such as `nightly` priority.
#[derive(Clone, Copy)]
enum WorkspaceSelector<'a> {
    Any,
    NormalizedWildcard(&'a str),
    Constraint(&'a str),
}

impl<'a> WorkspaceSelector<'a> {
    fn classify(config: &WorkspaceConfig, range: &'a str) -> Self {
        if matches!(range, "" | "*" | "^" | "~") {
            Self::Any
        } else if normalized_wildcard(config, range) {
            Self::NormalizedWildcard(range)
        } else if pin::is_dist_tag(range) && !config.valid_range(range) {
            Self::Any
        } else {
            Self::Constraint(range)
        }
    }

    // pnpm 12.30+ normalizes `x` and `>=0` to `*` for fresh resolution,
    // but tests the authored range when checking a frozen workspace link.
    fn constraint(self, lookup: Lookup) -> Option<&'a str> {
        match self {
            Self::Any => None,
            Self::NormalizedWildcard(range) => (lookup == Lookup::Frozen).then_some(range),
            Self::Constraint(range) => Some(range),
        }
    }

    fn matches(self, config: &WorkspaceConfig, version: Option<&str>, lookup: Lookup) -> bool {
        let frozen = lookup == Lookup::Frozen;
        if let Some(v) = version.filter(|v| !config.valid_version(v)) {
            // pnpm #4567 added non-semver links. Frozen validation caught up
            // separately in pnpm 11.28.12 / 12.19.0.
            let runner = config.runner_semantics();
            if !runner.nonsemver_workspace_links(frozen) {
                return false;
            }
            let Some(range) = self.constraint(lookup) else {
                return true;
            };
            // The fresh 11.x resolver also links nonmatching valid ranges.
            return range == v
                || (!frozen
                    && runner.nonmatching_nonsemver_workspace_range_in_fresh_resolution()
                    && config.valid_range(range));
        }
        let version = if frozen {
            version.or(Some("0.0.0"))
        } else {
            version
        };
        self.constraint(lookup)
            .is_none_or(|range| config.version_matches(range, version))
    }

    /// Exact versions are normalized. A partial range such as `1` still
    /// prefers a workspace version spelled exactly `1`.
    fn preferred_spelling(self, config: &WorkspaceConfig) -> Option<Cow<'a, str>> {
        let range = self.constraint(Lookup::Fresh)?;
        let exact = if super::manifest::npm_range_grammar(config) {
            super::manifest::parse_npm_version(range).map(|v| v.to_string())
        } else {
            range
                .parse::<node_semver::Version>()
                .ok()
                .map(|v| v.to_string())
        };
        let Some(mut normalized) = exact else {
            return Some(Cow::Borrowed(range));
        };
        if let Some(build) = normalized.find('+') {
            normalized.truncate(build);
        }
        Some(Cow::Owned(normalized))
    }
}

/// A named workspace request can refer to the member's configured publication directory.
pub(crate) fn matches_workspace_member<'a>(
    config: &WorkspaceConfig,
    name: &str,
    range: &str,
    target: &str,
    mut members: impl Iterator<Item = (&'a str, &'a Value)>,
) -> bool {
    let selector = WorkspaceSelector::classify(config, range);
    members.any(|(id, member)| {
        member["name"] == name
            && link_directory(id, member) == target
            && selector.matches(config, member["version"].as_str(), Lookup::Frozen)
    })
}

fn link_directory(id: &str, package: &Value) -> String {
    let publish = &package["publishConfig"];
    if publish["linkDirectory"] != false
        && let Some(directory) = publish["directory"].as_str()
    {
        graph::linked_importer(id, directory)
    } else {
        id.to_owned()
    }
}

pub(super) fn directory_target<'d>(
    document: &'d Value,
    name: &str,
    version: &str,
) -> Option<(&'d str, &'d str)> {
    let reference = pin::SnapshotLocator::from_raw(version)?;
    let snapshots = graph::section(document, "snapshots");
    let (key, _) =
        super::schema::resolve_snapshot_record(name, reference, snapshots, &mut String::new())?;
    let (package, locator) = pin::package_parts(key.into_str())?;
    let resolution = &document["packages"][key.package().as_str()]["resolution"];
    if resolution["type"] != "directory" {
        return None;
    }
    let (path, _) = recorded_file(resolution, locator)?;
    Some((package, path))
}

/// Local pins anchor links at their importer and directory snapshots at the
/// lockfile root. A snapshot also identifies the package behind an alias.
struct WorkspaceTarget<'a> {
    id: String,
    package: Option<&'a str>,
}

impl<'a> WorkspaceTarget<'a> {
    fn from_pin(document: &'a Value, base: &str, name: &str, version: &str) -> Option<Self> {
        if let Some(path) = version.strip_prefix("link:") {
            return Some(Self {
                id: graph::linked_importer(base, path),
                package: None,
            });
        }
        let (package, path) = directory_target(document, name, version)?;
        Some(Self {
            id: graph::linked_importer(".", path),
            package: Some(package),
        })
    }

    fn matches(
        &self,
        links: &WorkspaceLinks<'_>,
        importer: &str,
        name: &str,
        request: &str,
        external_members: &BTreeSet<String>,
    ) -> bool {
        if request.starts_with('.') {
            self.id == graph::linked_importer(importer, request)
                && self
                    .package
                    .zip(
                        links
                            .manifests
                            .get(&self.id)
                            .and_then(|m| m["name"].as_str()),
                    )
                    .is_none_or(|(actual, expected)| actual == expected)
        } else {
            let (package, range) = workspace_request(name, request);
            self.package.is_none_or(|n| n == package)
                && matches_workspace_member(
                    links.config,
                    package,
                    range,
                    &self.id,
                    links
                        .by_name
                        .get(package)
                        .into_iter()
                        .flatten()
                        .filter_map(|&id| {
                            let excluded = external_members.contains(id)
                                && links
                                    .config
                                    .runner_semantics()
                                    .excludes_external_workspace_members();
                            (!excluded).then(|| (id, &links.manifests[id]))
                        }),
                )
        }
    }
}

pub(crate) type LinkedManifest<'a> = dyn Fn(&str) -> Result<Option<Value>, LockfileError> + 'a;

pub(crate) struct FrozenWorkspace<'a> {
    read_linked: Option<&'a LinkedManifest<'a>>,
    pub links: WorkspaceLinks<'a>,
    projects: graph::LinkedProjects<'a>,
    external_members: &'a BTreeSet<String>,
}

impl<'a> FrozenWorkspace<'a> {
    pub(crate) fn new(
        manifests: &'a BTreeMap<String, Value>,
        config: &'a WorkspaceConfig,
        document: &'a Value,
        external: &'a BTreeSet<String>,
        read_linked: Option<&'a LinkedManifest<'a>>,
    ) -> Self {
        Self {
            links: WorkspaceLinks::new(manifests, config),
            projects: graph::LinkedProjects::new(document.get("importers")),
            external_members: external,
            read_linked,
        }
    }

    pub(crate) fn directory_project(&self, path: &str) -> String {
        self.projects.resolve(".", path)
    }

    pub(crate) fn check_pin(
        &self,
        document: &Value,
        importer: &str,
        name: &str,
        specifier: &str,
        version: &str,
        link_base: &str,
    ) -> Result<(), LockfileError> {
        let effective = self.links.catalog_specifier(name, specifier)?;

        let mismatch = || {
            mismatch(
                importer,
                "workspace",
                format!("{name}: {version} does not satisfy {effective}"),
            )
        };
        let Some(request) = effective.strip_prefix("workspace:").map(str::trim) else {
            if let Some(path) = version.strip_prefix("link:")
                && let Some((package, range)) =
                    checked_implicit_range(self.links.config, name, effective)
            {
                let target = self.projects.resolve(link_base, path);
                if !self.range_link_matches(&target, package, range)? {
                    return Err(mismatch());
                }
            }
            return Ok(());
        };
        let base = self.links.declaration_base(importer, specifier);
        if self.workspace_pin_matches(document, base, name, request, version, link_base) {
            Ok(())
        } else {
            Err(mismatch())
        }
    }

    fn workspace_pin_matches(
        &self,
        document: &Value,
        importer: &str,
        name: &str,
        request: &str,
        version: &str,
        link_base: &str,
    ) -> bool {
        WorkspaceTarget::from_pin(document, link_base, name, version).is_some_and(|target| {
            target.matches(&self.links, importer, name, request, self.external_members)
        })
    }

    fn range_link_matches(&self, id: &str, name: &str, range: &str) -> Result<bool, LockfileError> {
        let modern = self.links.config.runner_semantics().native_resolver();
        if modern && self.external_members.contains(id) {
            return Ok(false);
        }
        let disk;
        let member = if let Some(member) = self.links.manifests.get(id) {
            member
        } else {
            // No reader means the caller has no evidence about this directory.
            // Only a real lookup can establish a sparse checkout.
            let Some(read) = self.read_linked else {
                return Ok(false);
            };
            disk = read(id)?;
            // pnpm 12 permits a sparse checkout but still checks a present directory.
            let Some(member) = disk.as_ref() else {
                return Ok(modern);
            };
            member
        };
        let config = self.links.config;
        Ok((!modern || member["name"] == name) && implicit_link_matches(config, range, member))
    }

    pub(crate) fn can_omit_empty_importer(&self, id: &str) -> bool {
        self.external_members.contains(id)
            && self
                .links
                .config
                .runner_semantics()
                .omits_empty_external_importer()
    }
}

fn links_workspace_packages(config: &WorkspaceConfig) -> bool {
    config
        .resolution
        .parameters
        .get("linkWorkspacePackages")
        .is_some_and(|v| v == true || v == "deep")
}

/// For these links the declaration alone is never evidence of validity.
fn checked_implicit_range<'s>(
    config: &WorkspaceConfig,
    name: &'s str,
    specifier: &'s str,
) -> Option<(&'s str, &'s str)> {
    if !links_workspace_packages(config)
        || !config
            .runner_semantics()
            .checks_implicit_workspace_link_range()
    {
        return None;
    }
    let (package, range) = config.registry_request(name, specifier);
    config.valid_range(range).then_some((package, range))
}

/// Some runners accept unchanged opaque links without checking a member.
/// A failed workspace lookup must never fall through to this exception.
fn allows_unchecked_link(config: &WorkspaceConfig, name: &str, specifier: &str) -> bool {
    !specifier.starts_with("workspace:")
        && super::schema::catalog_name(specifier).is_none()
        && checked_implicit_range(config, name, specifier).is_none()
}

fn implicit_link_matches(config: &WorkspaceConfig, range: &str, member: &Value) -> bool {
    let version = member["version"].as_str();
    if config.runner_semantics().npm_compatible_ranges() {
        WorkspaceSelector::classify(config, range).matches(config, version, Lookup::Frozen)
    } else {
        local_version_matches(config, range, version)
    }
}

fn implicit_request<'s>(
    config: &'s WorkspaceConfig,
    name: &'s str,
    specifier: &'s str,
) -> Option<(&'s str, &'s str)> {
    if !links_workspace_packages(config)
        || !config.supports_omitted_workspace_link(specifier.starts_with("catalog:"))
    {
        return None;
    }
    let specifier = config.catalog_specifier(name, specifier)?;
    (!specifier.starts_with("workspace:")).then(|| config.registry_request(name, specifier))
}

/// Compare the workspace member with the actual selected release, whether
/// the release came from a retained pin or a fresh registry selection.
pub(crate) fn prefers_member(config: &WorkspaceConfig, member: &Value, release: &str) -> bool {
    let parse = |v: &str| crate::DependencyVersion::parse(v, config.runner_semantics());
    // pnpm compares an unversioned workspace member as 0.0.0.
    let local = parse(member["version"].as_str().unwrap_or("0.0.0"));
    let published = release
        .rsplit_once('@')
        .and_then(|(_, version)| parse(version));
    local.zip(published).is_some_and(|(local, published)| {
        local >= published
            || config
                .resolution
                .parameters
                .get("preferWorkspacePackages")
                .is_some_and(|v| v == true)
    })
}

/// A tag can keep a witnessed link, but a new tag needs a registry
/// selection before the member and the published version can be compared.
#[derive(Clone, Copy)]
pub(crate) enum LinkEvidence<'a> {
    Unspecified,
    Recorded,
    Fresh(Option<&'a str>),
}

impl<'a> LinkEvidence<'a> {
    fn publication(
        config: &WorkspaceConfig,
        package: &str,
        selector: &str,
        registry: Option<&'a crate::RegistryMetadata>,
    ) -> Self {
        Self::Fresh(
            registry
                .filter(|r| r.hook_processed || !config.resolution.has_pnpmfile())
                .and_then(|r| r.selected_direct(package, selector))
                .map(String::as_str),
        )
    }

    fn accepts(self, config: &WorkspaceConfig, selector: &str, member: &Value) -> bool {
        let version = member["version"].as_str();
        match self {
            Self::Unspecified => config.version_matches(selector, version),
            Self::Recorded => local_version_matches(config, selector, version),
            Self::Fresh(selected) => {
                (selected.is_some() || config.valid_range(selector))
                    && local_version_matches(config, selector, version)
                    && selected.is_none_or(|key| prefers_member(config, member, key))
            }
        }
    }
}

pub(crate) fn implicit_member<'s, 'm, I: Iterator<Item = &'m Value>>(
    config: &'s WorkspaceConfig,
    name: &'s str,
    specifier: &'s str,
    registry: Option<&crate::RegistryMetadata>,
    members: impl FnOnce(&'s str) -> I,
) -> bool {
    let Some((package, selector)) = implicit_request(config, name, specifier) else {
        return false;
    };
    let evidence = LinkEvidence::publication(config, package, selector, registry);
    members(package).any(|member| evidence.accepts(config, selector, member))
}

impl<'a> WorkspaceLinks<'a> {
    pub(crate) fn new(manifests: &'a BTreeMap<String, Value>, config: &'a WorkspaceConfig) -> Self {
        let mut by_name = HashMap::<_, Vec<_>>::new();
        for (id, package) in manifests {
            if let Some(name) = package["name"].as_str() {
                by_name.entry(name).or_default().push(id.as_str());
            }
        }
        Self {
            manifests,
            config,
            by_name,
        }
    }

    fn catalog_specifier<'s>(
        &'s self,
        name: &str,
        specifier: &'s str,
    ) -> Result<&'s str, LockfileError> {
        self.config
            .catalog_specifier(name, specifier)
            .ok_or_else(|| {
                missing(
                    &[
                        "catalogs",
                        super::schema::catalog_name(specifier).unwrap_or("default"),
                        name,
                    ],
                    "final workspace has no declaration",
                )
            })
    }

    /// The declaration and its resulting link may have different origins.
    fn declaration_base<'i>(&self, importer: &'i str, specifier: &str) -> &'i str {
        if super::schema::catalog_name(specifier).is_some()
            && self
                .config
                .runner_semantics()
                .workspace_root_catalog_links()
        {
            "."
        } else {
            importer
        }
    }

    fn members(&self, name: &str) -> impl Iterator<Item = &'a Value> + '_ {
        self.by_name
            .get(name)
            .into_iter()
            .flatten()
            .map(|&id| &self.manifests[id])
    }

    pub(crate) fn can_omit(&self, name: &str, specifier: &str) -> bool {
        implicit_request(self.config, name, specifier).is_some_and(|(package, selector)| {
            self.members(package).any(|member| {
                local_version_matches(self.config, selector, member["version"].as_str())
            })
        })
    }

    pub(crate) fn implicit_optional(
        &self,
        id: &str,
        name: &str,
        specifier: &str,
        registry: Option<&crate::RegistryMetadata>,
    ) -> bool {
        !injected(name, &self.manifests[id], self.config)
            && implicit_member(self.config, name, specifier, registry, |package| {
                self.members(package)
            })
    }

    pub(crate) fn link_evidence<'r>(
        &self,
        id: &str,
        group: &str,
        name: &str,
        specifier: &str,
        sources: &[&Value],
        registry: Option<&'r crate::RegistryMetadata>,
    ) -> LinkEvidence<'r> {
        if group != "optionalDependencies" || self.config.resolution_platforms().is_none() {
            return LinkEvidence::Unspecified;
        }
        let Some((package, selector)) = implicit_request(self.config, name, specifier) else {
            return LinkEvidence::Unspecified;
        };
        if !self.by_name.contains_key(package) || injected(name, &self.manifests[id], self.config) {
            return LinkEvidence::Unspecified;
        }
        // A stale declaration is not evidence against a later, matching
        // link or a newly selected release. Retain accepted registry pins.
        let range = self
            .config
            .catalog_specifier(name, specifier)
            .expect("resolved implicit request");
        let mut retained = false;
        for doc in sources {
            for field in super::schema::DEPENDENCY_GROUPS {
                let Some(pin) = doc["importers"][id][field].get(name) else {
                    continue;
                };
                let Some(version) = pin["version"].as_str() else {
                    continue;
                };
                let recorded = pin["specifier"].as_str().filter(|_| {
                    super::schema::catalog_name(specifier)
                        .is_none_or(|slot| doc["catalogs"][slot][name]["specifier"] == range)
                });
                if version.starts_with("link:") {
                    if recorded == Some(specifier) {
                        return LinkEvidence::Recorded;
                    }
                } else {
                    retained |= pin::retains_declared_release(
                        name,
                        specifier,
                        range,
                        version,
                        recorded,
                        self.config,
                    );
                }
            }
        }
        if retained {
            LinkEvidence::Unspecified
        } else {
            LinkEvidence::publication(self.config, package, selector, registry)
        }
    }

    /// Admit a recorded local pin in its own source. A deduplicated injection
    /// may be a link, but a new injection cannot skip its directory snapshot
    /// merely because a workspace member matches. Non-local pins defer to the
    /// caller's ordinary release and artifact checks.
    pub(crate) fn accepts_local_pin(
        &self,
        recorded: &RecordedImporter<'_>,
        name: &str,
        specifier: &str,
        dep: &Value,
        selected: Option<&str>,
    ) -> Option<bool> {
        let doc = recorded.document;
        let importer = recorded.id;
        let reference = pin::ImporterReference::from_record(dep)?;
        let link = reference.link_path();
        if let (Some(_), Some(selected)) = (link, selected) {
            return Some(same_link_pin(selected, reference.as_str()));
        }
        let fallback = || {
            link.map(|_| {
                dep["specifier"] == specifier && allows_unchecked_link(self.config, name, specifier)
            })
        };
        let effective = self.config.catalog_specifier(name, specifier)?;
        let workspace = effective.strip_prefix("workspace:").map(str::trim);
        if link.is_none()
            && workspace.is_none()
            && pin::file_pin(name, reference.as_str()).is_none()
        {
            return None;
        }
        if !injected(name, &self.manifests[importer], self.config) {
            return workspace.map(|_| false).or_else(fallback);
        }
        let (package, range) = self.config.registry_request(name, effective);
        if workspace.is_none()
            && (!links_workspace_packages(self.config)
                || !self
                    .config
                    .runner_semantics()
                    .implicit_workspace_selector(range))
        {
            return fallback();
        }
        if dep["specifier"] != specifier
            || link.is_some_and(|path| {
                path.starts_with('/') || !recorded.witnesses_injection(name, self.config)
            })
            || super::schema::catalog_name(specifier)
                .and_then(|slot| doc["catalogs"][slot].get(name))
                .is_some_and(|entry| entry["specifier"] != effective)
        {
            return Some(false);
        }
        let Some(target) = WorkspaceTarget::from_pin(doc, importer, name, reference.as_str())
        else {
            return Some(false);
        };
        if let Some(request) = workspace {
            let base = self.declaration_base(importer, specifier);
            return Some(target.matches(self, base, name, request, &BTreeSet::new()));
        }
        Some(
            target.package.is_none_or(|p| p == package)
                && self.by_name.get(package).into_iter().flatten().any(|&id| {
                    let member = &self.manifests[id];
                    link_directory(id, member) == target.id
                        && implicit_link_matches(self.config, range, member)
                }),
        )
    }

    pub(crate) fn resolve<'d>(
        &self,
        name: &str,
        specifier: &str,
        importer: &str,
        group: &str,
        evidence: LinkEvidence<'_>,
        sources: impl IntoIterator<Item = &'d Value>,
    ) -> Result<PinSearch<'a>, LockfileError> {
        let declared = specifier;
        let specifier = self.catalog_specifier(name, specifier)?;
        let workspace = specifier.strip_prefix("workspace:").map(str::trim);
        let explicit_link = specifier.strip_prefix("link:");
        if workspace.is_none() && explicit_link.is_none() && !links_workspace_packages(self.config)
        {
            return Ok(PinSearch::Ordinary(None));
        }
        if injected(name, &self.manifests[importer], self.config) && explicit_link.is_none() {
            return Ok(if workspace.is_some() {
                PinSearch::InjectedWorkspace
            } else {
                PinSearch::Ordinary(None)
            });
        }
        let search = if workspace.is_some() {
            PinSearch::RequiredLink
        } else {
            PinSearch::Ordinary
        };
        let relative = explicit_link
            .filter(|p| !p.starts_with('/'))
            .or_else(|| workspace.filter(|r| r.starts_with('.')));
        let (target, package) = if let Some(path) = relative {
            // A path names the directory directly, even for non-members.
            let target = graph::linked_importer(self.declaration_base(importer, declared), path);
            let package = self.manifests.get(&target);
            (target, package)
        } else {
            let (package, range) = if let Some(request) = workspace {
                workspace_request(name, request)
            } else {
                let (name, range) = self.config.registry_request(name, specifier);
                if !self
                    .config
                    .runner_semantics()
                    .implicit_workspace_selector(range)
                {
                    return Ok(PinSearch::Ordinary(None));
                }
                (name, range)
            };
            let Some(ids) = self.by_name.get(package) else {
                return Ok(search(None));
            };
            let selector = WorkspaceSelector::classify(self.config, range);
            // Only a recorded directory can disambiguate an existing selection.
            // Consult the same ordered inputs as registry pins before ranking
            // any new candidates. A tag witnesses just that directory.
            for doc in sources {
                let Some(dep) = graph::prior_importer_pin(&doc["importers"][importer], group, name)
                else {
                    continue;
                };
                if dep["specifier"] != declared
                    || super::schema::catalog_name(declared)
                        .and_then(|slot| doc["catalogs"][slot].get(name))
                        .is_some_and(|entry| entry["specifier"] != specifier)
                {
                    continue;
                }
                let Some(pin) = pin::ImporterReference::from_record(dep) else {
                    continue;
                };
                let Some(path) = pin.link_path().filter(|path| !path.starts_with('/')) else {
                    continue;
                };
                let target = graph::linked_importer(importer, path);
                for &id in ids {
                    let member = &self.manifests[id];
                    if link_directory(id, member) == target
                        && if workspace.is_some() {
                            selector.matches(
                                self.config,
                                member["version"].as_str(),
                                Lookup::Frozen,
                            )
                        } else {
                            implicit_link_matches(self.config, range, member)
                        }
                    {
                        return Ok(search(Some((pin.as_str().to_owned(), Some(member)))));
                    }
                }
            }
            if workspace.is_none()
                && !matches!(evidence, LinkEvidence::Fresh(Some(_)))
                && !self.config.valid_range(range)
            {
                return Ok(PinSearch::Ordinary(None));
            }
            // With npm-compatible native ranges, an ordinary range uses
            // the same local picker. Optional links still need their evidence.
            let local_picker = workspace.is_some()
                || (matches!(evidence, LinkEvidence::Unspecified)
                    && self.config.runner_semantics().npm_compatible_ranges());
            let accepts = |member: &Value| {
                if local_picker {
                    selector.matches(self.config, member["version"].as_str(), Lookup::Fresh)
                } else {
                    evidence.accepts(self.config, range, member)
                }
            };
            let mut matching = ids
                .iter()
                .copied()
                .filter(|&id| accepts(&self.manifests[id]));
            let Some(mut target) = matching.next() else {
                return Ok(search(None));
            };
            // pnpm selects a version before checking duplicate directories.
            let version = |id: &str| self.manifests[id]["version"].as_str().unwrap_or("0.0.0");
            let exact = selector.preferred_spelling(self.config);
            let rank = |v: &str| {
                (
                    exact.as_deref() == Some(v),
                    crate::DependencyVersion::parse(v, self.config.runner_semantics()),
                )
            };
            let mut duplicates = Vec::new();
            for id in matching {
                let (next, best) = (version(id), version(target));
                if next == best {
                    duplicates.push(id);
                    continue;
                }
                let (candidate, current) = (rank(next), rank(best));
                // Equal semvers retain the first spelling in pnpm's sorted
                // version map. Only non-semver ties use JavaScript string order.
                let better = if candidate != current {
                    candidate > current
                } else if candidate.1.is_some() {
                    next < best
                } else {
                    next.encode_utf16().cmp(best.encode_utf16()).is_gt()
                };
                if better {
                    target = id;
                    duplicates.clear();
                }
            }
            if !duplicates.is_empty() {
                return Err(missing(
                    &["importers", importer, name],
                    format!(
                        "workspace package {package}@{} is ambiguous: {target}, {}",
                        version(target),
                        duplicates.join(", ")
                    ),
                ));
            }
            let member = &self.manifests[target];
            (link_directory(target, member), Some(member))
        };
        let path = super::schema::relative_path(importer, &target).ok_or_else(|| {
            missing(
                &["importers", importer, name],
                "cannot compute a workspace-relative link from an external importer without the root directory name",
            )
        })?;
        Ok(search(Some((format!("link:{path}"), package))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn implicit_links_compare_local_and_registry_releases_in_the_same_domain() {
        let config = WorkspaceConfig::from_pnpm_version(
            &json!({"linkWorkspacePackages":true}),
            &"12.31.0".parse().unwrap(),
        )
        .unwrap();
        let wide = "1.0.9007199254740991";
        let member = json!({"name":"lib","version":wide});
        assert!(prefers_member(&config, &member, "lib@1.0.0"));
        assert!(prefers_member(&config, &member, &format!("lib@{wide}")));
        assert!(!prefers_member(&config, &member, "lib@1.1.0"));
    }

    #[test]
    fn nonsemver_workspace_versions_follow_fresh_and_frozen_boundaries() {
        for (runner, fresh, frozen) in [
            ("9.15.9", false, false),
            ("10.34.9", false, false),
            ("11.27.0", false, false),
            ("11.28.0", true, false),
            ("11.28.11", true, false),
            ("11.28.12", true, true),
            ("12.6.0", false, false),
            ("12.7.0", true, false),
            ("12.18.0", true, false),
            ("12.19.0", true, true),
        ] {
            let config =
                WorkspaceConfig::from_pnpm_version(&json!({}), &runner.parse().unwrap()).unwrap();
            let accepts = |selector, version, frozen| {
                let lookup = if frozen {
                    Lookup::Frozen
                } else {
                    Lookup::Fresh
                };
                WorkspaceSelector::classify(&config, selector).matches(&config, version, lookup)
            };
            for selector in ["1", "*", "^", "~", "next"] {
                assert_eq!(accepts(selector, Some("1"), false), fresh, "{runner}");
                assert_eq!(accepts(selector, Some("1"), true), frozen, "{runner}");
            }
            assert_eq!(
                accepts("2", Some("1"), false),
                fresh && runner.starts_with("11.")
            );
            assert!(!accepts("2", Some("1"), true));
            assert!(accepts("^1", Some("1.2.0"), true));
        }
    }

    #[test]
    fn local_resolution_uses_the_runner_range_grammar() {
        let manifests = BTreeMap::from([
            (".".into(), json!({"name":"root","version":"1.0.0"})),
            (
                "packages/leaf".into(),
                json!({"name":"leaf","version":"1.2.0"}),
            ),
        ]);
        for runner in ["9.15.9", "10.34.9", "11.28.12", "12.21.0"] {
            let config = WorkspaceConfig::from_pnpm_version(
                &json!({"linkWorkspacePackages":true}),
                &runner.parse().unwrap(),
            )
            .unwrap();
            let links = WorkspaceLinks::new(&manifests, &config);
            for (specifier, expected) in [
                ("workspace:> =1.0.0", !runner.starts_with("12.")),
                ("> =1.0.0", !runner.starts_with("12.")),
                ("npm:> =1.0.0", runner.starts_with("11.")),
                ("workspace:^1", true),
                ("workspace:> =2.0.0", false),
                ("file:packages/leaf", false),
            ] {
                assert_eq!(
                    links
                        .resolve(
                            "leaf",
                            specifier,
                            ".",
                            "dependencies",
                            LinkEvidence::Unspecified,
                            []
                        )
                        .unwrap()
                        .into_link()
                        .map(|(pin, _)| pin),
                    expected.then(|| "link:packages/leaf".to_owned()),
                    "{runner}: {specifier}"
                );
            }
        }
    }
}
