//! Explicit workspace inputs and the pnpm configuration decoder.
use crate::{LockfileError, Value};
use std::collections::BTreeMap;

const LOCKFILE_FORMAT: &str = "lockfile.format";
const INCLUDE_RESOLUTION_SETTINGS: &str = "lockfile.includeResolutionSettings";
const INTEGRITY_TARGET: &str = "lockfile.integrityTarget";

mod bootstrap;
mod hooks;
mod manifest_extensions;
mod peer_rules;
mod record_reuse;
mod runner;
pub use hooks::{pnpmfile_paths, workspace_file_path};
pub use peer_rules::{PeerRules, PeerVersionMatching};
pub use runner::{
    PeerOverridePolicy, RangeGrammar, RunnerSemantics, WorkspaceGlobPolicy, WorkspaceSettingsPolicy,
};

pub(crate) use bootstrap::{bootstrap_version, locked_config_resolution};
pub(crate) use record_reuse::{
    EXTENSION_GROUPS, ExtensionAddition, ExtensionFields, ResolutionCompatibility,
    extension_fields, matches_patterns, optional_patterns,
};
pub(crate) use runner::NpmRangeSyntax;

/// Which declaration wins when matching override ranges have equal priority.
/// pnpm 9–11 prefer the last matching declaration; pnpm 12 prefers the first.
/// Callers select this explicitly; graph operations do not infer a pnpm version.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum OverrideTieBreak {
    /// Prefer the first matching declaration at equal specificity.
    First,
    /// Prefer the last matching declaration at equal specificity.
    #[default]
    Last,
}

/// Encoding of linked workspace paths inside peer instance identifiers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum LinkedPeerEncoding {
    /// pnpm 9–10: filename normalization with a 100 UTF-16 code-unit limit.
    #[default]
    Filename,
    /// pnpm 11–12: normalized path tokens without truncation.
    Path,
}

/// Hash and record format for normalized patch contents.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PatchEncoding {
    /// pnpm 9: MD5/Base32 hash and configured path.
    Md5Base32WithPath,
    /// pnpm 10: SHA-256 hash and configured path.
    #[default]
    Sha256WithPath,
    /// pnpm 11 and later: SHA-256 hash without the path.
    Sha256,
}

/// Package-extension checksum written by the consuming package manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[non_exhaustive]
pub enum ExtensionChecksum {
    /// MD5 checksum used by pnpm 9.
    Md5,
    /// SHA-256 checksum used by pnpm 10 and later.
    #[default]
    Sha256,
}

/// Which installed packages may supply a newly required optional peer.
/// Adapters choose this explicitly when package-manager versions differ.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum OptionalPeerScope {
    /// Providers installed by any workspace member can satisfy an optional peer.
    #[default]
    Workspace,
    /// Providers must be installed by the consuming project or an eligible workspace root.
    Project,
}

/// Settings that affect the meaning of importer dependency declarations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockSettings {
    /// Include automatically installed required peers in importer declarations.
    pub auto_install_peers: bool,
    /// Use the compact peer-reference encoding selected by pnpm.
    pub dedupe_peers: bool,
    /// Restrict optional peer providers to the consuming project when peer dependents are deduplicated.
    pub project_scoped_optional_peers: bool,
    /// Omit direct `link:` declarations from importer records.
    pub exclude_links_from_lockfile: bool,
}
impl Default for LockSettings {
    fn default() -> Self {
        Self {
            auto_install_peers: true,
            dedupe_peers: false,
            project_scoped_optional_peers: false,
            exclude_links_from_lockfile: false,
        }
    }
}

/// Settings used to decide whether locked records can be reused. Package
/// extensions apply to matching names and versions; the other settings and
/// additional parameters are equality constraints on the source graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolutionSettings {
    /// Dependency settings represented in the lockfile header.
    pub lock: LockSettings,
    /// Allow the workspace root to provide peers for member projects.
    pub workspace_root_peers: bool,
    /// Allow compatible dependents to share peer instances across projects.
    pub dedupe_peer_dependents: bool,
    /// Where to look for already-installed optional peer providers.
    pub optional_peer_scope: OptionalPeerScope,
    /// Materialize workspace dependencies as directory packages by default.
    pub inject_workspace_packages: bool,
    /// Package selectors mapped to dependency and peer metadata additions.
    pub package_extensions: Option<Value>,
    /// Ordered package-name patterns for excluding optional dependencies.
    pub ignored_optional_dependencies: Option<Value>,
    /// Hook identity used to decide whether source records can be reused.
    pub pnpmfile_checksum: Option<Value>,
    /// Additional pnpm resolver settings keyed by their pnpm configuration names.
    pub parameters: BTreeMap<String, Value>,
}
impl Default for ResolutionSettings {
    fn default() -> Self {
        Self {
            lock: LockSettings::default(),
            workspace_root_peers: true,
            dedupe_peer_dependents: true,
            optional_peer_scope: OptionalPeerScope::Workspace,
            inject_workspace_packages: false,
            package_extensions: None,
            ignored_optional_dependencies: None,
            pnpmfile_checksum: None,
            parameters: BTreeMap::new(),
        }
    }
}

/// Normalized workspace data. Callers can supply explicit conventions or
/// decode settings for a particular pnpm release with [`Self::from_pnpm_version`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceConfig {
    /// Consolidate compatible locked releases when the workspace enables pnpm auto-deduplication.
    pub auto_dedupe: bool,
    /// Settings used to interpret importers, snapshots and source compatibility.
    pub resolution: ResolutionSettings,
    /// Explicit exceptions for unmet peer bindings.
    pub peer_rules: PeerRules,
    /// Configuration dependencies installed from pnpm's bootstrap lock document.
    pub config_dependencies: BTreeMap<String, Value>,
    /// Registry URLs by scope (or `default`) used to reconstruct omitted configuration tarball URLs.
    pub config_registries: BTreeMap<String, String>,
    /// Catalog name to package declarations, with `default` for the unnamed catalog.
    pub catalogs: BTreeMap<String, BTreeMap<String, String>>,
    /// Selector/replacement pairs in declaration order (ties can depend on it).
    pub overrides: Option<Vec<(String, String)>>,
    /// Rule precedence when two override selectors match equally well.
    pub override_tie_break: OverrideTieBreak,
    /// pnpm release responsible for this resolution, when known.
    pub pnpm_version: Option<node_semver::Version>,
    /// Workspace override for the package manager declaration's `onFail` policy.
    pub pm_on_fail: Option<String>,
    /// Path representation to use in peer snapshot identifiers.
    pub linked_peer_encoding: LinkedPeerEncoding,
    /// Declared package selectors mapped to workspace-relative patch file paths.
    pub patches: Option<BTreeMap<String, String>>,
    /// Hash algorithm and record shape for patches in this workspace.
    pub patch_encoding: PatchEncoding,
    /// Checksum format for package extensions, when the package manager is known.
    pub extension_checksum: Option<ExtensionChecksum>,
}

impl WorkspaceConfig {
    /// Read an exact package manager override supplied by an API caller.
    /// Call this before decoding a source whose bootstrap version may be stale.
    ///
    /// # Errors
    /// Rejects overrides other than an exact `pnpm@version`.
    pub fn explicit_pnpm_version(
        raw: &Value,
    ) -> Result<Option<node_semver::Version>, LockfileError> {
        raw.get("packageManager")
            .map(|manager| {
                manager
                    .as_str()
                    .and_then(|s| s.strip_prefix("pnpm@"))
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(|| {
                        LockfileError::InvalidDocument(
                            "packageManager must be an exact pnpm@version".into(),
                        )
                    })
            })
            .transpose()
    }

    /// Decode an API context's effective settings. An explicit `packageManager` option
    /// selects the runner. Otherwise use the manifest declaration and the bootstrap lock.
    ///
    /// # Errors
    /// Returns an error for an invalid runner override or invalid pnpm settings.
    pub fn from_pnpm_context(
        raw: &Value,
        manifest: Option<&Value>,
        recorded: Option<node_semver::Version>,
    ) -> Result<Self, LockfileError> {
        let version = Self::explicit_pnpm_version(raw)?.or_else(|| match manifest {
            Some(root) => Self::project_pnpm_version(root, recorded),
            None => recorded,
        });
        match version {
            Some(version) => Self::from_pnpm_version(raw, &version),
            None => Self::from_pnpm(raw),
        }
    }

    /// Decode a merge or repair source when only the final manifest is available.
    /// A source setting can override the runner; otherwise the source's bootstrap version
    /// takes precedence over the final manifest.
    ///
    /// # Errors
    /// Returns the configuration errors described by [`Self::from_pnpm_context`].
    pub fn from_pnpm_source(
        raw: &Value,
        final_manifest: Option<&Value>,
        recorded: Option<node_semver::Version>,
    ) -> Result<Self, LockfileError> {
        let fallback = if recorded.is_none() {
            final_manifest
        } else {
            None
        };
        Self::from_pnpm_context(raw, fallback, recorded)
    }

    /// Read the project's pnpm version, using its locked version for a compatible range
    /// or when the manifest leaves the version unspecified.
    #[must_use]
    pub fn project_pnpm_version(
        manifest: &Value,
        recorded: Option<node_semver::Version>,
    ) -> Option<node_semver::Version> {
        let modern_runner = recorded
            .as_ref()
            .filter(|v| RunnerSemantics::for_version(Some(v)).bootstrap_environment());
        let Some(manager) = crate::model::schema::PnpmManager::declared(manifest, modern_runner)
        else {
            return recorded;
        };
        // A range describes the desired runner. The lock records which runner produced these settings.
        manager.specifier.parse().ok().or(recorded)
    }

    /// Derive behavior from the selected pnpm release without storing duplicate state.
    #[must_use]
    pub fn runner_semantics(&self) -> RunnerSemantics<'_> {
        RunnerSemantics::for_version(self.pnpm_version.as_ref())
    }

    /// Decode workspace settings using the lockfile conventions of this pnpm release.
    ///
    /// # Errors
    /// Returns the configuration decoding errors described by [`Self::from_pnpm`].
    pub fn from_pnpm_version(
        value: &Value,
        v: &node_semver::Version,
    ) -> Result<Self, LockfileError> {
        // The structured workspace forms were introduced in pnpm 12.24.
        let semantics = RunnerSemantics::for_version(Some(v));
        if !semantics.grouped_package_maps()
            && [("catalog", "entries"), ("overrides", "rules")]
                .into_iter()
                .any(|(field, key)| value[field][key].is_object())
        {
            return Err(LockfileError::InvalidDocument(
                "grouped catalog and override settings require pnpm 12.24 or newer".into(),
            ));
        }
        let mut config = Self::decode_pnpm(value, semantics)?;
        if semantics.native_resolver() {
            config.normalize_native_extensions();
        }
        if semantics.structured_patches() {
            super::patch::check_selectors(
                config.patches.iter().flat_map(|entries| entries.keys()),
            )?;
        } else if value["patchedDependencies"]
            .as_object()
            .is_some_and(|m| m.values().any(Value::is_object))
        {
            return Err(LockfileError::InvalidDocument(
                "structured patchedDependencies require pnpm 12.30 or newer".into(),
            ));
        }
        config.peer_rules.version_matching = PeerVersionMatching::for_pnpm(Some(v));
        // Only an unpinned runner needs to infer the default from a lockfile.
        config.resolution.parameters.remove("autoDedupe");
        if semantics.defaults_to_v13() {
            if value["lockfile"]["format"] == "v9" {
                return Err(LockfileError::InvalidDocument(
                    "pnpm 13 cannot write lockfile.format v9".into(),
                ));
            }
            config.auto_dedupe = value["autoDedupe"].as_bool().unwrap_or(true);
            config
                .resolution
                .parameters
                .entry("addMissingPeerTypes".into())
                .or_insert(Value::Bool(true));
            config.resolution.dedupe_peer_dependents = false;
            config.resolution.lock.dedupe_peers = false;
            config.resolution.lock.project_scoped_optional_peers = false;
            config.resolution.optional_peer_scope = OptionalPeerScope::Project;
            config.resolution.ignored_optional_dependencies = None;
        }
        config.pnpm_version = Some(v.clone());
        config.extension_checksum = Some(semantics.extension_checksum());
        config.override_tie_break = semantics.override_tie_break();
        config.patch_encoding = semantics.patch_encoding();
        config.linked_peer_encoding = semantics.linked_peer_encoding();
        if !semantics.project_scoped_optional_peers() {
            config.resolution.optional_peer_scope = OptionalPeerScope::Workspace;
        }
        Ok(config)
    }

    pub(crate) fn matches_catalog_ranges(&self) -> bool {
        self.runner_semantics().matches_catalog_ranges()
    }

    pub(crate) fn supports_omitted_workspace_link(&self, catalog: bool) -> bool {
        self.runner_semantics()
            .supports_omitted_workspace_link(catalog)
    }

    pub(crate) fn records_link_directory(&self) -> bool {
        self.runner_semantics().records_link_directory()
    }

    /// Whether convergence must reconcile a changed, newly specified, or removed runner version.
    #[must_use]
    pub fn changes_pnpm_version(&self, other: &Self) -> bool {
        self.pnpm_version != other.pnpm_version
    }

    /// Peer warning exceptions affect admissible bindings, not the installed records themselves.
    pub(crate) fn same_resolution_configuration(&self, other: &Self) -> bool {
        if self.peer_rules == other.peer_rules {
            return self == other;
        }
        let mut same_rules = self.clone();
        same_rules.peer_rules.clone_from(&other.peer_rules);
        same_rules == *other
    }

    pub(crate) fn matches_pnpm(&self, target: &Self) -> bool {
        target.pnpm_version.is_none() || self.pnpm_version == target.pnpm_version
    }

    /// Decode one effective pnpm configuration object. Files, configuration
    /// precedence, and workspace-glob expansion belong to the caller.
    ///
    /// # Errors
    /// Returns an error when a recognized setting has an invalid type or declaration.
    pub fn from_pnpm(value: &Value) -> Result<Self, LockfileError> {
        Self::decode_pnpm(value, RunnerSemantics::for_version(None))
    }

    fn decode_pnpm(value: &Value, runner: RunnerSemantics<'_>) -> Result<Self, LockfileError> {
        if !value.is_object() {
            return Err(LockfileError::InvalidDocument(
                "pnpm configuration must be an object".into(),
            ));
        }
        let mut catalogs: BTreeMap<String, BTreeMap<String, String>> =
            decode(value, "catalogs")?.unwrap_or_default();
        let catalog = package_specifiers(value, "catalog", "entries")?
            .map(|entries| entries.into_iter().collect());
        if let Some(default) = catalog
            && catalogs.insert("default".into(), default).is_some()
        {
            return Err(LockfileError::InvalidDocument(
                "the default catalog was defined multiple times".into(),
            ));
        }
        let mut config_registries = BTreeMap::new();
        if let Some(url) = value["registry"].as_str() {
            config_registries.insert("default".into(), url.to_owned());
        }
        for (key, entry) in value["registries"].as_object().into_iter().flatten() {
            if let Some(url) = entry.as_str() {
                config_registries.insert(key.clone(), url.to_owned());
            } else if let Some(scopes) = entry["scopes"].as_array() {
                for scope in scopes.iter().filter_map(Value::as_str) {
                    let scope = if scope == "@" { "default" } else { scope };
                    config_registries.insert(scope.to_owned(), key.clone());
                }
            }
        }
        let dedupe_peer_dependents = decode(value, "dedupePeerDependents")?.unwrap_or(true);
        let project_scoped_optional_peers =
            decode(value, "projectScopedOptionalPeers")?.unwrap_or(false);
        let mut parameters: BTreeMap<_, _> = [
            "peersSuffixMaxLength",
            "addMissingPeerTypes",
            "linkWorkspacePackages",
            "preferWorkspacePackages",
        ]
        .into_iter()
        .filter_map(|field| value.get(field).map(|v| (field.into(), v.clone())))
        .collect();
        if let Some(targets) = decode::<Vec<String>>(&value["supportedArchitectures"], "resolve")? {
            let targets = targets
                .iter()
                .map(|s| resolution_platform(s))
                .collect::<Result<std::collections::BTreeSet<_>, _>>()?;
            if targets.is_empty() {
                return Err(LockfileError::InvalidDocument(
                    "supportedArchitectures.resolve must not be empty".into(),
                ));
            }
            parameters.insert("resolvePlatforms".into(), serde_json::json!(targets));
        }
        if value["autoDedupe"] == false {
            parameters.insert("autoDedupe".into(), Value::Bool(false));
        }
        let hooks_enabled = value["ignorePnpmfile"] != true;
        let normalize =
            |p: &str| workspace_file_path(p, usize::MAX).map_err(LockfileError::InvalidDocument);
        let hook_checksum = match value.get("pnpmfileChecksum").filter(|_| hooks_enabled) {
            Some(Value::Object(sources)) => {
                let mut files = serde_json::Map::new();
                for (path, source) in sources {
                    let key = normalize(path)?;
                    if let Some(previous) = files.insert(key, source.clone())
                        && previous != *source
                    {
                        return Err(LockfileError::InvalidDocument(format!(
                            "conflicting pnpmfile sources for {path}"
                        )));
                    }
                }
                Some(Value::Object(files))
            }
            other => other.cloned(),
        };
        if hooks_enabled
            && let Some(path) = decode::<String>(value, "globalPnpmfile")?
                .as_deref()
                .filter(|s| !s.is_empty())
        {
            let path = if std::path::Path::new(path).is_absolute() {
                path.to_owned()
            } else {
                normalize(path)?
            };
            parameters.insert("globalPnpmfile".into(), path.into());
        }
        if decode::<bool>(value, "dedupeInjectedDeps")? == Some(false) {
            parameters.insert("dedupeInjectedDeps".into(), Value::Bool(false));
        }
        let hook_paths =
            pnpmfile_paths(value, usize::MAX).map_err(LockfileError::InvalidDocument)?;
        if !hook_paths.is_empty() {
            // pnpm executes distinct configured paths in declaration order.
            parameters.insert("pnpmfile".into(), Value::from(hook_paths));
        }
        let lockfile = &value["lockfile"];
        if let Some(format) = decode::<String>(lockfile, "format")? {
            if !matches!(format.as_str(), "v9" | "v13") {
                return Err(LockfileError::InvalidDocument(
                    "lockfile.format must be v9 or v13".into(),
                ));
            }
            parameters.insert(LOCKFILE_FORMAT.into(), format.into());
        }
        if decode::<bool>(lockfile, "includeResolutionSettings")? == Some(true) {
            parameters.insert(INCLUDE_RESOLUTION_SETTINGS.into(), Value::Bool(true));
        }
        match decode::<String>(lockfile, "integrityTarget")?.as_deref() {
            None | Some("resource") => {}
            Some("tar") => {
                parameters.insert(INTEGRITY_TARGET.into(), Value::String("tar".into()));
            }
            Some(_) => {
                return Err(LockfileError::InvalidDocument(format!(
                    "pnpm configuration {INTEGRITY_TARGET}: expected resource or tar"
                )));
            }
        }
        Ok(Self {
            auto_dedupe: decode(value, "autoDedupe")?.unwrap_or(false),
            peer_rules: PeerRules::from_pnpm(value, PeerVersionMatching::Unspecified)?,
            resolution: ResolutionSettings {
                lock: LockSettings {
                    auto_install_peers: decode(value, "autoInstallPeers")?.unwrap_or(true),
                    dedupe_peers: decode(value, "dedupePeers")?.unwrap_or(false),
                    project_scoped_optional_peers,
                    exclude_links_from_lockfile: decode(value, "excludeLinksFromLockfile")?
                        .unwrap_or(false),
                },
                workspace_root_peers: decode(value, "resolvePeersFromWorkspaceRoot")?
                    .unwrap_or(true),
                dedupe_peer_dependents,
                optional_peer_scope: if dedupe_peer_dependents && !project_scoped_optional_peers {
                    OptionalPeerScope::Workspace
                } else {
                    OptionalPeerScope::Project
                },
                inject_workspace_packages: decode(value, "injectWorkspacePackages")?
                    .unwrap_or(false),
                package_extensions: value.get("packageExtensions").cloned(),
                ignored_optional_dependencies: {
                    let patterns =
                        optional_patterns(value.get("ignoredOptionalDependencies"), true)?;
                    (!patterns.is_empty()).then(|| Value::from(patterns))
                },
                pnpmfile_checksum: hook_checksum,
                parameters,
            },
            catalogs,
            config_registries,
            config_dependencies: decode(value, "configDependencies")?.unwrap_or_default(),
            overrides: package_specifiers(value, "overrides", "rules")?,
            override_tie_break: OverrideTieBreak::default(),
            pnpm_version: None,
            pm_on_fail: decode(value, "pmOnFail")?,
            linked_peer_encoding: LinkedPeerEncoding::default(),
            patches: patch_paths(value, runner)?,
            // Structured declarations came after pnpm dropped the path from
            // patch records. This also identifies the encoding without a pin.
            patch_encoding: if value["patchedDependencies"]
                .as_object()
                .is_some_and(|entries| entries.values().any(Value::is_object))
            {
                PatchEncoding::Sha256
            } else {
                PatchEncoding::default()
            },
            extension_checksum: None,
        })
    }
}

pub(crate) fn decode<T: serde::de::DeserializeOwned>(
    value: &Value,
    field: &str,
) -> Result<Option<T>, LockfileError> {
    value
        .get(field)
        .map(|v| {
            serde_json::from_value(v.clone()).map_err(|e| {
                LockfileError::InvalidDocument(format!("pnpm configuration {field}: {e}"))
            })
        })
        .transpose()
}

/// pnpm records the sorted set of resolution targets. Fetch-only platform
/// filters do not authorize omitting a dependency from the lockfile.
fn resolution_platform(entry: &str) -> Result<String, LockfileError> {
    let (os, cpu, suffix) = if entry == "current" {
        const OS: &str = if cfg!(target_os = "macos") {
            "darwin"
        } else if cfg!(windows) {
            "win32"
        } else {
            std::env::consts::OS
        };
        const LIBC: &str = if cfg!(all(target_os = "linux", target_env = "musl")) {
            "musl"
        } else {
            ""
        };
        (OS, std::env::consts::ARCH, LIBC)
    } else {
        let Some((head, rest)) = entry
            .split_once('-')
            .filter(|(head, _)| !head.is_empty() && !entry.ends_with('-') && !entry.contains("--"))
        else {
            return Err(LockfileError::InvalidDocument(format!(
                "invalid supportedArchitectures.resolve target {entry:?}"
            )));
        };
        match rest {
            "apple-darwin" => ("darwin", head, ""),
            "unknown-linux-gnu" => ("linux", head, "gnu"),
            "unknown-linux-musl" => ("linux", head, "musl"),
            "pc-windows-msvc" => ("win32", head, ""),
            _ => {
                let (cpu, suffix) = rest.split_once('-').unwrap_or((rest, ""));
                (head, cpu, suffix)
            }
        }
    };
    let cpu = match cpu {
        "x86_64" | "amd64" => "x64",
        "x86" => "ia32",
        "aarch64" => "arm64",
        cpu => cpu,
    };
    let mut platform = format!("{os}-{cpu}");
    let mut family = None;
    let mut has_suffix = false;
    for part in suffix.split('-').filter(|part| !part.is_empty()) {
        // pnpm drops gnu and glibc aliases wherever they appear. A libc
        // component kept in the tag must precede any ABI or N-API version.
        let implicit = matches!(part, "gnu" | "glibc");
        let glibc = implicit || part.starts_with("manylinux_");
        if (glibc || part == "musl" || part.starts_with("musllinux_"))
            && (os != "linux"
                || (!implicit && has_suffix)
                || family.replace(glibc).is_some_and(|old| old != glibc))
        {
            return Err(LockfileError::InvalidDocument(format!(
                "invalid supportedArchitectures.resolve target {entry:?}"
            )));
        }
        if !implicit {
            has_suffix = true;
            platform.push('-');
            platform.push_str(part);
        }
    }
    Ok(platform)
}

// The lock records patch hashes. Installation and advisory metadata
// belong to pnpm, but the project must still supply every patch path.
fn patch_paths(
    value: &Value,
    runner: RunnerSemantics<'_>,
) -> Result<Option<BTreeMap<String, String>>, LockfileError> {
    let Some(group) = value.get("patchedDependencies").filter(|g| !g.is_null()) else {
        return Ok(None);
    };
    let invalid =
        || LockfileError::InvalidDocument("invalid pnpm configuration patchedDependencies".into());
    let valid_policy = |v: &Value| {
        matches!(v.as_str(), Some("error" | "warn" | "ignore"))
            || v == "prune" && runner.prunes_unused_rules()
    };
    let entries = if let Some(rules) = group.get("rules").and_then(Value::as_object) {
        if !group
            .as_object()
            .expect("patch section")
            .iter()
            .all(|(k, v)| k == "rules" || k == "unused" && valid_policy(v))
        {
            return Err(invalid());
        }
        rules
    } else {
        group.as_object().ok_or_else(invalid)?
    };
    let paths = entries
        .iter()
        .map(|(selector, entry)| {
            let path = if let Some(path) = entry.as_str() {
                path
            } else {
                let detail = entry.as_object().ok_or_else(invalid)?;
                for (key, value) in detail {
                    let valid = match key.as_str() {
                        "path" => value.is_string(),
                        "unused" => valid_policy(value),
                        "fixes" => value
                            .as_array()
                            .is_some_and(|ids| ids.iter().all(Value::is_string)),
                        _ => false,
                    };
                    if !valid {
                        return Err(invalid());
                    }
                }
                entry["path"].as_str().ok_or_else(invalid)?
            };
            Ok((selector.clone(), path.to_owned()))
        })
        .collect::<Result<_, LockfileError>>()?;
    Ok(Some(paths))
}

/// pnpm 12.24 accepts an embedded package map and optional policy fields.
/// A literal package named "entries" or "rules" remains a flat selector
/// when the corresponding value is a string.
fn package_specifiers(
    value: &Value,
    field: &str,
    key: &str,
) -> Result<Option<Vec<(String, String)>>, LockfileError> {
    let group = &value[field];
    if group.get(key).is_some_and(Value::is_object) {
        for (option, value) in group.as_object().expect("grouped setting") {
            if option == key {
                continue;
            }
            let valid = matches!(
                (field, option.as_str(), value.as_str()),
                ("overrides", "unused", Some("warn" | "ignore"))
                    | ("catalog", "unused", Some("ignore" | "prune"))
                    | ("catalog", "mode", Some("manual" | "strict" | "prefer"))
                    | ("catalog", "defaultSaveTarget", Some(_))
            );
            if !valid {
                return Err(LockfileError::InvalidDocument(format!(
                    "invalid pnpm configuration {field}.{option} in grouped form"
                )));
            }
        }
        // Read the nested map in declaration order, using the same strict
        // string validation as the original flat form.
        string_rules(group, key)
    } else {
        string_rules(value, field)
    }
}

pub(crate) fn string_rules(
    value: &Value,
    field: &str,
) -> Result<Option<Vec<(String, String)>>, LockfileError> {
    value
        .get(field)
        .map(|value| {
            let object = value.as_object().ok_or_else(|| {
                LockfileError::InvalidDocument(format!(
                    "pnpm configuration {field} must be a mapping"
                ))
            })?;
            object
                .iter()
                .map(|(selector, value)| {
                    value
                        .as_str()
                        .map(|v| (selector.clone(), v.into()))
                        .ok_or_else(|| {
                            LockfileError::InvalidDocument(format!(
                                "pnpm configuration {field}.{selector} must be a string"
                            ))
                        })
                })
                .collect()
        })
        .transpose()
}

#[cfg(test)]
mod grouped_settings_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn grouped_catalog_and_overrides_preserve_flat_maps_and_order() {
        let base = json!({
            "catalog": {"entries":"^1", "mode":"^2"},
            "catalogs": {"tools":{"tool":"^3"}},
            "overrides": {"rules":"4.0.0", "consumer>leaf":"catalog:"}
        });
        let grouped = json!({
            "catalog": {
                "entries": base["catalog"], "unused": "prune",
                "mode": "strict", "defaultSaveTarget":"tools"
            },
            "catalogs": base["catalogs"],
            "overrides": {"unused":"ignore", "rules":base["overrides"]}
        });
        let version = "12.24.0".parse().unwrap();
        let flat = WorkspaceConfig::from_pnpm_version(&base, &version).unwrap();
        assert_eq!(
            flat,
            WorkspaceConfig::from_pnpm_version(&grouped, &version).unwrap()
        );
        assert_eq!(
            flat.overrides.as_ref().unwrap()[0],
            ("rules".into(), "4.0.0".into())
        );
        assert_eq!(flat.catalogs["default"]["entries"], "^1");
        assert_eq!(
            WorkspaceConfig::from_pnpm(&base).unwrap(),
            WorkspaceConfig::from_pnpm(&grouped).unwrap()
        );
        assert!(WorkspaceConfig::from_pnpm_version(&grouped, &"12.23.0".parse().unwrap()).is_err());
        assert!(WorkspaceConfig::from_pnpm_version(&base, &"12.23.0".parse().unwrap()).is_ok());
        for bad in [
            json!({"catalog":{"entries":{},"foo":"^1"}}),
            json!({"overrides":{"rules":{},"unused":"prune"}}),
            json!({"catalog":{"entries":{},"mode":"invalid"}}),
            json!({"catalog":{"entries":{"foo":[]}}}),
            json!({"catalog":{"entries":{}},"catalogs":{"default":{}}}),
            json!({"catalog":{"foo":"^1"},"catalogs":{"default":{"bar":"^2"}}}),
        ] {
            assert!(
                WorkspaceConfig::from_pnpm_version(&bad, &version).is_err(),
                "{bad}"
            );
        }
        assert!(WorkspaceConfig::from_pnpm_version(&json!({"catalog":{"entries":{},"unused":"ignore","mode":"manual"},"overrides":{"rules":{},"unused":"warn"}}), &version).is_ok());
    }
}
