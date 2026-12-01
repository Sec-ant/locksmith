//! Metadata transport and registry selection. Constructed only after a local miss.
use std::{
    collections::BTreeMap,
    env, fs,
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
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

use base64::{Engine as _, engine::general_purpose::STANDARD};
use jiff::Timestamp;
use locksmith::{RegistryMetadata, RegistryRequest};
use serde::Deserialize;
use serde_json::{Value, value::RawValue};
use ureq::{Agent, http::Uri};

use crate::{Result, ui::Ui};
mod selection;
mod settings;
use settings::{apply_auth, copy_settings, env_config, project_rc};

#[derive(Clone, Copy)]
pub enum ProjectRc<'a> {
    Working,
    Revision {
        tree: &'a str,
        path: &'a str,
    },
    Git {
        settings: Option<&'a str>,
        credentials: Option<&'a str>,
    },
}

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
    now: i64,
}

type Routes = BTreeMap<String, (String, bool)>;

struct RegistrySettings {
    rc: BTreeMap<String, String>,
    config: Value,
    routes: std::result::Result<Routes, String>,
    global_auth_routes: BTreeMap<String, String>,
    env_auth_routes: BTreeMap<String, String>,
    env_registry: Option<String>,
}

/// Resolve only the registry routes needed to verify explicitly declared bootstrap tarballs.
pub fn bootstrap_registries(
    workspace: &Value,
    lock: Option<locksmith::MergeInput<'_>>,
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

pub fn working_rc() -> Result<Option<String>> {
    read(Path::new(".npmrc"))
}

fn read(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display()).into()),
    }
}

fn extend(rc: &mut BTreeMap<String, String>, text: &str, accept: impl Fn(&str) -> bool) {
    for line in text
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with([';', '#']))
    {
        if let Some((key, value)) = line.split_once('=') {
            let key = key.trim();
            if accept(key) {
                let normalized = if credential(key) {
                    normalize_credential_key(key)
                } else {
                    key.to_owned()
                };
                rc.insert(
                    normalized,
                    value.trim().trim_matches(['"', '\'']).to_owned(),
                );
            }
        }
    }
}

fn credential(k: &str) -> bool {
    k.starts_with("//")
        && k.rsplit_once(':')
            .is_some_and(|(_, k)| matches!(k, "_authToken" | "_auth" | "_password" | "username"))
}

fn normalize_authority(
    authority: &ureq::http::uri::Authority,
    default_port: Option<u16>,
) -> String {
    let host = authority.host().to_ascii_lowercase();
    match authority.port_u16() {
        Some(port) if default_port != Some(port) => format!("{host}:{port}"),
        _ => host,
    }
}

pub(super) fn normalize_registry_root(url: &str) -> Result<String> {
    let uri: Uri = url.parse().map_err(|_| "invalid registry URL in _auth")?;
    let authority = uri.authority().ok_or("invalid registry URL in _auth")?;
    let default_port = match uri.scheme_str() {
        Some("https") => Some(443),
        Some("http") => Some(80),
        _ => return Err("invalid registry URL in _auth".into()),
    };
    let host = normalize_authority(authority, default_port);
    let path = uri.path().trim_end_matches('/');
    Ok(format!("//{host}{path}/"))
}

fn normalize_credential_key(key: &str) -> String {
    let Some(rest) = key.strip_prefix("//") else {
        return key.to_owned();
    };
    let Some((before_field, field)) = rest.rsplit_once(':') else {
        return key.to_owned();
    };
    let (target, suffix) = match before_field.rsplit_once(':') {
        Some((prefix, org)) if org.starts_with('@') && !org.contains('/') => {
            (prefix, format!(":{org}:{field}"))
        }
        _ => (before_field, format!(":{field}")),
    };
    let (authority_str, path) = target
        .find('/')
        .map_or((target, ""), |i| (&target[..i], &target[i..]));
    let Ok(authority) = authority_str.parse::<ureq::http::uri::Authority>() else {
        return key.to_owned();
    };
    format!("//{}{path}{suffix}", normalize_authority(&authority, None))
}

fn expand_env(value: &str) -> Result<String> {
    let mut rest = value;
    let mut out = String::new();
    while let Some((prefix, next)) = rest.split_once("${") {
        let (name, suffix) = next
            .split_once('}')
            .ok_or("invalid registry environment placeholder")?;
        out.push_str(prefix);
        out.push_str(
            &env::var(name).map_err(|_| format!("missing registry environment variable {name}"))?,
        );
        rest = suffix;
    }
    out.push_str(rest);
    Ok(out)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Lookup {
    Merge,
    Converge,
}

pub fn resolve(
    purpose: Lookup,
    hooks: &crate::hooks::Hooks,
    network: Option<ProjectRc<'_>>,
    config: &Value,
    pnpm_major: Option<u64>,
    ui: &Ui,
    mut solve: impl FnMut(
        Option<&RegistryMetadata>,
    )
        -> std::result::Result<locksmith::Lockfile, Vec<locksmith::LockfileError>>,
) -> Result<locksmith::Lockfile> {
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
            Ok(lock) => break Ok(lock),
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
                                pnpm_major,
                                project,
                                hooks.reads_packages(),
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
                        ui.progress(format!("Fetching registry metadata: {}...", request.name()));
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
                                "keeping installed dependency pins for {name}@{version}: {reason}"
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

impl RegistrySettings {
    fn load(workspace: &Value, project: ProjectRc<'_>) -> Result<Self> {
        let mut rc = BTreeMap::new();
        let home = env::var_os("HOME").map(PathBuf::from);
        let user = env::var_os("PNPM_CONFIG_NPMRC_AUTH_FILE")
            .or_else(|| env::var_os("pnpm_config_npmrc_auth_file"))
            .or_else(|| env::var_os("npm_config_userconfig"))
            .or_else(|| env::var_os("NPM_CONFIG_USERCONFIG"))
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|p| p.join(".npmrc")));
        let cfg_home = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| {
                home.as_ref().map(|p| {
                    p.join(if cfg!(target_os = "macos") {
                        "Library/Preferences"
                    } else {
                        ".config"
                    })
                })
            });
        let mut config = serde_json::json!({});
        let mut global_auth_routes = BTreeMap::new();
        let dir = cfg_home.map(|dir| dir.join("pnpm"));
        if let Some(dir) = &dir
            && let Some(text) = read(&dir.join("rc"))?
        {
            extend(&mut rc, &text, |_| true);
        }
        if let Some(user) = user
            && let Some(text) = read(&user)?
        {
            extend(&mut rc, &text, |_| true);
        }
        if let Some(dir) = dir {
            if let Some(text) = read(&dir.join("auth.ini"))? {
                extend(&mut rc, &text, credential);
            }
            if let Some(text) = read(&dir.join("config.yaml"))? {
                let global: Option<Value> = serde_saphyr::from_str(&text)?;
                if let Some(global) = global {
                    copy_settings(&mut config, &global);
                    if let Some(auth) = global.get("_auth") {
                        global_auth_routes = apply_auth(&mut rc, auth)?;
                    }
                }
            }
        }
        copy_settings(&mut config, workspace);
        let local;
        let revision;
        let (settings, credentials) = match project {
            ProjectRc::Working => {
                local = working_rc()?;
                (local.as_deref(), None)
            }
            ProjectRc::Git {
                settings,
                credentials,
            } => (settings, credentials),
            ProjectRc::Revision { tree, path } => {
                let mut blobs = crate::git::Blobs::open(&[".npmrc"], &[])?;
                revision = (blobs.read(tree, path)?, blobs.read("HEAD", path)?);
                (revision.0.as_deref(), revision.1.as_deref())
            }
        };
        if let Some(text) = credentials {
            for line in text.lines().filter(|line| {
                line.split_once('=')
                    .is_some_and(|(key, _)| credential(key.trim()))
            }) {
                project_rc(&mut rc, line, true);
            }
        }
        if let Some(text) = settings {
            project_rc(&mut rc, text, matches!(project, ProjectRc::Working));
        }
        let env_auth_routes = match env_config("pnpm", "_auth") {
            Some(text) => apply_auth(&mut rc, &serde_json::from_str(&text)?)?,
            None => BTreeMap::new(),
        };
        Ok(Self {
            routes: Self::routes(&config).map_err(|error| error.to_string()),
            rc,
            config,
            global_auth_routes,
            env_auth_routes,
            env_registry: env_config("pnpm", "registry").or_else(|| env_config("npm", "registry")),
        })
    }

    fn routes(config: &Value) -> Result<Routes> {
        let mut routes = BTreeMap::new();
        if let Some(registries) = config.get("registries") {
            for (key, entry) in registries
                .as_object()
                .ok_or("registries must be a mapping")?
            {
                if let Some(url) = entry.as_str() {
                    routes.insert(key.to_owned(), (url.to_owned(), false));
                } else {
                    let scopes = entry
                        .get("scopes")
                        .map(|v| v.as_array().ok_or("registry scopes must be a list"))
                        .transpose()?;
                    for route in scopes.into_iter().flatten() {
                        let route = route.as_str().ok_or("invalid registry scope")?;
                        let route = if route == "@" { "default" } else { route };
                        if routes
                            .insert(
                                route.to_owned(),
                                (key.to_owned(), entry.get("prefix").is_some()),
                            )
                            .is_some()
                        {
                            return Err(
                                format!("multiple registries configured for {route}").into()
                            );
                        }
                    }
                }
            }
        }
        Ok(routes)
    }

    fn registry(&self, name: &str) -> Result<String> {
        let scope = name.split_once('/').map(|(scope, _)| scope);
        let routes = self.routes.as_ref().map_err(String::as_str)?;
        let route = |key| {
            routes
                .get(key)
                .map(|(url, qualified)| (url.as_str(), *qualified))
        };
        let scoped = scope.and_then(|scope| {
            route(scope).or_else(|| {
                self.rc
                    .get(&format!("{scope}:registry"))
                    .map(|url| (url.as_str(), false))
            })
        });
        let environment_route = scope
            .and_then(|scope| self.env_auth_routes.get(scope))
            .or_else(|| self.env_auth_routes.get("default"));
        let (base, qualified) = environment_route
            .map(|v| (v.as_str(), false))
            .or(scoped)
            .or_else(|| {
                scope
                    .and_then(|s| self.global_auth_routes.get(s))
                    .map(|v| (v.as_str(), false))
            })
            .or_else(|| self.env_registry.as_deref().map(|v| (v, false)))
            .or_else(|| route("default"))
            .or_else(|| self.config["registry"].as_str().map(|v| (v, false)))
            .or_else(|| self.rc.get("registry").map(|v| (v.as_str(), false)))
            .or_else(|| {
                self.global_auth_routes
                    .get("default")
                    .map(|v| (v.as_str(), false))
            })
            .unwrap_or(("https://registry.npmjs.org/", false));
        if qualified {
            return Err(format!("registry-qualified lock identity required for {name}").into());
        }
        let uri: Uri = base.parse().map_err(|_| "invalid registry URL")?;
        if !matches!(uri.scheme_str(), Some("https" | "http"))
            || uri.authority().is_none_or(|a| a.as_str().contains('@'))
            || uri.query().is_some()
            || base.contains(['#', '$'])
        {
            return Err("expected an HTTP(S) registry URL without credentials, placeholders, query or fragment".into());
        }
        Ok(format!("{}/", base.trim_end_matches('/')))
    }

    fn auth(&self, url: &str, name: &str) -> Result<Option<String>> {
        let uri: Uri = url.parse()?;
        let authority = uri.authority().ok_or("missing registry host")?;
        let host = authority.host().to_ascii_lowercase();
        let is_loopback = host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback());
        if uri.scheme_str() != Some("https") && !is_loopback {
            // Never leak scheme-less //host/ credentials over plaintext HTTP to non-loopback hosts.
            return Ok(None);
        }
        let default_port = match uri.scheme_str() {
            Some("https") => Some(443),
            Some("http") => Some(80),
            _ => None,
        };
        let mut authorities = vec![normalize_authority(authority, default_port)];
        if let Some(def) = default_port
            && authority.port_u16().is_none_or(|port| port == def)
        {
            authorities.push(format!("{host}:{def}"));
        }
        let mut path = uri.path().to_owned();
        while let Some(end) = path.rfind('/') {
            path.truncate(end + 1);
            let path_no_slash = path.trim_end_matches('/');
            let field = |key| {
                authorities.iter().find_map(|auth| {
                    let scope = format!("//{auth}{path}");
                    let scope_no_slash = format!("//{auth}{path_no_slash}");
                    name.split_once('/')
                        .and_then(|(org, _)| {
                            self.rc
                                .get(&format!("{scope}:{org}:{key}"))
                                .or_else(|| self.rc.get(&format!("{scope_no_slash}:{org}:{key}")))
                        })
                        .or_else(|| self.rc.get(&format!("{scope}:{key}")))
                        .or_else(|| self.rc.get(&format!("{scope_no_slash}:{key}")))
                })
            };
            if let Some(token) = field("_authToken") {
                return Ok(Some(format!("Bearer {}", expand_env(token)?)));
            }
            if let Some(value) = field("_auth") {
                return Ok(Some(format!("Basic {}", expand_env(value)?)));
            }
            if let (Some(user), Some(pass)) = (field("username"), field("_password")) {
                let mut bytes = expand_env(user)?.into_bytes();
                bytes.push(b':');
                bytes.extend(STANDARD.decode(expand_env(pass)?)?);
                return Ok(Some(format!("Basic {}", STANDARD.encode(bytes))));
            }
            path.pop();
        }
        Ok(None)
    }
}
fn apply_registry_config(
    config: &mut Value,
    rc: &BTreeMap<String, String>,
    pnpm_major: Option<u64>,
    environment: impl Fn(&str) -> Option<String>,
) -> Result<u64> {
    for (key, field) in [
        ("minimum_release_age", "minimumReleaseAge"),
        ("minimum_release_age_strict", "minimumReleaseAgeStrict"),
        ("minimum_release_age_exclude", "minimumReleaseAgeExclude"),
        (
            "minimum_release_age_ignore_missing_time",
            "minimumReleaseAgeIgnoreMissingTime",
        ),
        ("resolution_mode", "resolutionMode"),
        ("trust_policy", "trustPolicy"),
        ("trust_policy_exclude", "trustPolicyExclude"),
        ("lockfile_include_tarball_url", "lockfileIncludeTarballUrl"),
    ] {
        let value = environment(key);
        let legacy = key.replace('_', "-");
        if let Some(v) = value.as_deref().or_else(|| {
            config
                .get(field)
                .is_none()
                .then(|| rc.get(&legacy).map(String::as_str))
                .flatten()
        }) {
            let parsed = serde_json::from_str::<Value>(v);
            config[field] = if matches!(field, "minimumReleaseAgeExclude" | "trustPolicyExclude") {
                parsed.ok().filter(Value::is_array).unwrap_or_else(|| {
                    Value::Array(
                        v.split(',')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(Value::from)
                            .collect(),
                    )
                })
            } else {
                parsed.unwrap_or_else(|_| Value::from(v))
            };
        }
    }
    match config.get("minimumReleaseAge") {
        Some(v) => Ok(v
            .as_u64()
            .ok_or("minimumReleaseAge must be a nonnegative number of minutes")?),
        None => Ok(if pnpm_major.is_some_and(|v| v >= 11) {
            1440
        } else {
            0
        }),
    }
}

impl Registry {
    fn new(
        workspace: &Value,
        pnpm_major: Option<u64>,
        project: ProjectRc<'_>,
        reads_packages: bool,
    ) -> Result<Self> {
        let mut settings = RegistrySettings::load(workspace, project)?;
        let min_age =
            apply_registry_config(&mut settings.config, &settings.rc, pnpm_major, |key| {
                env_config("pnpm", key).or_else(|| env_config("npm", key))
            })?;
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
            now: Timestamp::now().as_second(),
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
            let workers: Vec<_> = (0..requests.len().min(4))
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
                                    ui.verbose(format!(
                                        "fetching registry metadata for {name} from {base}"
                                    ));
                                    client
                                        .fetch_package_once(&agent, name, &base)
                                        .map(|packument| (base, packument))
                                }
                                Err(err) => Err(FetchError::Permanent(err.to_string())),
                            };
                            let finished = done.fetch_add(1, Ordering::Relaxed) + 1;
                            ui.progress(format!(
                                "Fetching registry metadata ({finished}/{total}): {name}"
                            ));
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
            RegistryRequest::Version { selector, .. } => self.select(doc, selector, direct)?,
            _ => return Err(format!("unsupported registry request: {req}").into()),
        };
        let raw = doc
            .versions
            .get(selected)
            .ok_or_else(|| format!("registry has no release {name}@{selected}"))?;
        let manifest = if hooks.active() {
            let key = (name.to_owned(), selected.to_owned());
            match effective.entry(key) {
                std::collections::btree_map::Entry::Occupied(e) => e.get().clone(),
                std::collections::btree_map::Entry::Vacant(e) => e
                    .insert(hooks.publication(serde_json::from_str(raw.get())?)?)
                    .clone(),
            }
        } else {
            serde_json::from_str(raw.get())?
        };
        let include_tarball = self.settings.config["lockfileIncludeTarballUrl"]
            .as_bool()
            .unwrap_or(false);
        if self.settings.config["resolutionMode"] == "lowest-direct" {
            data.insert_for_dependency(req, manifest, base, include_tarball, direct)?;
        } else {
            data.insert(req, manifest, base, include_tarball)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn project_rc_accepts_exclusion_and_missing_time_keys_and_parses_plain_lists() {
        let mut rc = BTreeMap::new();
        let text = "\
minimum-release-age=60
minimum-release-age-exclude=pkg-a, @org/pkg-b
minimum-release-age-ignore-missing-time=true
trust-policy=no-downgrade
trust-policy-exclude=123
";
        project_rc(&mut rc, text, false);
        assert_eq!(rc["minimum-release-age"], "60");
        assert_eq!(rc["minimum-release-age-exclude"], "pkg-a, @org/pkg-b");
        assert_eq!(rc["minimum-release-age-ignore-missing-time"], "true");
        assert_eq!(rc["trust-policy-exclude"], "123");

        let mut config = serde_json::json!({});
        let min_age = apply_registry_config(&mut config, &rc, Some(12), |_| None).unwrap();
        assert_eq!(min_age, 60);
        assert_eq!(
            config["minimumReleaseAgeExclude"],
            json!(["pkg-a", "@org/pkg-b"])
        );
        assert_eq!(config["minimumReleaseAgeIgnoreMissingTime"], json!(true));
        assert_eq!(config["trustPolicyExclude"], json!(["123"]));
        let mut config = json!({});
        apply_registry_config(&mut config, &rc, Some(12), |key| {
            (key == "trust_policy_exclude").then(|| r#"["123"]"#.into())
        })
        .unwrap();
        assert_eq!(config["trustPolicyExclude"], json!(["123"]));
    }
}
