//! Load registry routes, credentials and resolution policy from workspace, user and environment settings.
use std::{
    collections::BTreeMap,
    env, fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::Value;
use ureq::http::Uri;

use crate::status::Result;

#[derive(Clone, Copy)]
pub(crate) enum ProjectRc<'a> {
    Working(&'a Path),
    Revision {
        tree: &'a str,
        path: &'a str,
    },
    Git {
        settings: Option<&'a str>,
        credentials: Option<&'a str>,
    },
}

const DEFAULT_REGISTRY: &str = "https://registry.npmjs.org/";

type Routes = BTreeMap<String, (String, bool)>;

pub(super) struct RegistrySettings {
    pub(super) rc: BTreeMap<String, String>,
    pub(super) config: Value,
    routes: std::result::Result<Routes, String>,
    global_registry: Option<String>,
    global_auth_routes: BTreeMap<String, String>,
    env_auth_routes: BTreeMap<String, String>,
    env_registry: Option<String>,
    ambiguous_default: bool,
}

pub(crate) fn working_rc() -> Result<Option<String>> {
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

// Compare HTTP origins as the transport does while preserving case-sensitive paths.
fn registry_endpoint(url: &str) -> Option<Uri> {
    let mut parts = url.trim_end_matches('/').parse::<Uri>().ok()?.into_parts();
    let authority = parts.authority.as_ref()?;
    if !authority.as_str().contains('@')
        && matches!(
            (parts.scheme.as_ref()?.as_str(), authority.port_u16()),
            ("http", Some(80)) | ("https", Some(443))
        )
    {
        parts.authority = Some(authority.host().parse().ok()?);
    }
    Uri::from_parts(parts).ok()
}

fn same_registry_endpoint(left: &str, right: &str) -> bool {
    left.trim_end_matches('/') == right.trim_end_matches('/')
        || registry_endpoint(left)
            .zip(registry_endpoint(right))
            .is_some_and(|(a, b)| a == b)
}

/// Compare the unscoped routes selected by two runners with the same project rc.
pub(crate) fn same_default_registry(
    sources: [(&Value, Option<&node_semver::Version>); 2],
    rc: Option<&str>,
) -> Result<bool> {
    let [before, after] = sources.map(|(settings, version)| {
        RegistrySettings::load(
            settings,
            ProjectRc::Git {
                settings: rc,
                credentials: None,
            },
            version,
        )?
        .registry("pnpm")
    });
    Ok(same_registry_endpoint(&before?, &after?))
}

fn normalize_registry_root(url: &str) -> Result<String> {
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

pub(super) fn env_config(prefix: &str, key: &str) -> Option<String> {
    let name = format!("{prefix}_config_{key}");
    env::var(&name)
        .or_else(|_| env::var(name.to_ascii_uppercase()))
        .ok()
}

fn copy_settings(settings: &mut Value, from: &Value) {
    for key in [
        "registry",
        "registries",
        "minimumReleaseAge",
        "minimumReleaseAgeStrict",
        "minimumReleaseAgeExclude",
        "minimumReleaseAgeIgnoreMissingTime",
        "resolutionMode",
        "trustPolicy",
        "trustPolicyExclude",
        "lockfileIncludeTarballUrl",
        "pnprServer",
    ] {
        if let Some(value) = from.get(key) {
            if key == "registries"
                && let Some(current) = settings[key].as_object_mut()
                && let Some(extra) = value.as_object()
            {
                current.extend(extra.clone());
            } else {
                settings[key] = value.clone();
            }
        }
    }
}

fn project_rc(settings: &mut BTreeMap<String, String>, text: &str, credentials: bool) {
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        // A checked-in file may contain literal credentials. Only user-owned
        // config may interpolate a secret from the process environment.
        let supported = key == "registry"
            || key.ends_with(":registry")
            || matches!(
                key,
                "minimum-release-age"
                    | "minimum-release-age-strict"
                    | "minimum-release-age-exclude"
                    | "minimum-release-age-ignore-missing-time"
                    | "trust-policy"
                    | "trust-policy-exclude"
                    | "resolution-mode"
                    | "lockfile-include-tarball-url"
            );
        if supported || (credentials && credential(key) && !value.contains("${")) {
            extend(settings, line, |_| true);
        }
    }
}

fn apply_auth(rc: &mut BTreeMap<String, String>, auth: &Value) -> Result<BTreeMap<String, String>> {
    let mut routes = BTreeMap::new();
    for (url, scopes) in auth
        .as_object()
        .ok_or("_auth must map registries to scopes")?
    {
        let root = normalize_registry_root(url)?;
        for (scope, entry) in scopes
            .as_object()
            .ok_or("invalid registry scopes in _auth")?
        {
            let route = if scope == "@" { "default" } else { scope };
            if routes.insert(route.to_owned(), url.clone()).is_some() {
                return Err(format!("multiple registry auth routes for {scope}").into());
            }
            if let Some(token) = entry["authToken"].as_str() {
                let key = if scope == "@" {
                    format!("{root}:_authToken")
                } else {
                    format!("{root}:{scope}:_authToken")
                };
                rc.insert(key, token.to_owned());
            }
        }
    }
    Ok(routes)
}

impl RegistrySettings {
    pub(super) fn load(
        workspace: &Value,
        project: ProjectRc<'_>,
        pnpm_version: Option<&node_semver::Version>,
    ) -> Result<Self> {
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
        let global_registry = config["registry"].as_str().map(str::to_owned);
        copy_settings(&mut config, workspace);
        // A fixed reference time belongs to the project, not global config.yaml.
        if let Some(time) = workspace.get("referenceTime") {
            config["referenceTime"] = time.clone();
        }
        let local;
        let revision;
        let (settings, credentials) = match project {
            ProjectRc::Working(directory) => {
                local = read(&directory.join(".npmrc"))?;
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
            project_rc(&mut rc, text, matches!(project, ProjectRc::Working(_)));
        }
        let env_auth_routes = match env_config("pnpm", "_auth") {
            Some(text) => apply_auth(&mut rc, &serde_json::from_str(&text)?)?,
            None => BTreeMap::new(),
        };
        let env_registry = match pnpm_version {
            Some(version) => {
                let prefix =
                    if locksmith::RunnerSemantics::for_version(Some(version)).legacy_settings() {
                        "npm"
                    } else {
                        "pnpm"
                    };
                env_config(prefix, "registry")
            }
            None => env_config("pnpm", "registry").or_else(|| env_config("npm", "registry")),
        };
        Ok(Self {
            routes: Self::routes(&config).map_err(|error| error.to_string()),
            rc,
            config,
            global_registry,
            global_auth_routes,
            env_auth_routes,
            env_registry,
            ambiguous_default: false,
        })
    }

    pub(super) fn check_unversioned_registry(&mut self, workspace: &Value) {
        let npm_env = env_config("npm", "registry");
        let pnpm_env = env_config("pnpm", "registry");
        let configured = self
            .routes
            .as_ref()
            .ok()
            .and_then(|routes| routes.get("default"))
            .map(|(url, _)| url.as_str());
        let scalar = workspace.get("registry").and_then(Value::as_str);
        let conventional = configured
            .or(self.global_registry.as_deref())
            .or_else(|| self.rc.get("registry").map(String::as_str))
            .or_else(|| self.global_auth_routes.get("default").map(String::as_str));
        // Preserve an unversioned caller's single explicit endpoint. Two native
        // generations choosing different configured endpoints need a decision.
        let legacy = npm_env.as_deref().or(conventional);
        let early_modern = pnpm_env.as_deref().or(conventional);
        let modern = pnpm_env
            .as_deref()
            .or(configured)
            .or(scalar)
            .or(conventional);
        let mut routes = [legacy, early_modern, modern].into_iter().flatten();
        self.ambiguous_default = routes
            .next()
            .is_some_and(|first| routes.any(|url| !same_registry_endpoint(first, url)));
    }

    fn routes(config: &Value) -> Result<Routes> {
        let mut routes = Routes::new();
        let mut register = |scope: &str, url: &str, qualified: bool| -> Result<()> {
            if let Some((previous, was_qualified)) = routes.get(scope)
                && (*was_qualified != qualified
                    || previous.trim_end_matches('/') != url.trim_end_matches('/'))
            {
                return Err(format!("multiple registries configured for {scope}").into());
            }
            routes.insert(scope.to_owned(), (url.to_owned(), qualified));
            Ok(())
        };
        if let Some(registries) = config.get("registries") {
            for (key, entry) in registries
                .as_object()
                .ok_or("registries must be a mapping")?
            {
                if let Some(url) = entry.as_str() {
                    register(key, url, false)?;
                } else {
                    let scopes = entry
                        .get("scopes")
                        .map(|v| v.as_array().ok_or("registry scopes must be a list"))
                        .transpose()?;
                    for route in scopes.into_iter().flatten() {
                        let route = route.as_str().ok_or("invalid registry scope")?;
                        let route = if route == "@" { "default" } else { route };
                        register(route, key, entry.get("prefix").is_some())?;
                    }
                }
            }
        }
        Ok(routes)
    }

    pub(super) fn registry(&self, name: &str) -> Result<String> {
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
        let scoped_route = environment_route
            .map(|v| (v.as_str(), false))
            .or(scoped)
            .or_else(|| {
                scope
                    .and_then(|s| self.global_auth_routes.get(s))
                    .map(|v| (v.as_str(), false))
            });
        if scoped_route.is_none() && self.ambiguous_default {
            return Err(format!("pnpm version is required to choose the default registry for {name} from competing settings; set packageManager or make the configured default registry URLs agree").into());
        }
        let (base, qualified) = scoped_route
            .or_else(|| self.env_registry.as_deref().map(|v| (v, false)))
            .or_else(|| route("default"))
            .or_else(|| self.config["registry"].as_str().map(|v| (v, false)))
            .or_else(|| self.rc.get("registry").map(|v| (v.as_str(), false)))
            .or_else(|| {
                self.global_auth_routes
                    .get("default")
                    .map(|v| (v.as_str(), false))
            })
            .unwrap_or((DEFAULT_REGISTRY, false));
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

    pub(super) fn auth(&self, url: &str, name: &str) -> Result<Option<String>> {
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
/// pnpm 12.23 made release-age checks reproducible by accepting an
/// explicit RFC 3339 reference time in workspace settings or the environment.
pub(super) fn reference_timestamp(
    config: &Value,
    version: Option<&node_semver::Version>,
    environment: Option<&str>,
    warn: impl FnOnce(String),
) -> Result<jiff::Timestamp> {
    let now = jiff::Timestamp::now();
    if !locksmith::RunnerSemantics::for_version(version).reference_time() {
        return Ok(now);
    }
    // Workspace values are validated before an environment override is applied.
    let configured = match config.get("referenceTime") {
        None | Some(Value::Null) => now,
        Some(value) => parse_reference_time(
            value
                .as_str()
                .ok_or("referenceTime must be an RFC 3339 timestamp")?,
            now,
        )
        .map_err(|reason| format!("referenceTime {reason}"))?,
    };
    if let Some(value) = environment {
        match parse_reference_time(value, now) {
            Ok(time) => return Ok(time),
            Err(reason) => warn(format!("ignoring PNPM_CONFIG_REFERENCE_TIME: {reason}")),
        }
    }
    Ok(configured)
}

fn parse_reference_time(
    value: &str,
    now: jiff::Timestamp,
) -> std::result::Result<jiff::Timestamp, &'static str> {
    // Unlike a general ISO-8601 parser, RFC 3339 requires seconds and an
    // explicit UTC or numeric offset. Accept fractional seconds as well.
    const INVALID: &str = "must be an RFC 3339 timestamp";
    let suffix = value
        .get(19..)
        .filter(|_| value.as_bytes().get(16) == Some(&b':'))
        .ok_or(INVALID)?;
    let offset = suffix.strip_prefix('.').map_or(suffix, |fraction| {
        fraction.trim_start_matches(|c: char| c.is_ascii_digit())
    });
    if !matches!(offset, "Z" | "z")
        && !matches!(offset.as_bytes(), [b'+' | b'-', h1, h2, b':', _, _] if [*h1, *h2] <= *b"23")
    {
        return Err(INVALID);
    }
    // pnpm uses nanosecond precision and rounds a leap second forward.
    let normalized;
    let input = if suffix.len() - offset.len() > 10 {
        normalized = format!("{}{offset}", value.get(..29).ok_or(INVALID)?);
        normalized.as_str()
    } else {
        value
    };
    let mut time: jiff::Timestamp = input.parse().map_err(|_| INVALID)?;
    if value.get(17..19) == Some("60") {
        // An out-of-representation positive leap second is necessarily
        // beyond the current clock-skew allowance checked below.
        time = time
            .checked_add(jiff::SignedDuration::from_secs(1))
            .unwrap_or(jiff::Timestamp::MAX);
    }
    // pnpm tolerates up to ten minutes of clock skew between hosts.
    if time > now + jiff::SignedDuration::from_mins(10) {
        return Err("is more than ten minutes later than the current time");
    }
    Ok(time)
}

pub(super) fn apply_registry_config(
    config: &mut Value,
    rc: &BTreeMap<String, String>,
    pnpm_version: Option<&node_semver::Version>,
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
        None => {
            Ok(locksmith::RunnerSemantics::for_version(pnpm_version).default_minimum_release_age())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reference_timestamp_uses_only_supported_runner_configuration() {
        let old = "12.22.0".parse().unwrap();
        let new = "12.23.0".parse().unwrap();
        let valid = "2024-01-15T12:00:00Z";
        let config = json!({"referenceTime":valid});
        let expected: jiff::Timestamp = valid.parse().unwrap();
        let no_warning = std::mem::drop;
        assert_eq!(
            reference_timestamp(&config, Some(&new), None, no_warning).unwrap(),
            expected
        );
        assert_eq!(
            reference_timestamp(&config, None, None, no_warning).unwrap(),
            expected
        );
        assert!(reference_timestamp(&config, Some(&old), None, no_warning).unwrap() > expected);
        let before = jiff::Timestamp::now();
        for unset in [json!({}), json!({"referenceTime":null})] {
            let time = reference_timestamp(&unset, Some(&new), None, no_warning).unwrap();
            assert!(before <= time && time <= jiff::Timestamp::now());
        }
        let override_time = "2024-01-17T00:00:00Z";
        assert_eq!(
            reference_timestamp(&config, Some(&new), Some(override_time), no_warning).unwrap(),
            override_time.parse().unwrap()
        );
        for config in [
            json!({"referenceTime":"not-a-time"}),
            json!({"referenceTime":{} }),
        ] {
            assert!(reference_timestamp(&config, Some(&new), None, no_warning).is_err());
            assert!(reference_timestamp(&config, Some(&new), Some(valid), no_warning).is_err());
        }
        let mut warning = None;
        let time = reference_timestamp(&config, Some(&new), Some("invalid"), |message| {
            warning = Some(message)
        })
        .unwrap();
        assert_eq!(time, expected);
        assert!(warning.unwrap().contains("PNPM_CONFIG_REFERENCE_TIME"));
        let before = jiff::Timestamp::now();
        let mut warning = None;
        let time = reference_timestamp(&json!({}), Some(&new), Some("invalid"), |message| {
            warning = Some(message)
        })
        .unwrap();
        assert!(before <= time && time <= jiff::Timestamp::now());
        assert!(warning.unwrap().contains("PNPM_CONFIG_REFERENCE_TIME"));
    }

    #[test]
    fn reference_time_has_rfc3339_format_and_bounded_clock_skew() {
        let now: jiff::Timestamp = "2024-05-01T00:00:00Z".parse().unwrap();
        for (input, expected) in [
            ("2024-04-30T22:30:00-01:00", "2024-04-30T23:30:00Z"),
            ("2024-05-01T00:10:00Z", "2024-05-01T00:10:00Z"),
            (
                "2024-04-30T23:59:59.1234567899Z",
                "2024-04-30T23:59:59.123456789Z",
            ),
            ("2016-12-31T23:59:60Z", "2017-01-01T00:00:00Z"),
        ] {
            assert_eq!(
                parse_reference_time(input, now).unwrap(),
                expected.parse().unwrap()
            );
        }
        for input in [
            "2024-05-01",
            "2024-05-01T00:00Z",
            "2024-05-01T00:00:00",
            "2024-05-01T00:00:00+0000",
            "2024-05-01T00:é:00Z",
        ] {
            assert!(parse_reference_time(input, now).is_err(), "{input}");
        }
        assert_eq!(
            parse_reference_time("2024-05-01T00:10:01Z", now),
            Err("is more than ten minutes later than the current time")
        );
    }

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
        let min_age =
            apply_registry_config(&mut config, &rc, Some(&"12.21.0".parse().unwrap()), |_| {
                None
            })
            .unwrap();
        assert_eq!(min_age, 60);
        assert_eq!(
            config["minimumReleaseAgeExclude"],
            json!(["pkg-a", "@org/pkg-b"])
        );
        assert_eq!(config["minimumReleaseAgeIgnoreMissingTime"], json!(true));
        assert_eq!(config["trustPolicyExclude"], json!(["123"]));
        let mut config = json!({});
        apply_registry_config(&mut config, &rc, Some(&"12.21.0".parse().unwrap()), |key| {
            (key == "trust_policy_exclude").then(|| r#"["123"]"#.into())
        })
        .unwrap();
        assert_eq!(config["trustPolicyExclude"], json!(["123"]));
    }
}
