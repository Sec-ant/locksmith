//! Check bootstrap dependencies and settings recorded in the lockfile.
use crate::{
    LockfileError, Value,
    model::{error::missing, schema},
};

use super::{INCLUDE_RESOLUTION_SETTINGS, INTEGRITY_TARGET, LockSettings, WorkspaceConfig};

impl LockSettings {
    pub(crate) fn from_document(
        document: &Value,
        version: Option<&node_semver::Version>,
    ) -> Result<Self, LockfileError> {
        let Some(settings) = document.get("settings") else {
            return Ok(Self::default());
        };
        let settings = settings
            .as_object()
            .ok_or_else(|| LockfileError::InvalidDocument("settings must be a mapping".into()))?;
        let quoted = super::RunnerSemantics::for_version(version).accepts_quoted_lock_booleans();
        let boolean = |name: &str, default| match settings.get(name) {
            None => Ok(default),
            Some(Value::Bool(value)) => Ok(*value),
            Some(Value::String(value)) if quoted && value == "true" => Ok(true),
            Some(Value::String(value)) if quoted && value == "false" => Ok(false),
            Some(_) => Err(LockfileError::InvalidDocument(format!(
                "settings/{name} must be a boolean"
            ))),
        };
        Ok(Self {
            auto_install_peers: boolean("autoInstallPeers", true)?,
            dedupe_peers: boolean("dedupePeers", false)?,
            project_scoped_optional_peers: boolean("projectScopedOptionalPeers", false)?,
            exclude_links_from_lockfile: boolean("excludeLinksFromLockfile", false)?,
        })
    }
}

pub(crate) fn bootstrap_version(environment: &Value) -> Option<node_semver::Version> {
    environment["importers"]["."]["packageManagerDependencies"]["pnpm"]["version"]
        .as_str()?
        .parse()
        .ok()
}

pub(crate) fn locked_config_resolution<'a>(
    env: &'a Value,
    name: &str,
    pin: &Value,
    version: &str,
    integrity: &str,
) -> Option<&'a Value> {
    let resolution = env["packages"]
        .get(format!("{name}@{version}"))?
        .get("resolution")?;
    (integrity.starts_with("sha")
        && version.parse::<node_semver::Version>().is_ok()
        && pin["specifier"] == version
        && pin["version"] == version
        && resolution["integrity"] == integrity)
        .then_some(resolution)
}

impl WorkspaceConfig {
    /// Use the peer settings recorded in a project lock when its workspace
    /// configuration is absent. Runner-specific linked encoding stays unspecified.
    pub(crate) fn from_lock_settings(
        project: &Value,
        version: Option<&node_semver::Version>,
    ) -> Result<Self, LockfileError> {
        let mut config = Self {
            resolution: super::ResolutionSettings {
                lock: LockSettings::from_document(project, version)?,
                ..Default::default()
            },
            pnpm_version: version.cloned(),
            ..Default::default()
        };
        if version.is_some() {
            config.peer_rules.version_matching = super::PeerVersionMatching::for_pnpm(version);
        }
        Ok(config)
    }

    pub(crate) fn matches_config_dependencies(&self, environment: Option<&Value>) -> bool {
        // pnpm 9/10 keep configuration packages outside the project lock.
        if environment.is_none()
            && self.pnpm_version.is_some()
            && self.runner_semantics().legacy_settings()
        {
            return true;
        }
        let recorded = environment.and_then(|env| env["importers"]["."].get("configDependencies"));
        let entries = recorded.and_then(Value::as_object);
        if recorded.is_some() && entries.is_none()
            || entries.map_or(0, |deps| deps.len()) != self.config_dependencies.len()
        {
            return false;
        }
        self.config_dependencies.iter().all(|(name, declaration)| {
            let Some(pin) = entries.and_then(|deps| deps.get(name)) else {
                return false;
            };
            let Some(spec) = declaration
                .as_str()
                .or_else(|| declaration.get("integrity")?.as_str())
            else {
                return false;
            };
            if let Some((version, integrity)) = spec
                .split_once('+')
                .filter(|(_, hash)| hash.starts_with("sha"))
            {
                let Some(resolution) = locked_config_resolution(
                    environment.expect("recorded bootstrap dependency"),
                    name,
                    pin,
                    version,
                    integrity,
                ) else {
                    return false;
                };
                declaration.get("tarball").is_none_or(|url| {
                    match resolution.get("tarball") {
                        Some(locked) => locked == url,
                        None => {
                            // pnpm omits a registry's conventional tarball URL, even when explicitly configured.
                            let base = name
                                .split_once('/')
                                .and_then(|(scope, _)| self.config_registries.get(scope))
                                .or_else(|| self.config_registries.get("default"))
                                .map_or("https://registry.npmjs.org", String::as_str);
                            url.as_str()
                                == Some(&crate::model::registry::registry_tarball(
                                    base, name, version,
                                ))
                        }
                    }
                })
            } else {
                declaration.is_string()
                    && pin["specifier"] == spec
                    && pin["version"]
                        .as_str()
                        .and_then(|v| v.parse::<node_semver::Version>().ok())
                        .is_some_and(|version| {
                            spec.parse::<node_semver::Range>().map_or(true, |range| {
                                version.satisfies_with_prerelease(&range, true)
                            })
                        })
            }
        })
    }

    fn supported_lock_settings(&self, mut settings: LockSettings) -> LockSettings {
        if !self
            .runner_semantics()
            .records_project_scoped_optional_peers()
        {
            settings.project_scoped_optional_peers = false;
        }
        settings
    }

    pub(crate) fn read_lock_settings(
        &self,
        document: &Value,
    ) -> Result<LockSettings, LockfileError> {
        Ok(self.supported_lock_settings(LockSettings::from_document(
            document,
            self.pnpm_version.as_ref(),
        )?))
    }

    pub(crate) fn recorded_settings(&self) -> LockSettings {
        let mut settings = self.supported_lock_settings(self.resolution.lock.clone());
        settings.project_scoped_optional_peers &= self.resolution.dedupe_peer_dependents;
        settings
    }

    pub(crate) fn equivalent_recorded_settings(
        &self,
        left: &Value,
        right: &Value,
    ) -> Result<bool, LockfileError> {
        if LockSettings::from_document(left, self.pnpm_version.as_ref())?
            != LockSettings::from_document(right, self.pnpm_version.as_ref())?
        {
            return Ok(false);
        }
        let defaults = [
            ("peersSuffixMaxLength", Value::from(1000)),
            ("injectWorkspacePackages", Value::Bool(false)),
            ("addMissingPeerTypes", Value::Bool(false)),
            ("autoDedupe", Value::Bool(false)),
            ("dedupeInjectedDeps", Value::Bool(true)),
            ("dedupePeerDependents", Value::Bool(true)),
            ("linkWorkspacePackages", Value::Bool(false)),
            ("integrityTarget", Value::from("resource")),
        ];
        let [left, right] = [left, right].map(|document| {
            let mut settings = document["settings"]
                .as_object()
                .cloned()
                .unwrap_or_default();
            for name in [
                "autoInstallPeers",
                "dedupePeers",
                "projectScopedOptionalPeers",
                "excludeLinksFromLockfile",
            ] {
                settings.remove(name);
            }
            for (name, default) in &defaults {
                if settings.get(*name) == Some(default) {
                    settings.remove(*name);
                }
            }
            settings
        });
        Ok(left == right)
    }

    pub(crate) fn check_recorded_peer_suffix(&self, doc: &Value) -> Result<(), LockfileError> {
        let key = "peersSuffixMaxLength";
        let default_suffix = Value::from(1000);
        let expected = self
            .resolution
            .parameters
            .get(key)
            .unwrap_or(&default_suffix);
        Self::check_recorded_setting(&doc["settings"], key, expected, &default_suffix)
    }

    pub(crate) fn requested_v13(&self) -> Option<bool> {
        self.resolution
            .parameters
            .get(super::LOCKFILE_FORMAT)
            .map(|v| v == "v13")
            .or_else(|| self.runner_semantics().defaults_to_v13().then_some(true))
    }

    // Without a runner pin the resolution settings distinguish pnpm 13's
    // defaults from 12.23+, which also records dedupePeerDependents.
    fn v13_defaults(&self, doc: &Value) -> bool {
        self.runner_semantics().defaults_to_v13()
            || self.pnpm_version.is_none()
                && schema::is_v13(doc)
                && doc["settings"].get("dedupePeerDependents").is_none()
                && doc["settings"].get("dedupeInjectedDeps").is_some()
    }

    pub(crate) fn optional_exclusions_for(&self, doc: &Value) -> &Option<Value> {
        // pnpm 13 dropped ignoredOptionalDependencies in favor of overrides.
        if self.v13_defaults(doc) {
            &None
        } else {
            &self.resolution.ignored_optional_dependencies
        }
    }

    pub(crate) fn auto_dedupe_for(&self, doc: &Value) -> bool {
        self.auto_dedupe
            || (self.pnpm_version.is_none()
                && !self.resolution.parameters.contains_key("autoDedupe")
                && self.v13_defaults(doc))
    }

    pub(crate) fn resolution_platforms(&self) -> Option<&[Value]> {
        self.resolution
            .parameters
            .get("resolvePlatforms")?
            .as_array()
            .filter(|targets| {
                !targets.is_empty() && self.runner_semantics().records_resolve_platforms()
            })
            .map(Vec::as_slice)
    }

    pub(crate) fn check_recorded_settings(&self, doc: &Value) -> Result<(), LockfileError> {
        self.check_recorded_peer_suffix(doc)?;
        let settings = &doc["settings"];
        let semantics = self.runner_semantics();
        if semantics.records_resolve_platforms()
            && settings.get("resolvePlatforms")
                != self.resolution.parameters.get("resolvePlatforms")
        {
            return Err(missing(
                &["settings", "resolvePlatforms"],
                "resolution platforms differ from supportedArchitectures.resolve",
            ));
        }
        let disabled = Value::Bool(false);
        let missing_peer_types = Value::Bool(self.v13_defaults(doc));
        for (key, expected, supported) in [
            (
                "injectWorkspacePackages",
                &Value::Bool(self.resolution.inject_workspace_packages),
                semantics.records_injected_workspace_packages(),
            ),
            (
                "addMissingPeerTypes",
                self.resolution
                    .parameters
                    .get("addMissingPeerTypes")
                    .unwrap_or(&missing_peer_types),
                semantics.records_missing_peer_types(),
            ),
        ] {
            if supported {
                Self::check_recorded_setting(settings, key, expected, &disabled)?;
            }
        }
        Ok(())
    }

    fn check_recorded_setting(
        settings: &Value,
        key: &str,
        expected: &Value,
        default: &Value,
    ) -> Result<(), LockfileError> {
        if settings.get(key).unwrap_or(default) != expected {
            return Err(missing(
                &["settings", key],
                "lockfile setting differs from the workspace; regenerate the lockfile with pnpm",
            ));
        }
        Ok(())
    }

    pub(crate) fn frozen_settings_mismatch(&self, document: &Value) -> Option<&'static str> {
        let settings = &document["settings"];
        let parameters = &self.resolution.parameters;
        let semantics = self.runner_semantics();
        let v13 = self.requested_v13().unwrap_or(schema::is_v13(document));
        let defaults = self.v13_defaults(document);
        if defaults && settings["dedupePeerDependents"] == true {
            return Some("dedupePeerDependents");
        }
        // Prior to 12.23 the entire resolution-settings group was optional.
        // A known runner or even one recorded field disambiguates partial data.
        let early_v13 = self.pnpm_version.is_none()
            && schema::is_v13(document)
            && [
                "autoDedupe",
                "dedupeInjectedDeps",
                "dedupePeerDependents",
                "linkWorkspacePackages",
            ]
            .iter()
            .all(|key| settings.get(key).is_none());
        if (parameters.get(INCLUDE_RESOLUTION_SETTINGS) == Some(&Value::Bool(true))
            && semantics.checks_resolution_settings())
            || (v13 && semantics.records_v13_settings() && !early_v13)
        {
            let enabled = Value::Bool(true);
            let disabled = Value::Bool(false);
            let expected = [
                ("autoDedupe", &Value::Bool(self.auto_dedupe_for(document))),
                (
                    "dedupeInjectedDeps",
                    parameters.get("dedupeInjectedDeps").unwrap_or(&enabled),
                ),
                (
                    "dedupePeerDependents",
                    &Value::Bool(self.resolution.dedupe_peer_dependents),
                ),
                (
                    "linkWorkspacePackages",
                    parameters.get("linkWorkspacePackages").unwrap_or(&disabled),
                ),
            ];
            for (name, value) in expected {
                if defaults && name == "dedupePeerDependents" {
                    continue;
                }
                if settings.get(name) != Some(value) {
                    return Some(name);
                }
            }
        }
        let recorded_integrity = settings
            .get("integrityTarget")
            .map_or(Some("resource"), Value::as_str);
        let configured_integrity = parameters
            .get(INTEGRITY_TARGET)
            .map_or(Some("resource"), Value::as_str);
        if semantics.checks_integrity_target() && recorded_integrity != configured_integrity {
            return Some("integrityTarget");
        }
        None
    }
}
