//! Published manifests supplied by the caller. Resolution itself performs no I/O.
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::json;

use crate::{
    LockfileError, RangeGrammar, RunnerSemantics, Value,
    model::{
        manifest::{NpmRange, parse_npm_version},
        pin,
    },
};

/// A dependency range parsed according to a specific pnpm runner.
pub struct DependencyRange(RangeKind);

enum RangeKind {
    Npm(NpmRange),
    Native(node_semver::Range),
    WideNative(NpmRange),
}

/// A release version parsed with the same grammar as DependencyRange.
#[derive(Debug)]
pub struct DependencyVersion(VersionKind);

#[derive(Debug)]
enum VersionKind {
    Npm(js_semver::Version),
    Native(node_semver::Version),
}

impl fmt::Debug for DependencyRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let grammar = match &self.0 {
            RangeKind::Npm(_) => RangeGrammar::Npm,
            RangeKind::Native(_) | RangeKind::WideNative(_) => RangeGrammar::Native,
        };
        f.debug_struct("DependencyRange")
            .field("grammar", &grammar)
            .finish_non_exhaustive()
    }
}

impl DependencyRange {
    /// Parse a range once for repeated membership checks.
    #[must_use]
    pub fn parse(text: &str, runner: RunnerSemantics<'_>) -> Option<Self> {
        Some(Self(match runner.range_grammar() {
            RangeGrammar::Npm => RangeKind::Npm(NpmRange::parse_with_syntax(
                text,
                runner.npm_range_syntax()?,
            )?),
            RangeGrammar::Native => {
                if runner.npm_compatible_ranges()
                    && NpmRange::may_have_wide_bounds(text)
                    && let Some(range) = NpmRange::parse(text).filter(NpmRange::has_wide_bounds)
                {
                    RangeKind::WideNative(range)
                } else {
                    RangeKind::Native(text.parse().ok()?)
                }
            }
        }))
    }

    /// Test a release parsed with the same runner grammar.
    #[must_use]
    pub fn matches(&self, version: &DependencyVersion) -> bool {
        match (&self.0, &version.0) {
            (RangeKind::Npm(range), VersionKind::Npm(version)) => range.satisfies(version),
            (RangeKind::Native(range), VersionKind::Native(version)) => version.satisfies(range),
            (RangeKind::WideNative(range), VersionKind::Native(version)) => {
                parse_npm_version(&version.to_string()).is_some_and(|v| range.satisfies(&v))
            }
            _ => false,
        }
    }
}

impl DependencyVersion {
    /// Major component of this release in the selected runner's version domain.
    #[must_use]
    pub fn major(&self) -> u64 {
        match &self.0 {
            VersionKind::Npm(version) => version.major,
            VersionKind::Native(version) => version.major(),
        }
    }

    /// Whether this release has prerelease identifiers.
    #[must_use]
    pub fn is_prerelease(&self) -> bool {
        match &self.0 {
            VersionKind::Npm(version) => !version.pre_release.is_empty(),
            VersionKind::Native(version) => version.is_prerelease(),
        }
    }

    /// Parse an exact npm release when the runner cannot express it as a range.
    /// Only the identical registry key can satisfy such a request.
    #[must_use]
    pub fn parse_exact_npm(text: &str) -> Option<Self> {
        Some(Self(VersionKind::Npm(
            js_semver::Version::parse(text).ok()?,
        )))
    }

    /// Parse a release version in the selected runner's supported domain.
    #[must_use]
    pub fn parse(text: &str, runner: RunnerSemantics<'_>) -> Option<Self> {
        Some(Self(match runner.range_grammar() {
            RangeGrammar::Npm => VersionKind::Npm(parse_npm_version(text)?),
            RangeGrammar::Native => VersionKind::Native(text.parse().ok().or_else(|| {
                runner
                    .npm_compatible_ranges()
                    .then(|| pin::extended_version(text))
                    .flatten()
            })?),
        }))
    }
}

impl PartialEq for DependencyVersion {
    fn eq(&self, other: &Self) -> bool {
        self.partial_cmp(other) == Some(Ordering::Equal)
    }
}

impl PartialOrd for DependencyVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        match (&self.0, &other.0) {
            (VersionKind::Npm(left), VersionKind::Npm(right)) => left.partial_cmp(right),
            (VersionKind::Native(left), VersionKind::Native(right)) => left.partial_cmp(right),
            _ => None,
        }
    }
}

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

    pub(crate) fn version(
        name: &str,
        specifier: &str,
        runner: RunnerSemantics<'_>,
    ) -> Option<Self> {
        let (name, selector) = pin::alias(specifier).unwrap_or((name, specifier));
        (valid_name(name)
            && (DependencyRange::parse(selector, runner).is_some()
                || DependencyVersion::parse_exact_npm(selector).is_some()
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

pub(crate) fn valid_name(name: &str) -> bool {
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
    unavailable_manifests: BTreeSet<String>,
    originals: BTreeMap<String, Value>,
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

    /// Attach the published manifest to a release inserted after processing
    /// [`Self::for_pnpmfile`] hooks. Frozen local overrides use the ranges
    /// before package extensions and `readPackage` rewrites.
    ///
    /// # Errors
    /// Rejects a different package, distribution, or conflicting publication.
    pub fn record_original(&mut self, mut original: Value) -> Result<(), LockfileError> {
        let invalid = || {
            LockfileError::InvalidDocument(
                "original manifest does not match the registered publication".into(),
            )
        };
        let name = original["name"].as_str().ok_or_else(invalid)?;
        let version = original["version"].as_str().ok_or_else(invalid)?;
        let key = format!("{name}@{version}");
        let published = self.releases.get(&key).ok_or_else(invalid)?;
        if !self.hook_processed || published.manifest["dist"] != original["dist"] {
            return Err(invalid());
        }
        // Keep the inputs to declaration projection, including the verified
        // identity used by parent-qualified overrides.
        original
            .as_object_mut()
            .ok_or_else(invalid)?
            .retain(|field, _| {
                matches!(
                    field.as_str(),
                    "name"
                        | "version"
                        | "dependencies"
                        | "optionalDependencies"
                        | "peerDependencies"
                        | "peerDependenciesMeta"
                        | "bundleDependencies"
                        | "bundledDependencies"
                )
            });
        if self
            .originals
            .get(&key)
            .is_some_and(|previous| previous != &original)
        {
            return Err(invalid());
        }
        self.originals.insert(key, original);
        Ok(())
    }

    pub(crate) fn original_manifest<'a>(
        &'a self,
        key: &str,
        publication: &'a Publication,
    ) -> Option<&'a Value> {
        if self.hook_processed {
            self.originals.get(key)
        } else {
            Some(&publication.manifest)
        }
    }

    /// Record an unsuccessful original-manifest lookup during convergence.
    /// The installed edge remains usable, and other packages can still converge.
    pub fn skip_manifest(&mut self, name: &str, version: &str) {
        let key = format!("{name}@{version}");
        if !self.releases.contains_key(&key) {
            self.unavailable_manifests.insert(key);
        }
    }

    pub(crate) fn manifest_unavailable(&self, key: &str) -> bool {
        self.unavailable_manifests.contains(key)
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
        self.insert_with_runner(
            request,
            manifest,
            registry,
            include_tarball,
            None,
            RunnerSemantics::for_version(None),
        )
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
        self.insert_with_runner(
            request,
            manifest,
            registry,
            include_tarball,
            Some(direct),
            RunnerSemantics::for_version(None),
        )
    }

    /// Supply a registry selection under an exact runner's grammar.
    /// Use None for shared direct/transitive selection, or Some(direct) for
    /// separate policies, consistently for every lookup in a resolution.
    ///
    /// # Errors
    /// Returns an error if the supplied release does not match the request or
    /// lacks usable distribution metadata.
    pub fn insert_with_runner(
        &mut self,
        request: &RegistryRequest,
        manifest: Value,
        registry: &str,
        include_tarball: bool,
        direct: Option<bool>,
        runner: RunnerSemantics<'_>,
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
            RegistryRequest::Version { .. } => match DependencyRange::parse(selector, runner) {
                Some(range) => DependencyVersion::parse(version, runner)
                    .is_some_and(|v| selector == "*" || range.matches(&v)),
                None if DependencyVersion::parse_exact_npm(selector).is_some() => {
                    version == selector
                }
                None => {
                    pin::is_dist_tag(selector)
                        && DependencyVersion::parse(version, runner).is_some()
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
        self.unavailable_manifests.remove(&key);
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
    fn parsed_dependencies_do_not_mix_runner_grammars() {
        let legacy = "11.28.12".parse().unwrap();
        let native = "12.21.0".parse().unwrap();
        let npm = RunnerSemantics::for_version(Some(&legacy));
        let native = RunnerSemantics::for_version(Some(&native));
        let npm_range = DependencyRange::parse("^1", npm).unwrap();
        let native_range = DependencyRange::parse("^1", native).unwrap();
        // Debug output identifies the grammar even for equivalent range text.
        assert!(format!("{npm_range:?}").contains("Npm"));
        assert!(format!("{native_range:?}").contains("Native"));

        let npm_one = DependencyVersion::parse("1.2.0", npm).unwrap();
        let native_one = DependencyVersion::parse("1.2.0", native).unwrap();
        assert!(npm_range.matches(&npm_one));
        assert!(native_range.matches(&native_one));
        assert!(!npm_range.matches(&native_one));
        assert!(!native_range.matches(&npm_one));
        assert_eq!(npm_one, DependencyVersion::parse("1.2.0", npm).unwrap());
        assert_eq!(
            native_one,
            DependencyVersion::parse("1.2.0", native).unwrap()
        );
        assert_ne!(npm_one, native_one);
        assert_eq!(npm_one.partial_cmp(&native_one), None);
        assert_eq!(native_one.partial_cmp(&npm_one), None);
        assert!(npm_one < DependencyVersion::parse("1.3.0", npm).unwrap());
        assert!(native_one < DependencyVersion::parse("1.3.0", native).unwrap());
    }

    #[test]
    fn native_registry_numbers_follow_the_runners_safe_integer_limit() {
        let first_wide = "1.0.900719925474100";
        let max = "1.0.9007199254740991";
        let overflow = "1.0.9007199254740992";
        for version in ["12.29.0", "12.30.0", "12.30.1"] {
            let v = version.parse().unwrap();
            let policy = RunnerSemantics::for_version(Some(&v));
            let supported = version != "12.29.0";
            assert_eq!(
                DependencyRange::parse(first_wide, policy).is_some(),
                supported
            );
            assert_eq!(DependencyVersion::parse(max, policy).is_some(), supported);
            let compound = DependencyRange::parse(&format!(">=1.0.0 <{max}"), policy).unwrap();
            assert!(compound.matches(&DependencyVersion::parse("1.0.0", policy).unwrap()));
            assert_eq!(
                compound.matches(&DependencyVersion::parse("1.1.0", policy).unwrap()),
                !supported
            );
            assert!(DependencyRange::parse(overflow, policy).is_none());
            assert!(DependencyVersion::parse(overflow, policy).is_none());
            if supported {
                let range = DependencyRange::parse(&format!(">={first_wide}"), policy).unwrap();
                assert!(range.matches(&DependencyVersion::parse(max, policy).unwrap()));
                assert!(!range.matches(&DependencyVersion::parse("1.0.0", policy).unwrap()));
                let exact = DependencyRange::parse(first_wide, policy).unwrap();
                assert!(!exact.matches(&DependencyVersion::parse(max, policy).unwrap()));
                assert!(
                    DependencyRange::parse("^1", policy)
                        .unwrap()
                        .matches(&DependencyVersion::parse(max, policy).unwrap())
                );
            }
        }
    }

    #[test]
    fn unversioned_dependency_insert_preserves_direct_and_transitive_choices() {
        let request =
            RegistryRequest::version("leaf", "^1", RunnerSemantics::for_version(None)).unwrap();
        let publication = |version: &str| {
            json!({"name":"leaf","version":version,"dist":{
                "integrity":"sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=",
                "tarball":format!("https://example.org/leaf/-/leaf-{version}.tgz")}})
        };
        let mut metadata = RegistryMetadata::default();
        metadata
            .insert_for_dependency(
                &request,
                publication("1.1.0"),
                "https://example.org/",
                false,
                true,
            )
            .unwrap();
        metadata
            .insert_for_dependency(
                &request,
                publication("1.2.0"),
                "https://example.org/",
                false,
                false,
            )
            .unwrap();
        assert_eq!(
            metadata.selected_direct("leaf", "^1").map(String::as_str),
            Some("leaf@1.1.0")
        );
        assert_eq!(
            metadata.selected("leaf", "^1").map(String::as_str),
            Some("leaf@1.2.0")
        );
        assert_eq!(metadata.releases.len(), 2);
        assert!(
            metadata
                .insert_for_dependency(
                    &request,
                    publication("2.0.0"),
                    "https://example.org/",
                    false,
                    true
                )
                .is_err()
        );
        assert_eq!(
            metadata.selected_direct("leaf", "^1").map(String::as_str),
            Some("leaf@1.1.0")
        );
    }

    #[test]
    fn registry_selection_uses_the_same_grammar_as_the_runner() {
        let publication = |version: &str| {
            json!({"name":"leaf","version":version,"dist":{
                "integrity":"sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=",
                "tarball":format!("https://example.org/leaf/-/leaf-{version}.tgz")}})
        };
        for runner in ["9.15.9", "10.34.9", "11.28.12", "12.21.0"] {
            let version = runner.parse().unwrap();
            let profile = RunnerSemantics::for_version(Some(&version));
            let request = RegistryRequest::version("leaf", "> =1.0.0", profile).unwrap();
            let mut data = RegistryMetadata::default();
            let legacy = !runner.starts_with("12.");
            assert!(
                data.insert_with_runner(
                    &request,
                    publication("0.9.0"),
                    "https://example.org/",
                    false,
                    None,
                    profile
                )
                .is_err()
            );
            assert_eq!(
                data.insert_with_runner(
                    &request,
                    publication("1.2.0"),
                    "https://example.org/",
                    false,
                    None,
                    profile
                )
                .is_ok(),
                legacy,
                "{runner}"
            );
            let range = DependencyRange::parse("> =1.0.0", profile).unwrap();
            let a = DependencyVersion::parse("1.2.0", profile).unwrap();
            let b = DependencyVersion::parse("2.1.0", profile).unwrap();
            assert!(a < b);
            assert_eq!(range.matches(&a), legacy);
            assert!(
                data.insert(
                    &request,
                    publication("1.2.0"),
                    "https://example.org/",
                    false
                )
                .is_err()
            );
            let wildcard = RegistryRequest::version("leaf", "*", profile).unwrap();
            for (release, accepted) in [
                ("1.2.0", true),
                ("1.2.0-beta.1", true),
                ("1.0.900719925474100", legacy),
            ] {
                assert_eq!(
                    data.insert_with_runner(
                        &wildcard,
                        publication(release),
                        "https://example.org/",
                        false,
                        None,
                        profile,
                    )
                    .is_ok(),
                    accepted,
                    "{runner}: wildcard {release}"
                );
            }
        }
    }

    #[test]
    fn npm_exact_release_evidence_requires_the_requested_identity() {
        let huge = "1.0.900719925474100";
        let release = format!("leaf@{huge}");
        let request =
            RegistryRequest::version("leaf", huge, RunnerSemantics::for_version(None)).unwrap();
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
        let tag =
            RegistryRequest::version("leaf", "stable", RunnerSemantics::for_version(None)).unwrap();
        let mut data = RegistryMetadata::default();
        assert!(
            data.insert(&tag, manifest(huge), "https://example.org/", false)
                .is_err()
        );
        data.insert(&tag, manifest("1.2.0"), "https://example.org/", false)
            .unwrap();
    }
}
