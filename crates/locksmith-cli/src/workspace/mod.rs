mod discovery;
mod npmrc;
mod patterns;
mod specifiers;

use locksmith::workspace_file_path;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Read},
    path::Path,
};

use serde_json::{Value, json};

use crate::{git::Blobs, status::Result};

pub(crate) use discovery::{Members, manifests, manifests_with_depth};

pub const MANIFEST_NAMES: [&str; 3] = ["package.json", "package.json5", "package.yaml"];

pub const CONFIG_FILES: &[&str] = &[
    "package.json",
    "package.json5",
    "package.yaml",
    "pnpm-workspace.yaml",
    ".npmrc",
];

pub(crate) const MAX_HOOK_BYTES: usize = 64 * 1024 * 1024;

pub const DEFAULT_HOOK_FILES: [&str; 2] = [".pnpmfile.mjs", ".pnpmfile.cjs"];

pub fn check_conflicts(
    conflicts: &BTreeSet<Vec<u8>>,
    relevant: impl Fn(&str) -> bool,
) -> Result<()> {
    let paths: Vec<_> = conflicts
        .iter()
        .filter_map(|p| std::str::from_utf8(p).ok())
        .filter(|p| relevant(p))
        .collect();
    if !paths.is_empty() {
        return Err(format!(
            "resolve dependency configuration first:\n  {}",
            paths.join("\n  ")
        )
        .into());
    }
    Ok(())
}

pub fn read_manifest(
    dir: &str,
    read: impl FnMut(&str) -> Result<Option<String>>,
) -> Result<Option<Value>> {
    Ok(read_named_manifest(dir, read)?.map(|(_, manifest)| manifest))
}

pub(super) fn read_regular_file(path: &Path) -> io::Result<Option<String>> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        // Opening a FIFO with no writer must not block the manifest reader.
        options.custom_flags(libc::O_NONBLOCK);
    }
    let mut file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Ok(None);
    }
    let mut text = String::with_capacity(meta.len().min(1024 * 1024) as usize);
    file.read_to_string(&mut text)?;
    Ok(Some(text))
}

pub(super) fn read_disk_manifest(path: &Path) -> Result<Option<String>> {
    match read_regular_file(path) {
        Ok(Some(text)) => Ok(Some(text)),
        Ok(None) => Err(format!("{}: expected a regular manifest file", path.display()).into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display()).into()),
    }
}

pub(super) fn read_named_manifest(
    dir: &str,
    mut read: impl FnMut(&str) -> Result<Option<String>>,
) -> Result<Option<(&'static str, Value)>> {
    for name in MANIFEST_NAMES {
        let path = if dir == "." {
            name.to_owned()
        } else {
            format!("{dir}/{name}")
        };
        let Some(text) = read(&path)? else { continue };
        return Ok(Some((name, parse_manifest(&path, &text)?)));
    }
    Ok(None)
}

pub(crate) fn parse_manifest(path: &str, text: &str) -> Result<Value> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let value: Value = if path.ends_with(".json5") {
        json5::from_str(text).map_err(|e| format!("{path}: {e}"))?
    } else if path.ends_with(".yaml") {
        serde_saphyr::from_str(text).map_err(|e| format!("{path}: {e}"))?
    } else {
        serde_json::from_str(text).map_err(|e| format!("{path}: {e}"))?
    };
    if !value.is_object() {
        return Err(format!("{path}: expected an object").into());
    }
    Ok(value)
}

pub struct Project {
    pub root: Value,
    pub has_root_manifest: bool,
    pub config: Value,
    pub workspace: bool,
    pub pnpm_version: Option<node_semver::Version>,
}

pub(super) fn apply_manager_policy(config: &mut locksmith::WorkspaceConfig) {
    if let Ok(policy) =
        std::env::var("pnpm_config_pm_on_fail").or_else(|_| std::env::var("PNPM_CONFIG_PM_ON_FAIL"))
    {
        config.pm_on_fail = Some(policy);
    }
}

impl Project {
    pub fn configuration(&self) -> Result<locksmith::WorkspaceConfig> {
        Ok(match &self.pnpm_version {
            Some(v) => locksmith::WorkspaceConfig::from_pnpm_version(&self.config, v)?,
            None => locksmith::WorkspaceConfig::from_pnpm(&self.config)?,
        })
    }

    pub fn read(
        blobs: &mut Blobs,
        tree: &str,
        prefix: &str,
        recorded_version: Option<node_semver::Version>,
    ) -> Result<Self> {
        Self::read_with_depth(blobs, tree, prefix, recorded_version, 0)
    }

    pub fn read_with_depth(
        blobs: &mut Blobs,
        tree: &str,
        prefix: &str,
        recorded_version: Option<node_semver::Version>,
        max_parent_depth: usize,
    ) -> Result<Self> {
        Self::read_for_context(blobs, tree, prefix, recorded_version, max_parent_depth)?
            .require_workspace()
    }

    pub fn read_for_context(
        blobs: &mut Blobs,
        tree: &str,
        prefix: &str,
        recorded_version: Option<node_semver::Version>,
        max_parent_depth: usize,
    ) -> Result<Self> {
        Self::from_files_with_depth(recorded_version, max_parent_depth, |path, hook| {
            let repo_path = repo_relative(prefix, path, max_parent_depth)?;
            if hook {
                blobs.read_limit(tree, &repo_path, MAX_HOOK_BYTES)
            } else {
                blobs.read(tree, &repo_path)
            }
        })
    }

    pub fn from_files_with_depth(
        recorded_version: Option<node_semver::Version>,
        max_parent_depth: usize,
        mut read: impl FnMut(&str, bool) -> Result<Option<String>>,
    ) -> Result<Self> {
        let manifest = read_manifest(".", |p| read(p, false))?;
        let has_root_manifest = manifest.is_some();
        let root = manifest.unwrap_or_else(|| json!({}));
        let recorded_version = if recorded_version.is_none()
            && pnpm_version(&root).is_none_or(|v| {
                locksmith::RunnerSemantics::for_version(Some(&v)).legacy_settings()
                    && root["devEngines"].get("packageManager").is_some()
            }) {
            read("pnpm-lock.yaml", false)?
                .as_deref()
                .and_then(|yaml| locksmith::MergeInput::from(yaml).recorded_pnpm_version())
        } else {
            recorded_version
        };
        let mut project =
            Self::from_manifest_with_depth(root, recorded_version, max_parent_depth, read)?;
        project.has_root_manifest = has_root_manifest;
        Ok(project)
    }

    pub fn require_workspace(self) -> Result<Self> {
        if !self.has_root_manifest && !self.workspace {
            return Err("missing root package manifest".into());
        }
        Ok(self)
    }

    pub fn from_manifest(
        root: Value,
        recorded_version: Option<node_semver::Version>,
        read: impl FnMut(&str, bool) -> Result<Option<String>>,
    ) -> Result<Self> {
        Self::from_manifest_with_depth(root, recorded_version, 0, read)
    }

    pub fn from_manifest_with_depth(
        root: Value,
        recorded_version: Option<node_semver::Version>,
        max_parent_depth: usize,
        read: impl FnMut(&str, bool) -> Result<Option<String>>,
    ) -> Result<Self> {
        let version = locksmith::WorkspaceConfig::project_pnpm_version(&root, recorded_version);
        Self::for_version(root, version, max_parent_depth, read)
    }

    pub fn for_version(
        root: Value,
        version: Option<node_semver::Version>,
        max_parent_depth: usize,
        mut read: impl FnMut(&str, bool) -> Result<Option<String>>,
    ) -> Result<Self> {
        let (mut config, workspace) = settings(&root, version.as_ref(), |p| read(p, false))?;
        // The core uses hook identity to select already-locked evidence. A
        // newly composed hook with no matching source must remain unresolved.
        // Only file contents read at this revision can attest to a repository hook.
        config
            .as_object_mut()
            .expect("workspace settings")
            .remove("pnpmfileChecksum");
        let mut hooks = serde_json::Map::new();
        let candidates = if config["ignorePnpmfile"] == true {
            Vec::new()
        } else {
            hook_candidates_with_depth(
                &config,
                version.as_ref().map(|v| v.major()),
                max_parent_depth,
            )?
        };
        for name in candidates {
            if let Some(contents) = read(&name, true)? {
                hooks.insert(name, Value::String(contents));
                if config.get("pnpmfile").is_none() {
                    break;
                }
            }
        }
        if !hooks.is_empty() {
            config["pnpmfileChecksum"] = Value::Object(hooks);
        }
        Ok(Self {
            root,
            has_root_manifest: true,
            config,
            workspace,
            pnpm_version: version,
        })
    }
}

pub fn pnpm_version(root: &Value) -> Option<node_semver::Version> {
    locksmith::WorkspaceConfig::project_pnpm_version(root, None)
}

/// Read the package-manager settings shared by workspace operations and inspection.
pub fn settings(
    root: &Value,
    version: Option<&node_semver::Version>,
    mut read: impl FnMut(&str) -> Result<Option<String>>,
) -> Result<(Value, bool)> {
    let semantics = locksmith::RunnerSemantics::for_version(version);
    let legacy = semantics.legacy_settings();
    let mut config = match root.get("pnpm").filter(|_| legacy) {
        Some(v) if v.is_object() => v.clone(),
        Some(_) => {
            return Err("package.json: expected pnpm to be an object".into());
        }
        None => json!({}),
    };
    let manifest_settings = config.as_object_mut().expect("manifest settings");
    if version.is_some() {
        manifest_settings.retain(|name, _| semantics.legacy_manifest_setting(name));
    } else {
        // Without a runner version we retain legacy settings, but membership
        // and the hook disable flag still come from workspace configuration.
        manifest_settings.remove("packages");
        manifest_settings.remove("ignorePnpmfile");
    }
    if legacy && let Some(resolutions) = root.get("resolutions") {
        let mut overrides = resolutions
            .as_object()
            .ok_or("package.json: expected resolutions to be an object")?
            .clone();
        if let Some(value) = config.get("overrides") {
            overrides.extend(
                value
                    .as_object()
                    .ok_or("package.json: expected pnpm.overrides to be an object")?
                    .clone(),
            );
        }
        config["overrides"] = overrides.into();
    }
    // pnpm's legacy install command reapplies the root-manifest options after
    // loading workspace YAML. Keep the authored manifest mapping separately
    // so that an actual root declaration has precedence. From 10.5.1 an empty
    // override object is omitted by getOptionsFromRootManifest.
    let manifest_options = if legacy && version.is_some() {
        let settings = config.as_object_mut().expect("manifest settings");
        if settings
            .get("overrides")
            .and_then(Value::as_object)
            .is_some_and(|m| m.is_empty())
        {
            settings.remove("overrides");
        }
        std::mem::take(settings)
    } else {
        Default::default()
    };
    if legacy && let Some(text) = read(".npmrc")? {
        npmrc::legacy_settings(&text, &mut config, version).map_err(|e| format!(".npmrc: {e}"))?;
    }
    let workspace = read("pnpm-workspace.yaml")?;
    if let Some(text) = &workspace {
        let settings: Option<serde_json::Map<String, Value>> =
            if semantics.grouped_package_maps() {
                serde_saphyr::from_str::<Option<specifiers::WorkspaceSpecifiers>>(text)
                    .map(|settings| settings.map(|settings| settings.0))
            } else {
                serde_saphyr::from_str(text)
            }
            .map_err(|e| format!("pnpm-workspace.yaml: {e}"))?;
        if let Some(mut settings) = settings {
            if semantics.requires_workspace_packages_key()
                && !settings.is_empty()
                && !settings.contains_key("packages")
            {
                return Err("pnpm-workspace.yaml: this pnpm version requires packages in a nonempty workspace configuration".into());
            }
            use locksmith::WorkspaceSettingsPolicy;
            let source = semantics.workspace_settings();
            if source != WorkspaceSettingsPolicy::GeneralSettings {
                settings.retain(|name, _| {
                    matches!(name.as_str(), "packages" | "catalog" | "catalogs")
                        || (source == WorkspaceSettingsPolicy::LegacySettings
                            && semantics.legacy_manifest_setting(name))
                });
            }
            if semantics.masks_yaml_overrides() {
                settings.remove("overrides");
            }
            if !semantics.workspace_yaml_registry() {
                settings.remove("registry");
            }
            config.as_object_mut().unwrap().extend(settings);
        }
    }
    config.as_object_mut().unwrap().extend(manifest_options);
    if semantics.workspace_config_includes()
        && config.get("include").is_some_and(|include| {
            !include.is_null()
                && !include.as_object().is_some_and(|map| map.is_empty())
                && !include.as_array().is_some_and(|list| list.is_empty())
        })
    {
        return Err(
            "pnpm workspace configuration includes require resolving delegated settings".into(),
        );
    }
    if let Some(overrides) = config.get_mut("overrides").and_then(Value::as_object_mut) {
        // pnpm 12.24 added grouped settings. A flat selector named "rules"
        // remains valid when its replacement is a string.
        let grouped = semantics.grouped_package_maps()
            && overrides.get("rules").is_some_and(Value::is_object);
        let rules = if grouped {
            overrides
                .get_mut("rules")
                .and_then(Value::as_object_mut)
                .expect("grouped override rules")
        } else {
            overrides
        };
        for (selector, spec) in rules {
            if let Some(name) = spec.as_str().and_then(|s| s.strip_prefix('$')) {
                *spec = Value::from(locksmith::root_override(Some(root), selector, name)?);
            }
        }
    }
    if config["globalPnpmfile"] == "" {
        config
            .as_object_mut()
            .expect("workspace settings")
            .remove("globalPnpmfile");
    }
    Ok((config, workspace.is_some()))
}

pub fn parent_depth(lock_dir: &Path, workspace_root: Option<&Path>) -> Result<usize> {
    let Some(root) = workspace_root else {
        return Ok(0);
    };
    let canonical_lock = lock_dir
        .canonicalize()
        .map_err(|e| format!("{}: {e}", lock_dir.display()))?;
    let rel = canonical_lock.strip_prefix(root).map_err(|_| {
        format!(
            "lockfile directory {} is outside --workspace-root {}",
            lock_dir.display(),
            root.display()
        )
    })?;
    Ok(rel.components().count())
}

pub fn patches(
    config: &locksmith::WorkspaceConfig,
    prefix: &str,
    read: impl FnMut(&str) -> Result<Option<String>>,
) -> Result<BTreeMap<String, String>> {
    repo_patches_with_depth(config, prefix, 0, read)
}

pub fn patches_with_depth(
    config: &locksmith::WorkspaceConfig,
    max_parent_depth: usize,
    mut read: impl FnMut(&str) -> Result<Option<String>>,
) -> Result<BTreeMap<String, String>> {
    let mut patches = BTreeMap::new();
    for path in config.patches.iter().flat_map(|m| m.values()) {
        if !patches.contains_key(path) {
            let file = workspace_file_path(path, max_parent_depth)?;
            let contents =
                read(&file)?.ok_or_else(|| format!("missing configured patch {file}"))?;
            patches.insert(path.clone(), contents);
        }
    }
    Ok(patches)
}

pub fn repo_patches_with_depth(
    config: &locksmith::WorkspaceConfig,
    prefix: &str,
    max_parent_depth: usize,
    mut read: impl FnMut(&str) -> Result<Option<String>>,
) -> Result<BTreeMap<String, String>> {
    let mut patches = BTreeMap::new();
    for path in config.patches.iter().flat_map(|m| m.values()) {
        if !patches.contains_key(path) {
            let file = repo_relative(prefix, path, max_parent_depth)?;
            let contents =
                read(&file)?.ok_or_else(|| format!("missing configured patch {file}"))?;
            patches.insert(path.clone(), contents);
        }
    }
    Ok(patches)
}

pub fn repo_relative(prefix: &str, path: &str, max_parent_depth: usize) -> Result<String> {
    let relative = workspace_file_path(path, max_parent_depth)?;
    let mut base: Vec<_> = prefix.split('/').filter(|p| !p.is_empty()).collect();
    for part in relative.split('/') {
        if part == ".." {
            base.pop().ok_or_else(|| {
                format!("configuration path {path:?} escapes the repository root")
            })?;
        } else {
            base.push(part);
        }
    }
    Ok(base.join("/"))
}

fn hook_candidates_with_depth(
    config: &Value,
    major: Option<u64>,
    max_parent_depth: usize,
) -> Result<Vec<String>> {
    if config.get("pnpmfile").is_some() {
        Ok(hook_paths_with_depth(config, max_parent_depth)?)
    } else if major.is_some_and(|v| v < 11) {
        Ok(vec![".pnpmfile.cjs".into()])
    } else {
        Ok(DEFAULT_HOOK_FILES.into_iter().map(str::to_owned).collect())
    }
}

pub use locksmith::pnpmfile_paths as hook_paths_with_depth;

pub fn file_inputs(config: &Value) -> Result<Vec<String>> {
    file_inputs_with_depth(config, 0)
}

pub fn file_inputs_with_depth(config: &Value, max_parent_depth: usize) -> Result<Vec<String>> {
    let mut paths = hook_paths_with_depth(config, max_parent_depth)?;
    if let Some(patches) = config.get("patchedDependencies") {
        for path in patches
            .as_object()
            .ok_or("patchedDependencies expects a mapping")?
            .values()
        {
            paths.push(workspace_file_path(
                path.as_str().ok_or("patch path must be a string")?,
                max_parent_depth,
            )?);
        }
    }
    Ok(paths)
}

#[cfg(test)]
#[test]
fn legacy_patch_settings_account_for_the_10_6_0_manifest_regression() {
    let root = json!({"pnpm":{"patchedDependencies":{"pkg@1":"root.patch"}}});
    for (version, expected) in [
        ("10.5.0", "root.patch"),
        ("10.6.0", "workspace.patch"),
        ("10.6.1", "root.patch"),
    ] {
        let (config, _) = settings(&root, Some(&version.parse().unwrap()), |path| {
            Ok((path == "pnpm-workspace.yaml")
                .then(|| "packages: []\npatchedDependencies: {pkg@1: workspace.patch}\n".into()))
        })
        .unwrap();
        assert_eq!(config["patchedDependencies"]["pkg@1"], expected);
    }
}

#[cfg(test)]
#[test]
fn legacy_root_manifest_settings_preserve_release_specific_allowlist() {
    // Cover the settings extractors' minor release boundaries through the
    // actual source reader, rather than only checking the version profile.
    for (name, value, before, introduced) in [
        (
            "configDependencies",
            json!({"workspace-config":"1.0.0"}),
            "10.4.0",
            "10.5.0",
        ),
        (
            "ignoredBuiltDependencies",
            json!(["builder"]),
            "10.4.0",
            "10.5.0",
        ),
        ("allowUnusedPatches", json!(true), "10.6.1", "10.7.0"),
        ("ignorePatchFailures", json!(true), "10.6.1", "10.7.0"),
        ("auditConfig", json!({"ignoreCves":[]}), "10.7.0", "10.8.0"),
        (
            "executionEnv",
            json!({"nodeVersion":"22.0.0"}),
            "10.10.0",
            "10.11.0",
        ),
        (
            "updateConfig",
            json!({"ignoreDependencies":["leaf"]}),
            "10.10.0",
            "10.11.0",
        ),
        ("allowBuilds", json!({"builder":true}), "10.25.0", "10.26.0"),
        ("requiredScripts", json!(["build"]), "10.27.0", "10.28.0"),
    ] {
        let root = json!({"pnpm":{(name):value}});
        for (runner, expected) in [
            (Some(before), None),
            (Some(introduced), Some(&value)),
            (Some("10.34.9"), Some(&value)),
            (Some("11.0.0"), None),
            (None, Some(&value)),
        ] {
            let version = runner.map(|runner| runner.parse().unwrap());
            let (effective, _) = settings(&root, version.as_ref(), |_| Ok(None)).unwrap();
            assert_eq!(effective.get(name), expected, "{name}: {runner:?}");
        }
    }
}
