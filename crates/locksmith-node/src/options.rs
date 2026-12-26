//! Decode JavaScript options and map them to core workspace inputs.
use std::collections::BTreeMap;

use crate::diagnostic::{self, Result};
use locksmith::{
    Lockfile, LockfileError, PeerRules, RegistryMetadata, RegistryRequest, Value, WorkspaceConfig,
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::json;

type Manifests = BTreeMap<String, Value>;
type Patches = BTreeMap<String, String>;

pub(super) enum Input {
    Yaml(String),
    Parsed(Lockfile, Option<locksmith::Version>),
}

impl Input {
    pub(super) fn parse(self, version: Option<&locksmith::Version>) -> Result<Lockfile> {
        match self {
            Self::Yaml(yaml) => Lockfile::parse_for_pnpm(yaml, version),
            Self::Parsed(lock, _) => match version {
                Some(version) => {
                    lock.check_source_catalogs(version)?;
                    lock.with_pnpm_version(version)
                }
                None => Ok(lock),
            },
        }
    }

    fn runner_hint(&self, recorded: Option<locksmith::Version>) -> Option<locksmith::Version> {
        match self {
            Self::Parsed(_, Some(version)) => Some(version.clone()),
            _ => recorded,
        }
    }

    pub(super) fn for_inspection(
        self,
        options: &PeerOptions,
    ) -> Result<(Lockfile, locksmith::PeerRules)> {
        let config = options
            .configuration(|| self.runner_hint(self.merge_input().recorded_pnpm_version()))?;
        Ok((self.parse(config.pnpm_version.as_ref())?, config.peer_rules))
    }

    pub(super) fn merge_input(&self) -> locksmith::MergeInput<'_> {
        match self {
            Self::Yaml(yaml) => yaml.as_str().into(),
            Self::Parsed(lock, _) => lock.into(),
        }
    }
}

pub(super) fn decode<T: DeserializeOwned>(raw: Value) -> Result<T> {
    serde_json::from_value(raw).map_err(|error| LockfileError::InvalidDocument(error.to_string()))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub(super) struct Validate {
    #[serde(default)]
    no_orphans: bool,
    #[serde(default)]
    canonical: bool,
    #[serde(default)]
    pnpm_major: Option<u64>,
    pub(super) pnpm_version: Option<locksmith::Version>,
}

impl From<Validate> for locksmith::ValidateOptions {
    fn from(value: Validate) -> Self {
        Self {
            no_orphans: value.no_orphans,
            canonical: value.canonical,
            pnpm_major: value.pnpm_major,
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub(super) struct Format {
    #[serde(default)]
    canonical: bool,
    #[serde(default)]
    pnpm_major: Option<u64>,
}

impl From<Format> for locksmith::FormatOptions {
    fn from(value: Format) -> Self {
        Self {
            canonical: value.canonical,
            pnpm_major: value.pnpm_major,
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum Request {
    Version { name: String, selector: String },
    Manifest { name: String, version: String },
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Evidence {
    Published {
        request: Request,
        manifest: Value,
        registry: String,
        #[serde(default, rename = "includeTarball")]
        include_tarball: bool,
    },
    Unavailable {
        #[serde(rename = "unavailableManifest")]
        unavailable: Unavailable,
    },
}

#[derive(Deserialize)]
struct Unavailable {
    name: String,
    version: String,
}

fn registry(entries: Vec<Evidence>, effective: bool) -> Result<Option<RegistryMetadata>> {
    if entries.is_empty() && !effective {
        return Ok(None);
    }
    let mut metadata = if effective {
        RegistryMetadata::for_pnpmfile()
    } else {
        RegistryMetadata::default()
    };
    for entry in entries {
        match entry {
            Evidence::Published {
                request,
                manifest,
                registry,
                include_tarball,
            } => {
                let request = match request {
                    Request::Version { name, selector } => {
                        RegistryRequest::Version { name, selector }
                    }
                    Request::Manifest { name, version } => {
                        RegistryRequest::Manifest { name, version }
                    }
                };
                metadata.insert(&request, manifest, &registry, include_tarball)?;
            }
            Evidence::Unavailable { unavailable } => {
                metadata.skip_manifest(&unavailable.name, &unavailable.version)
            }
        }
    }
    Ok(Some(metadata))
}

#[derive(Deserialize)]
pub(super) struct Merge {
    target: String,
    manifests: Manifests,
    configurations: [Value; 3],
    configuration: Value,
    #[serde(default)]
    patches: Patches,
    #[serde(default)]
    registry: Vec<Evidence>,
}

impl Merge {
    pub(super) fn apply(
        self,
        base: locksmith::MergeInput<'_>,
        ours: locksmith::MergeInput<'_>,
        theirs: locksmith::MergeInput<'_>,
    ) -> Result<(Lockfile, Option<u64>)> {
        let root = self.manifests.get(".");
        let target = locksmith::MergeTarget::parse(&self.target)?;
        let (branches, config, merge) = target.workspace_configurations(
            root,
            [base, ours, theirs],
            self.configurations.each_ref(),
            &self.configuration,
        )?;
        for (input, branch) in [base, ours, theirs].into_iter().zip(&branches) {
            if let locksmith::MergeInput::Parsed(lock) = input
                && let Some(version) = &branch.pnpm_version
            {
                lock.check_source_catalogs(version)?;
            }
        }
        let pnpm_major = config.pnpm_version.as_ref().map(|v| v.major());
        let registry = registry(self.registry, false)?;
        let lock = merge.merge(&locksmith::MergeContext {
            target,
            manifests: &self.manifests,
            configurations: branches.each_ref(),
            configuration: &config,
            patches: &self.patches,
            registry: registry.as_ref(),
        })?;
        Ok((lock, pnpm_major))
    }
}

#[derive(Deserialize)]
pub(super) struct Change {
    importer: String,
    before: Option<Value>,
    after: Option<Value>,
}
pub(super) type Changes = Vec<Change>;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Converge {
    #[serde(default)]
    strategy: locksmith::ConvergeStrategy,
    #[serde(default)]
    keep_installed: Vec<InstalledEdge>,
    baseline_configuration: Option<Value>,
    configuration: Option<Value>,
    #[serde(default)]
    patches: Patches,
    #[serde(default)]
    registry: Vec<Evidence>,
    #[serde(default)]
    no_orphans: bool,
    #[serde(default)]
    pub(super) canonical: bool,
}

#[derive(Deserialize)]
struct InstalledEdge {
    importer: String,
    name: String,
}

impl Converge {
    pub(super) fn apply(
        self,
        [baseline, candidate]: [Input; 2],
        changes: &[Change],
        explain: bool,
    ) -> Result<(String, Option<locksmith::ConvergeReport>)> {
        let root = changes.iter().find(|c| c.importer == ".");
        let [baseline_version, candidate_version] =
            [baseline.merge_input(), candidate.merge_input()]
                .map(locksmith::MergeInput::recorded_pnpm_version);
        // Only recorded pins identify a bootstrap migration. A handle's
        // explicit runner takes precedence over its pin when inferring settings.
        let migration = baseline_version != candidate_version;
        let baseline_version = baseline.runner_hint(baseline_version);
        let candidate_version = candidate.runner_hint(candidate_version);
        let empty = json!({});
        let final_settings = self.configuration.as_ref().or(migration.then_some(&empty));
        let baseline_settings = self.baseline_configuration.or_else(|| {
            final_settings.filter(|_| migration).map(|raw| {
                let mut raw = raw.clone();
                if let Some(settings) = raw.as_object_mut() {
                    settings.remove("packageManager");
                }
                raw
            })
        });
        let before = baseline_settings
            .as_ref()
            .map(|raw| {
                WorkspaceConfig::from_pnpm_context(
                    raw,
                    root.and_then(|c| c.before.as_ref()),
                    baseline_version.clone(),
                )
            })
            .transpose()?;
        let after = final_settings
            .map(|raw| {
                WorkspaceConfig::from_pnpm_context(
                    raw,
                    root.and_then(|c| c.after.as_ref()),
                    candidate_version.clone(),
                )
            })
            .transpose()?;
        // Compact patch selectors need the effective runner before decoding.
        // Without workspace settings, a manifest may still name the runner.
        let runner = |config: Option<&WorkspaceConfig>, hint| match config {
            Some(config) => config.pnpm_version.clone(),
            None => WorkspaceConfig::project_pnpm_version(root?.after.as_ref()?, hint),
        };
        let prior = runner(before.as_ref().or(after.as_ref()), baseline_version);
        let selected = runner(after.as_ref(), candidate_version);
        let baseline = match (baseline, prior.as_ref()) {
            (input, Some(version)) if before.is_none() => match input {
                Input::Yaml(text) => Lockfile::parse_convergence_baseline(text, version)?,
                Input::Parsed(lock, _) => lock.with_baseline_pnpm_version(version)?,
            },
            (input, version) => input.parse(version)?,
        };
        let candidate = candidate.parse(selected.as_ref())?;
        let registry = registry(self.registry, false)?;
        let changes: Vec<_> = changes
            .iter()
            .map(|c| locksmith::ManifestChange {
                importer: &c.importer,
                before: c.before.as_ref(),
                after: c.after.as_ref(),
            })
            .collect();
        let pnpm_major = selected.map(|v| v.major());
        let mut request = locksmith::Convergence::new(
            &baseline,
            &candidate,
            &changes,
            locksmith::ConvergeOptions {
                baseline_configuration: before.as_ref(),
                configuration: after.as_ref(),
                patches: Some(&self.patches),
                registry: registry.as_ref(),
                no_orphans: self.no_orphans,
                ..Default::default()
            },
        )
        .strategy(self.strategy);
        for edge in self.keep_installed {
            request = request.keep_installed(edge.importer, edge.name);
        }
        let (lock, report) = if explain {
            let plan = request.plan()?;
            (plan.lockfile, Some(plan.report))
        } else {
            (request.resolve()?, None)
        };
        let yaml = lock.to_yaml(locksmith::FormatOptions {
            canonical: self.canonical,
            pnpm_major,
        })?;
        Ok((yaml, report))
    }
}

#[derive(Deserialize)]
struct Parent {
    yaml: String,
    configuration: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Repair {
    manifests: Manifests,
    configuration: Value,
    #[serde(default)]
    parents: Vec<Parent>,
    #[serde(default)]
    registry: Vec<Evidence>,
    #[serde(default)]
    patches: Patches,
    #[serde(default)]
    no_orphans: bool,
    #[serde(default)]
    effective_manifests: bool,
    #[serde(default)]
    effective_registry_manifests: bool,
    #[serde(default)]
    rootless: bool,
    #[serde(default)]
    pub(super) canonical: bool,
}

impl Repair {
    pub(super) fn apply(self, yaml: &str) -> Result<(Lockfile, Option<u64>)> {
        let root = self.manifests.get(".");
        let parents = self
            .parents
            .into_iter()
            .map(|p| {
                let config = WorkspaceConfig::from_pnpm_source(
                    &p.configuration,
                    root,
                    locksmith::RepairInput::recorded_pnpm_version(&p.yaml),
                )?;
                let lock = Lockfile::parse_for_pnpm(p.yaml, config.pnpm_version.as_ref())?;
                Ok((lock, config))
            })
            .collect::<Result<Vec<_>>>()?;
        let parents: Vec<_> = parents.iter().map(|(lock, cfg)| (lock, cfg)).collect();
        let registry = registry(self.registry, self.effective_registry_manifests)?;
        let configuration = WorkspaceConfig::from_pnpm_context(
            &self.configuration,
            root,
            locksmith::RepairInput::recorded_pnpm_version(yaml),
        )?;
        let pnpm_major = configuration.pnpm_version.as_ref().map(|v| v.major());
        let ctx = locksmith::RepairContext {
            manifests: &self.manifests,
            configuration: &configuration,
            patches: &self.patches,
            parents: &parents,
            registry: registry.as_ref(),
            no_orphans: self.no_orphans,
        };
        let input =
            locksmith::RepairInput::parse_for_pnpm(yaml, configuration.pnpm_version.as_ref())?;
        let input = if self.rootless {
            input.allow_rootless()
        } else {
            input
        };
        let lock = if self.effective_manifests {
            input.apply_effective(&ctx)?
        } else {
            input.apply(&ctx)?
        };
        Ok((lock, pnpm_major))
    }
}

#[derive(Deserialize)]
pub(super) struct PeerOptions {
    configuration: Option<Value>,
    manifests: Option<Manifests>,
}

impl PeerOptions {
    pub(super) fn configuration(
        &self,
        version: impl FnOnce() -> Option<locksmith::Version>,
    ) -> Result<WorkspaceConfig> {
        let empty = json!({});
        let raw = self.configuration.as_ref().unwrap_or(&empty);
        let recorded = if raw.get("packageManager").is_some() {
            None
        } else {
            version()
        };
        WorkspaceConfig::from_pnpm_context(
            raw,
            self.manifests.as_ref().and_then(|ms| ms.get(".")),
            recorded,
        )
    }

    pub(super) fn peers(self, lock: Lockfile, rules: PeerRules) -> Result<Vec<Value>> {
        lock.validate(locksmith::ValidateOptions::default())?;
        Ok(diagnostic::peers(locksmith::inspect_peers(
            &lock,
            &rules,
            self.manifests.as_ref(),
        )))
    }

    pub(super) fn report(
        self,
        lock: Lockfile,
        rules: PeerRules,
    ) -> Result<BTreeMap<String, Value>> {
        let report = locksmith::inspect(&lock, &rules, self.manifests.as_ref())?;
        let Value::Object(report) = json!(report) else {
            unreachable!("inspection serializes as an object")
        };
        Ok(report.into_iter().collect())
    }
}
