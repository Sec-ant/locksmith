//! Metadata transport and registry selection. Constructed only after a local miss.
use std::{
    collections::BTreeMap,
    env, fs,
    io::{ErrorKind, Read},
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::Duration,
};

const MAX_PACKUMENT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_TRANSIENT_RETRIES: usize = 3;
const MAX_RETRY_AFTER_SECS: u64 = 5;

enum FetchError {
    Permanent(String),
    Transient {
        message: String,
        retry_after: Option<Duration>,
    },
}

use locksmith::{RegistryMetadata, RegistryRequest};
use serde::Deserialize;
use serde_json::{Value, value::RawValue};
use ureq::Agent;

use crate::{status::Result, ui::Ui};
mod selection;
mod settings;
pub(super) use settings::{ProjectRc, same_default_registry, working_rc};
use settings::{RegistrySettings, apply_registry_config, env_config};

#[derive(Deserialize)]
struct Packument {
    name: String,
    versions: BTreeMap<String, Box<RawValue>>,
    #[serde(rename = "dist-tags", default)]
    tags: BTreeMap<String, String>,
    #[serde(default)]
    time: BTreeMap<String, Value>,
}

struct Registry {
    agent: Agent,
    settings: RegistrySettings,
    packages: BTreeMap<String, std::result::Result<(String, Packument), String>>,
    age_exclusions: selection::Exclusions,
    trust_exclusions: selection::Exclusions,
    full_metadata: bool,
    min_age: u64,
    now: jiff::Timestamp,
    pnpm_version: Option<node_semver::Version>,
}

/// Resolve only the registry routes needed to verify explicitly declared bootstrap tarballs.
pub fn bootstrap_registries(
    workspace: &Value,
    lock: Option<locksmith::MergeInput<'_>>,
    pnpm_version: Option<&node_semver::Version>,
    read_project_rc: impl FnOnce() -> Result<Option<String>>,
) -> Result<BTreeMap<String, String>> {
    let mut routes = BTreeMap::new();
    let Some(deps) = workspace["configDependencies"].as_object() else {
        return Ok(routes);
    };
    if !deps.values().any(|dep| dep.get("tarball").is_some()) {
        return Ok(routes);
    }
    let Some(lock) = lock else {
        return Ok(routes);
    };
    let names = lock.implicit_config_tarballs(deps);
    if !names.is_empty() {
        let rc = read_project_rc()?;
        let settings = RegistrySettings::load(
            workspace,
            ProjectRc::Git {
                settings: rc.as_deref(),
                credentials: None,
            },
            pnpm_version,
        )?;
        for name in names {
            let scope = name.split_once('/').map_or("default", |(scope, _)| scope);
            if !routes.contains_key(scope) {
                routes.insert(scope.to_owned(), settings.registry(name)?);
            }
        }
    }
    Ok(routes)
}

#[derive(Clone, Copy)]
pub enum Network<'a> {
    Project(ProjectRc<'a>),
    Effective(ProjectRc<'a>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Lookup {
    Required,
    Converge,
}

pub fn resolve<T>(
    purpose: Lookup,
    hooks: &crate::hooks::Hooks,
    network: Option<Network<'_>>,
    config: &Value,
    pnpm_version: Option<&node_semver::Version>,
    ui: &Ui,
    mut solve: impl FnMut(
        Option<&RegistryMetadata>,
    ) -> std::result::Result<T, Vec<locksmith::LockfileError>>,
) -> Result<T> {
    let Some(project) = network else {
        return Ok(
            solve(None).map_err(|errors| errors.into_iter().next().expect("resolution error"))?
        );
    };
    let mut data = if hooks.active() {
        RegistryMetadata::for_pnpmfile()
    } else {
        RegistryMetadata::default()
    };
    let mut registry = None;
    let mut effective = BTreeMap::new();
    let mut attempts = BTreeMap::new();
    let outcome = loop {
        let errors = match solve(Some(&data)) {
            Ok(value) => break Ok(value),
            Err(errors) => errors,
        };
        let mut progress = false;
        let mut unresolved = None;
        let mut errors = errors.into_iter();
        let mut prefetched = false;
        let mut fatal = None;
        while let Some(mut error) = errors.next() {
            let locksmith::LockfileError::ResolutionRequired {
                request: Some(ref request),
                ref path,
                ref mut message,
            } = error
            else {
                fatal = Some(error);
                break;
            };
            let direct = matches!(
                path.first().map(String::as_str),
                Some("importers" | "catalogs")
            );
            let failure = attempts
                .entry((request.as_ref().clone(), direct))
                .or_insert_with(|| {
                    let fetched = (|| -> Result<()> {
                        let client = match &mut registry {
                            Some(client) => client,
                            None => registry.insert(Registry::new(
                                config,
                                pnpm_version,
                                project,
                                hooks.reads_packages(),
                                ui,
                            )?),
                        };
                        if !prefetched {
                            let remaining =
                                errors.as_slice().iter().map_while(|error| match error {
                                    locksmith::LockfileError::ResolutionRequired {
                                        request: Some(request),
                                        ..
                                    } => Some(request.name()),
                                    _ => None,
                                });
                            client.prefetch(std::iter::once(request.name()).chain(remaining), ui);
                            prefetched = true;
                        }
                        if !client.packages.contains_key(request.name()) {
                            ui.progress(format!(
                                "Fetching registry metadata: {}...",
                                request.name()
                            ));
                        }
                        client.satisfy(request, &mut data, direct, ui, hooks, &mut effective)
                    })();
                    if let Err(reason) = fetched {
                        if purpose == Lookup::Converge
                            && !reason.is::<crate::hooks::PublicationError>()
                            && let RegistryRequest::Manifest { name, version } = request.as_ref()
                        {
                            data.skip_manifest(name, version);
                            ui.clear_progress();
                            ui.warning(format!(
                                "publication manifest unavailable for {name}@{version}: {reason}"
                            ));
                        } else {
                            return Some(reason.to_string());
                        }
                    }
                    progress = true;
                    None
                });
            if let Some(reason) = failure {
                message.clone_from(reason);
            }
            unresolved.get_or_insert(error);
        }
        if let Some(error) = fatal {
            break Err(error.into());
        }
        if !progress {
            break Err(unresolved.expect("resolution error").into());
        }
    };
    ui.clear_progress();
    outcome
}

impl Registry {
    fn runner_semantics(&self) -> locksmith::RunnerSemantics<'_> {
        locksmith::RunnerSemantics::for_version(self.pnpm_version.as_ref())
    }

    fn new(
        workspace: &Value,
        pnpm_version: Option<&node_semver::Version>,
        network: Network<'_>,
        reads_packages: bool,
        ui: &Ui,
    ) -> Result<Self> {
        let project = match network {
            Network::Project(rc) | Network::Effective(rc) => rc,
        };
        let mut settings = RegistrySettings::load(workspace, project, pnpm_version)?;
        if pnpm_version.is_none() && matches!(network, Network::Project(_)) {
            settings.check_unversioned_registry(workspace);
        }
        let min_age =
            apply_registry_config(&mut settings.config, &settings.rc, pnpm_version, |key| {
                env_config("pnpm", key).or_else(|| env_config("npm", key))
            })?;
        let now = settings::reference_timestamp(
            &settings.config,
            pnpm_version,
            env_config("pnpm", "reference_time").as_deref(),
            |message| ui.warning(message),
        )?;
        let rc = &settings.rc;
        let mut builder = Agent::config_builder()
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_global(Some(Duration::from_secs(30)));
        if let Some(path) = env::var_os("PNPM_CONFIG_CAFILE")
            .or_else(|| env::var_os("pnpm_config_cafile"))
            .or_else(|| env::var_os("NPM_CONFIG_CAFILE"))
            .or_else(|| env::var_os("npm_config_cafile"))
            .or_else(|| rc.get("cafile").map(Into::into))
        {
            let bytes = fs::read(path)?;
            let mut certs = Vec::new();
            for item in ureq::tls::parse_pem(&bytes) {
                if let ureq::tls::PemItem::Certificate(cert) = item? {
                    certs.push(cert);
                }
            }
            if certs.is_empty() {
                return Err("registry cafile contains no certificates".into());
            }
            builder = builder.tls_config(
                ureq::tls::TlsConfig::builder()
                    .root_certs(ureq::tls::RootCerts::new_with_certs(&certs))
                    .build(),
            );
        }
        Ok(Self {
            agent: Agent::new_with_config(builder.build()),
            age_exclusions: selection::Exclusions::compile(
                &settings.config["minimumReleaseAgeExclude"],
            ),
            trust_exclusions: selection::Exclusions::compile(
                &settings.config["trustPolicyExclude"],
            ),
            settings,
            packages: BTreeMap::new(),
            full_metadata: reads_packages || min_age > 0,
            min_age,
            now,
            pnpm_version: pnpm_version.cloned(),
        })
    }

    fn package_base(&self, name: &str) -> Result<String> {
        if self
            .settings
            .config
            .get("pnprServer")
            .is_some_and(|value| !value.is_null() && value != false)
        {
            return Err("registry metadata lookup requires the configured pnprServer".into());
        }
        self.settings.registry(name)
    }

    fn fetch_package_once(
        &self,
        agent: &Agent,
        name: &str,
        base: &str,
    ) -> std::result::Result<Packument, FetchError> {
        let url = format!("{base}{}", name.replace('/', "%2f"));
        let mut request = agent.get(&url).header(
            "Accept",
            if self.full_metadata {
                "application/json"
            } else {
                "application/vnd.npm.install-v1+json, application/json"
            },
        );
        if let Some(auth) = self
            .settings
            .auth(&url, name)
            .map_err(|e| FetchError::Permanent(e.to_string()))?
        {
            request = request.header("Authorization", &auth);
        }
        let mut res = match request.call() {
            Ok(res) => res,
            Err(ureq::Error::Timeout(_)) => {
                return Err(FetchError::Transient {
                    message: format!("registry metadata for {name}: request timed out"),
                    retry_after: None,
                });
            }
            Err(error) => {
                return Err(FetchError::Permanent(format!(
                    "registry metadata for {name}: {error}"
                )));
            }
        };
        let status = res.status().as_u16();
        if status == 429 || matches!(status, 500 | 502 | 503 | 504) {
            let retry_after = res
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok())
                .map(|secs| Duration::from_secs(secs.min(MAX_RETRY_AFTER_SECS)));
            return Err(FetchError::Transient {
                message: format!("registry metadata for {name}: HTTP {status}"),
                retry_after,
            });
        }
        if !(200..300).contains(&status) {
            return Err(FetchError::Permanent(format!(
                "registry metadata for {name}: HTTP {status}"
            )));
        }
        let is_html_header = res
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/html"));
        let mut bytes = Vec::new();
        if let Err(e) = res
            .body_mut()
            .as_reader()
            .take(MAX_PACKUMENT_BYTES + 1)
            .read_to_end(&mut bytes)
        {
            let is_timeout = e.kind() == ErrorKind::TimedOut
                || e.get_ref()
                    .and_then(|inner| inner.downcast_ref::<ureq::Error>())
                    .is_some_and(|ue| matches!(ue, ureq::Error::Timeout(_)));
            if is_timeout {
                return Err(FetchError::Transient {
                    message: format!("registry metadata for {name}: response timed out"),
                    retry_after: None,
                });
            }
            return Err(FetchError::Permanent(format!(
                "registry metadata for {name}: {e}"
            )));
        }
        if bytes.len() as u64 > MAX_PACKUMENT_BYTES {
            return Err(FetchError::Permanent(format!(
                "registry metadata for {name}: response exceeds {MAX_PACKUMENT_BYTES} byte limit"
            )));
        }
        let trimmed = bytes
            .iter()
            .position(|b| !b.is_ascii_whitespace())
            .map_or(&[][..], |i| &bytes[i..]);
        if is_html_header || trimmed.starts_with(b"<") {
            return Err(FetchError::Permanent(format!(
                "registry metadata for {name}: received HTML instead of JSON (check registry URL or authentication)"
            )));
        }
        let doc: Packument = serde_json::from_slice(&bytes)
            .map_err(|e| FetchError::Permanent(format!("registry metadata for {name}: {e}")))?;
        if doc.name != name {
            return Err(FetchError::Permanent(format!(
                "registry returned a different package for {name}"
            )));
        }
        Ok(doc)
    }

    fn fetch_package_with_retries(
        &self,
        agent: &Agent,
        name: &str,
        base: &str,
    ) -> std::result::Result<Packument, FetchError> {
        for attempt in 0..=MAX_TRANSIENT_RETRIES {
            match self.fetch_package_once(agent, name, base) {
                Ok(doc) => return Ok(doc),
                Err(FetchError::Permanent(msg)) => return Err(FetchError::Permanent(msg)),
                Err(FetchError::Transient {
                    message,
                    retry_after,
                }) => {
                    if attempt == MAX_TRANSIENT_RETRIES {
                        return Err(FetchError::Transient {
                            message,
                            retry_after,
                        });
                    }
                    let delay = retry_after.unwrap_or_else(|| {
                        Duration::from_millis(50u64.saturating_mul(1u64 << attempt))
                    });
                    thread::sleep(delay);
                }
            }
        }
        unreachable!()
    }

    fn prefetch<'a>(&mut self, names: impl Iterator<Item = &'a str>, ui: &Ui) {
        let mut requests: Vec<_> = names
            .filter(|name| !self.packages.contains_key(*name))
            .collect();
        requests.sort_unstable();
        requests.dedup();
        if requests.len() <= 1 {
            return;
        }

        // Release idle connections before starting a batch. Each worker holds
        // only its current route's pool and drops it before switching routes or
        // exiting, so a registry serving one connection at a time can advance.
        let total = requests.len();
        let done = AtomicUsize::new(0);
        ui.verbose(format!(
            "prefetching registry metadata for {total} packages"
        ));
        ui.progress(format!("Fetching registry metadata (0/{total})..."));
        let config = self.agent.config().clone();
        self.agent = Agent::new_with_config(config.clone());
        let client = &*self;
        let next = AtomicUsize::new(0);
        let fetched = thread::scope(|scope| {
            let workers: Vec<_> = (0..requests.len().min(8))
                .map(|_| {
                    scope.spawn(|| {
                        let mut fetched = Vec::new();
                        let mut agent = Agent::new_with_config(config.clone());
                        let mut route = String::new();
                        while let Some(&name) = requests.get(next.fetch_add(1, Ordering::Relaxed)) {
                            let outcome = match client.package_base(name) {
                                Ok(base) => {
                                    if !route.is_empty() && route != base {
                                        agent = Agent::new_with_config(config.clone());
                                    }
                                    route.clone_from(&base);
                                    if ui.verbose && !ui.quiet {
                                        ui.verbose(format!(
                                            "fetching registry metadata for {name} from {base}"
                                        ));
                                    }
                                    client
                                        .fetch_package_once(&agent, name, &base)
                                        .map(|packument| (base, packument))
                                }
                                Err(err) => Err(FetchError::Permanent(err.to_string())),
                            };
                            let finished = done.fetch_add(1, Ordering::Relaxed) + 1;
                            if ui.stderr_supports_progress && !ui.quiet {
                                ui.progress(format!(
                                    "Fetching registry metadata ({finished}/{total}): {name}"
                                ));
                            }
                            // Never poison the cache on transient 429/5xx/timeout errors;
                            // let the serial path retry with backoff.
                            match outcome {
                                Ok(ok) => fetched.push((name.to_owned(), Ok(ok))),
                                Err(FetchError::Permanent(msg)) => {
                                    fetched.push((name.to_owned(), Err(msg)));
                                }
                                Err(FetchError::Transient { .. }) => {}
                            }
                        }
                        fetched
                    })
                })
                .collect();
            workers
                .into_iter()
                .flat_map(|worker| worker.join().unwrap_or_default())
                .collect::<Vec<_>>()
        });
        self.packages.extend(fetched);
    }

    fn satisfy(
        &mut self,
        req: &RegistryRequest,
        data: &mut RegistryMetadata,
        direct: bool,
        ui: &Ui,
        hooks: &crate::hooks::Hooks,
        effective: &mut BTreeMap<(String, String), Value>,
    ) -> Result<()> {
        let name = req.name();
        if !self.packages.contains_key(name) {
            let outcome = match self.package_base(name) {
                Ok(base) => {
                    ui.verbose(format!("fetching registry metadata for {name} from {base}"));
                    self.fetch_package_with_retries(&self.agent, name, &base)
                        .map(|packument| (base, packument))
                }
                Err(err) => Err(FetchError::Permanent(err.to_string())),
            };
            match outcome {
                Ok(ok) => {
                    self.packages.insert(name.to_owned(), Ok(ok));
                }
                Err(FetchError::Permanent(msg)) => {
                    self.packages.insert(name.to_owned(), Err(msg));
                }
                Err(FetchError::Transient { message, .. }) => {
                    return Err(message.into());
                }
            }
        }
        let (base, doc) = self.packages[name].as_ref().map_err(String::as_str)?;
        let selected = match req {
            RegistryRequest::Manifest { version, .. } => version.as_str(),
            RegistryRequest::Version { selector, .. } => self.select(doc, selector, direct, ui)?,
            _ => return Err(format!("unsupported registry request: {req}").into()),
        };
        let raw = doc
            .versions
            .get(selected)
            .ok_or_else(|| format!("registry has no release {name}@{selected}"))?;
        let mut original = None;
        let manifest = if hooks.active() {
            let key = (name.to_owned(), selected.to_owned());
            match effective.entry(key) {
                std::collections::btree_map::Entry::Occupied(e) => e.get().clone(),
                std::collections::btree_map::Entry::Vacant(e) => {
                    let raw = serde_json::from_str(raw.get())?;
                    let processed = hooks.publication(&raw)?;
                    original = Some(raw);
                    e.insert(processed).clone()
                }
            }
        } else {
            serde_json::from_str(raw.get())?
        };
        // Release-age and trust policy were evaluated for the selected key.
        if manifest["version"] != selected {
            return Err(format!("registry version mismatch for {name}@{selected}").into());
        }
        let include_tarball = self.settings.config["lockfileIncludeTarballUrl"]
            .as_bool()
            .unwrap_or(false);
        let direct = (self.settings.config["resolutionMode"] == "lowest-direct").then_some(direct);
        data.insert_with_runner(
            req,
            manifest,
            base,
            include_tarball,
            direct,
            self.runner_semantics(),
        )?;
        if let Some(original) = original {
            data.record_original(original)?;
        }
        Ok(())
    }
}
