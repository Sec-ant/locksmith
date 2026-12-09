//! Published manifests supplied by the caller. Resolution itself performs no I/O.
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::json;

use crate::{LockfileError, Value, model::pin};

/// An input missing from a merge or convergence. A declaration lookup is for a release
/// already identified by an input lock, even when it is no longer a candidate.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum RegistryRequest {
    /// Select a published release matching a dependency request.
    Version {
        /// Registry package name after alias expansion.
        name: String,
        /// Requested version range or distribution tag.
        selector: String,
    },
    /// Look up the original manifest of an already identified release.
    Manifest {
        /// Registry package whose original declarations are needed.
        name: String,
        /// Exact published version recorded in the graph.
        version: String,
    },
}

impl fmt::Display for RegistryRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self {
            Self::Version { .. } => "version",
            Self::Manifest { .. } => "manifest",
        };
        write!(f, "{kind} for {}@{}", self.name(), self.selector())
    }
}

impl RegistryRequest {
    /// Return the registry package name for either request kind.
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Version { name, .. } | Self::Manifest { name, .. } => name,
        }
    }

    /// Return the requested range, tag or exact version to look up.
    #[must_use]
    pub fn selector(&self) -> &str {
        match self {
            Self::Version { selector, .. } => selector,
            Self::Manifest { version, .. } => version,
        }
    }

    pub(crate) fn version(name: &str, specifier: &str) -> Option<Self> {
        let (name, selector) = pin::alias(specifier).unwrap_or((name, specifier));
        (valid_name(name)
            && (selector.parse::<node_semver::Range>().is_ok()
                || js_semver::Version::parse(selector).is_ok()
                || pin::is_dist_tag(selector)))
        .then(|| Self::Version {
            name: name.into(),
            selector: selector.into(),
        })
    }

    pub(crate) fn manifest(key: &str) -> Option<Self> {
        let (name, version) = pin::package_key(key).rsplit_once('@')?;
        (valid_name(name) && valid_release(version)).then(|| Self::Manifest {
            name: name.into(),
            version: version.into(),
        })
    }
}

// Registry evidence identifies a release independently of the final runner.
fn valid_release(version: &str) -> bool {
    version.parse::<node_semver::Version>().is_ok() || js_semver::Version::parse(version).is_ok()
}

fn valid_name(name: &str) -> bool {
    let part = |s: &str| {
        !s.is_empty()
            && !matches!(s, "." | "..")
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._~-".contains(&c))
    };
    match name.strip_prefix('@') {
        Some(scoped) => scoped
            .split_once('/')
            .is_some_and(|(s, n)| part(s) && part(n)),
        None => part(name),
    }
}

// A registry may record the conventional tarball URL in just one of two
// locks. Keep its explicit locator when combining verified peer instances.
pub(crate) fn shared_registry_tarball<'a>(
    release: &str,
    a: &'a Value,
    b: &'a Value,
) -> Option<&'a Value> {
    let (implicit, explicit) = if a.get("tarball").is_some() {
        (b, a)
    } else {
        (a, b)
    };
    let integrity = implicit.get("integrity")?;
    if implicit.as_object()?.len() != 1
        || explicit.as_object()?.len() != 2
        || explicit.get("integrity")? != integrity
        || !integrity
            .as_str()?
            .split_ascii_whitespace()
            .any(valid_digest)
    {
        return None;
    }
    let RegistryRequest::Manifest { name, version } = RegistryRequest::manifest(release)? else {
        return None;
    };
    let tarball = explicit.get("tarball")?;
    let url = url::Url::parse(tarball.as_str()?).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && url.path().ends_with(&registry_tarball("", &name, &version)))
    .then_some(tarball)
}

pub(super) fn registry_tarball(registry: &str, name: &str, version: &str) -> String {
    let bare = name.rsplit('/').next().expect("package name");
    let base = registry.trim_end_matches('/');
    format!("{base}/{name}/-/{bare}-{version}.tgz")
}

/// Published releases and selected versions available as additional resolution evidence.
#[derive(Debug, Default, Clone)]
pub struct RegistryMetadata {
    pub(crate) hook_processed: bool,
    pub(crate) unavailable_manifests: BTreeSet<String>,
    pub(crate) releases: BTreeMap<String, Publication>,
    selections: Selections,
    direct_selections: Option<Selections>,
}

type Selections = BTreeMap<String, BTreeMap<String, String>>;

#[derive(Debug, Clone)]
pub(crate) struct Publication {
    pub(crate) manifest: Value,
    pub(crate) resolution: Value,
}

impl RegistryMetadata {
    /// Create a registry evidence set whose caller runs the target workspace's
    /// readPackage hook on every release before inserting it.
    #[must_use]
    pub fn for_pnpmfile() -> Self {
        Self {
            hook_processed: true,
            ..Self::default()
        }
    }

    /// Record an unsuccessful original-manifest lookup during convergence.
    /// The installed edge remains usable, and other packages can still converge.
    pub fn skip_manifest(&mut self, name: &str, version: &str) {
        self.unavailable_manifests
            .insert(format!("{name}@{version}"));
    }

    pub(crate) fn selected(&self, name: &str, selector: &str) -> Option<&String> {
        self.selections.get(name)?.get(selector)
    }

    pub(crate) fn selected_direct(&self, name: &str, selector: &str) -> Option<&String> {
        self.direct_selections
            .as_ref()
            .unwrap_or(&self.selections)
            .get(name)?
            .get(selector)
    }

    pub(crate) fn selected_releases(&self) -> impl Iterator<Item = &String> {
        self.selections
            .values()
            .chain(self.direct_selections.iter().flat_map(|map| map.values()))
            .flat_map(|selections| selections.values())
    }

    pub(crate) fn peer_selections(&self, name: &str) -> impl Iterator<Item = &String> {
        self.selections
            .get(name)
            .into_iter()
            .chain(
                self.direct_selections
                    .as_ref()
                    .and_then(|map| map.get(name)),
            )
            .flat_map(|selections| selections.values())
    }

    /// Supply the selected registry manifest and its registry base URL. The
    /// caller selects versions under its registry's tags, time and trust policy.
    ///
    /// # Errors
    /// Returns an error if the supplied release does not match the request or lacks usable distribution metadata.
    pub fn insert(
        &mut self,
        request: &RegistryRequest,
        manifest: Value,
        registry: &str,
        include_tarball: bool,
    ) -> Result<(), LockfileError> {
        self.insert_release(request, manifest, registry, include_tarball, None)
    }

    /// Supply a selection when direct and transitive dependencies follow different
    /// version policies. All lookups in the same resolution must use this method.
    ///
    /// # Errors
    /// Returns an error if the supplied release does not match the request or lacks usable distribution metadata.
    pub fn insert_for_dependency(
        &mut self,
        request: &RegistryRequest,
        manifest: Value,
        registry: &str,
        include_tarball: bool,
        direct: bool,
    ) -> Result<(), LockfileError> {
        self.insert_release(request, manifest, registry, include_tarball, Some(direct))
    }

    fn insert_release(
        &mut self,
        request: &RegistryRequest,
        manifest: Value,
        registry: &str,
        include_tarball: bool,
        direct: Option<bool>,
    ) -> Result<(), LockfileError> {
        let name = request.name();
        let invalid = |reason: &str| {
            LockfileError::InvalidDocument(format!("registry metadata for {name}: {reason}"))
        };
        let version = manifest["version"]
            .as_str()
            .ok_or_else(|| invalid("missing version"))?;
        if !valid_name(name) || manifest["name"] != name || !valid_release(version) {
            return Err(invalid("inconsistent package identity"));
        }
        let selector = request.selector();
        let valid = match request {
            RegistryRequest::Manifest { .. } => version == selector,
            RegistryRequest::Version { .. } => match selector.parse::<node_semver::Range>() {
                Ok(_) => selector == "*" || pin::matches_version(selector, Some(version)),
                Err(_) if js_semver::Version::parse(selector).is_ok() => version == selector,
                Err(_) => {
                    pin::is_dist_tag(selector) && version.parse::<node_semver::Version>().is_ok()
                }
            },
        };
        if !valid {
            return Err(invalid("selected version does not satisfy request"));
        }
        let dist = &manifest["dist"];
        let integrity = if let Some(value) = dist["integrity"].as_str() {
            if !value.split_ascii_whitespace().any(valid_digest) {
                return Err(invalid("invalid distribution integrity"));
            }
            value.to_owned()
        } else {
            let sha = dist["shasum"]
                .as_str()
                .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .ok_or_else(|| invalid("missing distribution integrity"))?;
            let bytes: Vec<_> = (0..40)
                .step_by(2)
                .map(|i| u8::from_str_radix(&sha[i..i + 2], 16).expect("hex digest"))
                .collect();
            format!("sha1-{}", STANDARD.encode(bytes))
        };
        let mut resolution = json!({"integrity":integrity});
        let tarball = dist["tarball"]
            .as_str()
            .ok_or_else(|| invalid("missing distribution URL"))?;
        let authority = tarball
            .strip_prefix("https://")
            .or_else(|| tarball.strip_prefix("http://"))
            .and_then(|url| url.split('/').next());
        if authority.is_none_or(|host| host.is_empty() || host.contains(['@', '#', '?']))
            || tarball.chars().any(char::is_whitespace)
        {
            return Err(invalid("invalid HTTP(S) distribution URL"));
        }
        let expected = registry_tarball(registry, name, version);
        let normalized = tarball;
        if include_tarball
            || expected.split_once("://").map(|(_, url)| url)
                != normalized.split_once("://").map(|(_, url)| url)
        {
            resolution["tarball"] = Value::from(tarball);
        }
        let key = format!("{name}@{version}");
        if self
            .releases
            .get(&key)
            .is_some_and(|p| p.resolution != resolution || p.manifest != manifest)
        {
            return Err(invalid("inconsistent responses for the same release"));
        }
        let selections = match direct {
            Some(true) => self.direct_selections.get_or_insert_with(BTreeMap::new),
            Some(false) => {
                self.direct_selections.get_or_insert_with(BTreeMap::new);
                &mut self.selections
            }
            None => &mut self.selections,
        };
        if matches!(request, RegistryRequest::Version { .. }) {
            selections
                .entry(name.to_owned())
                .or_default()
                .insert(selector.to_owned(), key.clone());
        }
        self.releases.entry(key).or_insert(Publication {
            resolution,
            manifest,
        });
        Ok(())
    }
}

pub(super) fn valid_digest(token: &str) -> bool {
    let Some((algorithm, digest)) = token.split_once('-') else {
        return false;
    };
    let size = match algorithm {
        "sha1" => 20,
        "sha256" => 32,
        "sha384" => 48,
        "sha512" => 64,
        _ => return false,
    };
    STANDARD
        .decode(digest.split('?').next().unwrap_or(digest))
        .is_ok_and(|bytes| bytes.len() == size)
}

#[cfg(test)]
mod legacy_release_contract {
    use super::*;

    #[test]
    fn npm_exact_release_evidence_requires_the_requested_identity() {
        let huge = "1.0.900719925474100";
        let release = format!("leaf@{huge}");
        let request = RegistryRequest::version("leaf", huge).unwrap();
        let exact = RegistryRequest::manifest(&release).unwrap();
        let manifest = |version: &str| {
            json!({"name":"leaf","version":version,"dist":{
            "integrity":"sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=",
            "tarball":format!("https://example.org/leaf/-/leaf-{version}.tgz")}})
        };
        for request in [request, exact] {
            let mut data = RegistryMetadata::default();
            assert!(
                data.insert(&request, manifest("1.2.0"), "https://example.org/", false)
                    .is_err()
            );
            data.insert(&request, manifest(huge), "https://example.org/", false)
                .unwrap();
            assert!(data.releases.contains_key(&release));
        }
        let tag = RegistryRequest::version("leaf", "stable").unwrap();
        let mut data = RegistryMetadata::default();
        assert!(
            data.insert(&tag, manifest(huge), "https://example.org/", false)
                .is_err()
        );
        data.insert(&tag, manifest("1.2.0"), "https://example.org/", false)
            .unwrap();
    }
}
