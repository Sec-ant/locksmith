//! Resolve local dependencies against the final workspace manifests.
use crate::{
    LockfileError, Value, WorkspaceConfig,
    model::error::{mismatch, missing},
    model::graph,
    model::pin,
    model::pin::workspace_request,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};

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
    manifest
        .get("dependenciesMeta")
        .and_then(|v| v.get(name))
        .and_then(|v| v.get("injected"))
        .and_then(Value::as_bool)
        .unwrap_or(configuration.resolution.inject_workspace_packages)
}

pub(crate) struct WorkspaceLinks<'a> {
    manifests: &'a BTreeMap<String, Value>,
    config: &'a WorkspaceConfig,
    by_name: HashMap<&'a str, Vec<&'a str>>,
}

fn local_version_matches(config: &WorkspaceConfig, selector: &str, version: Option<&str>) -> bool {
    if matches!(selector, "" | "*") {
        return true;
    }
    if config.valid_range(selector) {
        config.version_matches(selector, version.or(Some("0.0.0")))
    } else {
        // pnpm accepts a tag when encodeURIComponent leaves the selector unchanged.
        pin::is_dist_tag(selector)
    }
}

/// pnpm #4567 introduced explicit workspace links to non-semver
/// versions (an exact textual match or wildcard workspace request).
/// Frozen validation caught up separately in pnpm 11.28.12 / 12.19.0.
fn nonsemver_workspace_match(
    config: &WorkspaceConfig,
    range: &str,
    version: Option<&str>,
    frozen: bool,
) -> Option<bool> {
    let version = version?;
    if config.valid_version(version) {
        return None;
    }
    let supported = config.runner_semantics().nonsemver_workspace_links(frozen);
    let tag = !config.valid_range(range) && pin::is_dist_tag(range);
    let matches = range == version || matches!(range, "" | "*" | "^" | "~") || tag;
    // The 11.x fresh resolver also links an invalid-version workspace
    // member for a nonmatching valid range. Frozen 11.28.12 checks it and
    // rejects that pin, as does fresh native 12.x.
    let legacy_fresh = !frozen
        && config
            .runner_semantics()
            .nonmatching_nonsemver_workspace_range_in_fresh_resolution()
        && config.valid_range(range);
    Some(supported && (matches || legacy_fresh))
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

pub(crate) struct DirectoryLink {
    snapshot: String,
    group: &'static str,
    name: String,
    target: String,
    pins_only: bool,
}

impl DirectoryLink {
    pub(crate) fn apply(self, document: &mut Value) {
        if self.pins_only {
            let package = pin::package_key(&self.snapshot);
            document["packages"][package]["specifiers"][self.group][&self.name] =
                self.target.clone().into();
        }
        document["snapshots"][self.snapshot][self.group][self.name] = self.target.into();
    }
}

// pnpm checks an injected member's local declaration from its own directory
// but its snapshot from the lockfile root (directory_deps/spec.rs). An
// importer link copied verbatim into a snapshot can point at another package.
// Require the project pin, declaration and target project to agree.
pub(crate) fn misplaced_directory_links<'a>(
    document: &Value,
    config: &WorkspaceConfig,
    snapshots: impl IntoIterator<Item = &'a String>,
) -> Vec<DirectoryLink> {
    let mut edits = Vec::new();
    if !super::schema::is_v13(document) {
        return edits;
    }
    let pins_only = config.runner_semantics().v13_directory_pins_only();
    for key in snapshots {
        let package = &document["packages"][pin::package_key(key)];
        let Some(dir) = package["resolution"]["directory"].as_str() else {
            continue;
        };
        let id = graph::linked_importer(".", dir);
        let project = &document["importers"][&id];
        for group in ["dependencies", "optionalDependencies"] {
            for (name, value) in graph::section(&document["snapshots"][key], group)
                .into_iter()
                .flatten()
            {
                let child = &project[group][name];
                let link_path = |value: &Value| {
                    value
                        .as_str()
                        .and_then(|s| s.strip_prefix("link:"))
                        .map(local_path_identity)
                };
                let (
                    Some(LocalPathIdentity::Workspace(actual)),
                    Some(LocalPathIdentity::Workspace(relative)),
                ) = (link_path(value), link_path(&child["version"]))
                else {
                    continue;
                };
                let spec = &child["specifier"];
                let request = spec.as_str().and_then(|s| {
                    s.strip_prefix("link:")
                        .or_else(|| s.strip_prefix("workspace:").filter(|s| s.starts_with('.')))
                });
                if package["peerDependencies"].get(name).is_some()
                    || &package["specifiers"][group][name] != if pins_only { value } else { spec }
                    || !request.is_some_and(|request| same_path_target(&relative, request))
                {
                    continue;
                }
                let target = graph::linked_importer(&id, &relative);
                if target != actual && document["importers"].get(&target).is_some() {
                    edits.push(DirectoryLink {
                        snapshot: key.clone(),
                        group,
                        name: name.clone(),
                        target: format!("link:{target}"),
                        pins_only,
                    });
                }
            }
        }
    }
    edits
}

type LinkedManifest<'a> = dyn Fn(&str) -> Result<Option<Value>, LockfileError> + 'a;

pub(crate) struct FrozenWorkspace<'a> {
    read_linked: &'a LinkedManifest<'a>,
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
        read_linked: &'a LinkedManifest<'a>,
    ) -> Self {
        Self {
            links: WorkspaceLinks::new(manifests, config),
            projects: graph::LinkedProjects::new(document.get("importers")),
            external_members: external,
            read_linked,
        }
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
                && self.links.links_workspace_packages()
                && self
                    .links
                    .config
                    .runner_semantics()
                    .checks_implicit_workspace_link_range()
            {
                let (package, range) = self.links.config.registry_request(name, effective);
                if self.links.config.valid_range(range) {
                    let target = self.projects.resolve(link_base, path);
                    if !self.range_link_matches(&target, package, range)? {
                        return Err(mismatch());
                    }
                }
            }
            return Ok(());
        };
        let (target, pinned_name) = if let Some(path) = version.strip_prefix("link:") {
            (graph::linked_importer(link_base, path), None)
        } else {
            let (key, _) = super::schema::resolve_snapshot_record(
                name,
                pin::SnapshotLocator::from_raw(version).ok_or_else(mismatch)?,
                graph::section(document, "snapshots"),
                &mut String::new(),
            )
            .ok_or_else(mismatch)?;
            let (package, locator) = pin::package_parts(key.into_str()).ok_or_else(mismatch)?;
            let resolution = &document["packages"][key.package().as_str()]["resolution"];
            if resolution["type"] != "directory" {
                return Err(mismatch());
            }
            let (path, _) = recorded_file(resolution, locator).ok_or_else(mismatch)?;
            (graph::linked_importer(".", path), Some(package))
        };
        let fits = if request.starts_with('.') {
            target == graph::linked_importer(importer, request)
                && pinned_name
                    .zip(
                        self.links
                            .manifests
                            .get(&target)
                            .and_then(|m| m["name"].as_str()),
                    )
                    .is_none_or(|(actual, expected)| actual == expected)
        } else {
            let (package, range) = workspace_request(name, request);
            pinned_name.is_none_or(|n| n == package)
                && self
                    .links
                    .by_name
                    .get(package)
                    .into_iter()
                    .flatten()
                    .any(|&id| {
                        let member = &self.links.manifests[id];
                        !(self.external_members.contains(id)
                            && self
                                .links
                                .config
                                .runner_semantics()
                                .excludes_external_workspace_members())
                            && link_directory(id, member) == target
                            && nonsemver_workspace_match(
                                self.links.config,
                                range,
                                member["version"].as_str(),
                                true,
                            )
                            .unwrap_or_else(|| {
                                matches!(range, "^" | "~")
                                    || local_version_matches(
                                        self.links.config,
                                        range,
                                        member["version"].as_str(),
                                    )
                            })
                    })
        };
        if fits { Ok(()) } else { Err(mismatch()) }
    }

    // In a 12.19 directory, declarations are relative to the package but
    // snapshot links and file locators are rooted at the lockfile.
    pub(crate) fn directory_pin_matches(
        &self,
        document: &Value,
        id: &str,
        name: &str,
        specifier: &str,
        version: &str,
        lockfile_dir: Option<&std::path::Path>,
    ) -> Result<bool, LockfileError> {
        let spec = self.links.catalog_specifier(name, specifier)?;
        if spec.starts_with("workspace:") {
            self.check_pin(document, id, name, spec, version, ".")?;
            return Ok(true);
        }
        if let Some(path) = spec
            .strip_prefix("file:")
            .or_else(|| spec.strip_prefix("link:"))
        {
            let recorded = version.strip_prefix("link:").or_else(|| {
                spec.strip_prefix("file:")?;
                pin::file_pin(name, version).map(|(_, path)| path)
            });
            let target = match local_path_identity(path) {
                LocalPathIdentity::Workspace(relative) => graph::linked_importer(id, &relative),
                _ => path.to_owned(),
            };
            return Ok(recorded.is_some_and(|pin| {
                same_file_target(
                    &target,
                    pin,
                    lockfile_dir.map(|lockfile_dir| FileRoots {
                        lockfile_dir,
                        home_dir: None,
                    }),
                )
            }));
        }
        Ok(super::catalog::accepts_pin(
            name,
            specifier,
            version,
            document,
            self.links.config,
        ))
    }

    pub(crate) fn check_directories(
        &self,
        document: &Value,
        overrides: &super::manifest::Overrides<'_>,
        lockfile_dir: Option<&std::path::Path>,
    ) -> Result<(), LockfileError> {
        // Only v13 directories with recorded inputs require disk access.
        // Ignore unused packages that pnpm will prune on the next install.
        let reachable = std::cell::OnceCell::new();
        for (key, package) in graph::section(document, "packages").into_iter().flatten() {
            let resolution = &package["resolution"];
            if resolution["type"] != "directory"
                || package.get("specifiers").is_none()
                || !reachable
                    .get_or_init(|| graph::reachable(document))
                    .packages
                    .contains(key)
            {
                continue;
            }
            let path = resolution["directory"].as_str().ok_or_else(|| {
                mismatch(".", "workspace", format!("missing directory for {key}"))
            })?;
            let id = graph::linked_importer(".", path);
            let disk;
            let manifest = if let Some(member) = self.links.manifests.get(&id) {
                member
            } else {
                disk = (self.read_linked)(&id)?
                    .ok_or_else(|| mismatch(&id, "workspace", "missing directory package"))?;
                &disk
            };
            super::manifest::check_directory(
                &id,
                manifest,
                package,
                overrides,
                lockfile_dir,
                self,
            )?;
        }
        if let Some(closure) = reachable.get()
            && !self
                .links
                .config
                .runner_semantics()
                .v13_directory_pins_only()
        {
            for key in &closure.snapshots {
                self.check_directory_targets(document, key, lockfile_dir)?;
            }
        }
        Ok(())
    }

    fn check_directory_targets(
        &self,
        document: &Value,
        key: &str,
        lockfile_dir: Option<&std::path::Path>,
    ) -> Result<(), LockfileError> {
        let package = &document["packages"][pin::package_key(key)];
        let Some(path) = package["resolution"]["directory"].as_str() else {
            return Ok(());
        };
        // A recorded declaration can match the manifest while the
        // snapshot links to the wrong location. pnpm checks the
        // target even for a directory without a workspace importer.
        let id = graph::linked_importer(".", path);
        for group in ["dependencies", "optionalDependencies"] {
            for (name, value) in graph::section(&package["specifiers"], group)
                .into_iter()
                .flatten()
            {
                let spec = value.as_str().expect("checked directory selector");
                if !(spec.starts_with("link:")
                    || spec.starts_with("file:")
                    || spec.starts_with("workspace:"))
                    || package["peerDependencies"].get(name).is_some()
                {
                    continue;
                }
                let pin = document["snapshots"][key][group][name].as_str();
                let matches = match pin {
                    Some(version) => self.directory_pin_matches(
                        document,
                        &id,
                        name,
                        spec,
                        version,
                        lockfile_dir,
                    )?,
                    None => group == "optionalDependencies",
                };
                if !matches {
                    return Err(mismatch(
                        &id,
                        "workspace",
                        format!("{name}: directory snapshot does not satisfy {spec}"),
                    ));
                }
            }
        }
        Ok(())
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
            disk = (self.read_linked)(id)?;
            // pnpm 12 permits a sparse checkout but still checks a present directory.
            let Some(member) = disk.as_ref() else {
                return Ok(modern);
            };
            member
        };
        Ok((!modern || member["name"] == name)
            && local_version_matches(self.links.config, range, member["version"].as_str()))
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

    fn links_workspace_packages(&self) -> bool {
        self.config
            .resolution
            .parameters
            .get("linkWorkspacePackages")
            .is_some_and(|v| v == true || v == "deep")
    }

    pub(crate) fn can_omit(&self, name: &str, specifier: &str) -> bool {
        if !self.links_workspace_packages()
            || !self
                .config
                .supports_omitted_workspace_link(specifier.starts_with("catalog:"))
        {
            return false;
        }
        let Ok(specifier) = self.catalog_specifier(name, specifier) else {
            return false;
        };
        if specifier.starts_with("workspace:") {
            return false;
        }
        let (package, selector) = self.config.registry_request(name, specifier);
        self.by_name.get(package).into_iter().flatten().any(|&id| {
            local_version_matches(
                self.config,
                selector,
                self.manifests[id]["version"].as_str(),
            )
        })
    }

    pub(crate) fn resolve(
        &self,
        name: &str,
        specifier: &str,
        importer: &str,
        manifest: &Value,
    ) -> Result<Option<(String, Option<&'a Value>)>, LockfileError> {
        let specifier = self.catalog_specifier(name, specifier)?;
        let workspace = specifier.strip_prefix("workspace:").map(str::trim);
        let explicit_link = specifier.strip_prefix("link:");
        if workspace.is_none() && explicit_link.is_none() && !self.links_workspace_packages() {
            return Ok(None);
        }
        if injected(name, manifest, self.config) && explicit_link.is_none() {
            return Ok(None);
        }
        let relative = explicit_link
            .filter(|p| !p.starts_with('/'))
            .or_else(|| workspace.filter(|r| r.starts_with('.')));
        let (target, range) = if let Some(path) = relative {
            (Some(graph::linked_importer(importer, path)), "*")
        } else {
            let (package, range) = if let Some(request) = workspace {
                workspace_request(name, request)
            } else {
                let (name, range) = self.config.registry_request(name, specifier);
                if !self.config.valid_range(range) {
                    return Ok(None);
                }
                (name, range)
            };
            let first = match self.by_name.get(package).map(Vec::as_slice) {
                Some([id]) => Some((*id).to_owned()),
                Some(_) => {
                    return Err(missing(
                        &["importers", importer, name],
                        "workspace package name is ambiguous",
                    ));
                }
                None => None,
            };
            (first, range)
        };
        let Some(target) = target else {
            return Ok(None);
        };
        let package = self.manifests.get(&target);
        let target = if relative.is_some() {
            // Path specifiers link the declared directory, including non-members.
            target
        } else {
            let Some(package) = package else {
                return Ok(None);
            };
            let version = package["version"].as_str();
            let fits = if workspace.is_some() {
                nonsemver_workspace_match(self.config, range, version, false).unwrap_or_else(|| {
                    matches!(range, "" | "*" | "^" | "~")
                        || self.config.version_matches(range, version)
                        || (!self.config.valid_range(range) && pin::is_dist_tag(range))
                })
            } else {
                self.config.version_matches(range, version)
            };
            if !fits {
                return Ok(None);
            }
            link_directory(&target, package)
        };
        let path = super::schema::relative_path(importer, &target).ok_or_else(|| {
            missing(
                &["importers", importer, name],
                "cannot compute a workspace-relative link from an external importer without the root directory name",
            )
        })?;
        Ok(Some((format!("link:{path}"), package)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
            for selector in ["1", "*", "^", "~"] {
                assert_eq!(
                    nonsemver_workspace_match(&config, selector, Some("1"), false),
                    Some(fresh),
                    "{runner}"
                );
                assert_eq!(
                    nonsemver_workspace_match(&config, selector, Some("1"), true),
                    Some(frozen),
                    "{runner}"
                );
            }
            assert_eq!(
                nonsemver_workspace_match(&config, "2", Some("1"), false),
                Some(fresh && runner.starts_with("11."))
            );
            assert_eq!(
                nonsemver_workspace_match(&config, "2", Some("1"), true),
                Some(false)
            );
            assert_eq!(
                nonsemver_workspace_match(&config, "next", Some("1"), false),
                Some(fresh)
            );
            assert_eq!(
                nonsemver_workspace_match(&config, "^1", Some("1.2.0"), true),
                None
            );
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
            ] {
                assert_eq!(
                    links
                        .resolve("leaf", specifier, ".", &manifests["."])
                        .unwrap()
                        .map(|(pin, _)| pin),
                    expected.then(|| "link:packages/leaf".to_owned()),
                    "{runner}: {specifier}"
                );
            }
        }
    }
}
