//! Interpret dependency specifiers and the package locators recorded in a lockfile.
mod identity;
mod peers;
mod selectors;
mod suffix;

pub(crate) use identity::{
    ImporterReference, PackageKey, SnapshotKey, SnapshotLocator, SnapshotReference,
};
pub(crate) use identity::{find_snapshot, write_named as write_snapshot_key};
pub(crate) use selectors::{selector, split_override};

use crate::{
    WorkspaceConfig,
    model::manifest::{NpmRange, native_strict_range, npm_range_membership, npm_version_valid},
};
pub(crate) use peers::{V13Peers, context_tokens, link_path_peer_id, peer_cycles, suffix_tokens};
use suffix::trailing_group;

fn is_suffix_token(token: &str) -> bool {
    token.starts_with("patch_hash=")
        || token.contains('@')
        || crate::model::checksum::HashStyle::recognize(token).is_some()
}

/// pnpm removes all trailing groups when deriving a packages key from a snapshot.
#[must_use]
pub fn package_key(mut snapshot: &str) -> &str {
    while let Some((base, _)) = trailing_group(snapshot) {
        snapshot = base;
    }
    snapshot
}

/// Links name a path from the lockfile root. Only a snapshot reference
/// carries an installed peer or patch suffix.
pub(crate) fn package_or_link(reference: &str) -> &str {
    SnapshotLocator::from_raw(reference).map_or(reference, |locator| package_key(locator.as_str()))
}

pub(crate) fn without_last_peer_suffix(reference: &str) -> Option<&str> {
    trailing_group(reference)
        .filter(|(_, token)| is_suffix_token(token))
        .map(|(base, _)| base)
}

/// Split a named package key at its name/locator boundary. The locator
/// may itself contain @, including in file paths and remote URLs.
pub(crate) fn package_parts(key: &str) -> Option<(&str, &str)> {
    let offset = usize::from(key.starts_with('@'));
    let split = offset + key.get(offset..)?.find('@')?;
    Some((&key[..split], &key[split + 1..]))
}

/// Name and manifest version for a package selector. Local/remote locators
/// identify source artifacts, not versions.
pub(crate) fn manifest_identity<'a>(
    key: &'a str,
    package: &'a crate::Value,
) -> Option<(&'a str, &'a str)> {
    let (name, locator) = package_parts(key)?;
    let version = if locator.starts_with("file:")
        || locator.starts_with("link:")
        || locator.starts_with("http://")
        || locator.starts_with("https://")
    {
        package["version"].as_str().unwrap_or(locator)
    } else {
        locator
    };
    Some((name, version))
}

/// Name and version reported by a locked provider, including local sources
/// whose manifest identity is stored in the package record.
pub(crate) fn package_identity<'a>(
    key: &'a str,
    record: &'a crate::Value,
) -> (&'a str, Option<&'a str>) {
    let (name, locator) = selector(key);
    (
        record["name"].as_str().unwrap_or(name),
        record["version"].as_str().or(locator),
    )
}

/// A file pin is relative to the lockfile root. Aliases record the package name too.
pub(crate) fn file_pin<'a>(name: &'a str, reference: &'a str) -> Option<(&'a str, &'a str)> {
    let pin = package_key(reference);
    pin.strip_prefix("file:")
        .map(|path| (name, path))
        .or_else(|| pin.split_once("@file:"))
}

pub(crate) fn reference(name: &str, key: &str) -> String {
    key.strip_prefix(name)
        .and_then(|s| s.strip_prefix('@'))
        .unwrap_or(key)
        .into()
}

pub(crate) fn workspace_request<'a>(name: &'a str, request: &'a str) -> (&'a str, &'a str) {
    request
        .rsplit_once('@')
        .filter(|(n, _)| !n.is_empty())
        .unwrap_or((name, request))
}

pub(crate) fn alias(specifier: &str) -> Option<(&str, &str)> {
    let alias = specifier.strip_prefix("npm:")?;
    Some(
        alias
            .rsplit_once('@')
            .filter(|(name, _)| !name.is_empty())
            .unwrap_or((alias, "*")),
    )
}

pub(crate) fn is_dist_tag(selector: &str) -> bool {
    !selector.is_empty()
        && selector
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-!~*'()".contains(&c))
}

/// Only a resolved alias can witness a tag or a wildcard pinned to a prerelease.
/// A runner that reads `npm:1` as an own-name range has no alias to witness.
pub(crate) fn recorded_alias(
    name: &str,
    specifier: &str,
    reference: &str,
    config: &WorkspaceConfig,
) -> bool {
    let effective = pinned_specifier(specifier, reference, Some(config));
    alias(effective).is_some_and(|(target, selector)| {
        (selector == "*" || is_dist_tag(selector) && !config.valid_registry_range(selector))
            && version_from_pin(name, target, package_key(reference))
                .is_some_and(|v| config.valid_version(v))
    })
}

/// Use the runner's alias rules when known. With no version, a plain pin
/// indicates shorthand and a qualified pin can identify a legacy numeric alias.
pub(crate) fn pinned_specifier<'a>(
    specifier: &'a str,
    pin: &str,
    configuration: Option<&WorkspaceConfig>,
) -> &'a str {
    if let Some(config) = configuration.filter(|config| config.pnpm_version.is_some()) {
        return config.registry_specifier(specifier);
    }
    if let Some(range) = specifier.strip_prefix("npm:")
        && !package_key(pin).contains('@')
        && range.parse::<node_semver::Range>().is_ok()
        && package_key(pin).parse::<node_semver::Version>().is_ok()
    {
        range
    } else {
        specifier
    }
}

impl crate::RunnerSemantics<'_> {
    pub(super) fn valid_range(self, range: &str) -> bool {
        if let Some(syntax) = self.npm_range_syntax() {
            NpmRange::parse_with_syntax(range, syntax).is_some()
        } else if self.strict_native_semver_ranges() {
            native_strict_range(range).is_some()
        } else {
            range.parse::<node_semver::Range>().is_ok()
        }
    }

    pub(super) fn valid_version(self, version: &str) -> bool {
        if self.npm_range_syntax().is_some() {
            npm_version_valid(version)
        } else {
            version.parse::<node_semver::Version>().is_ok()
        }
    }

    pub(super) fn version_matches(self, range: &str, version: Option<&str>) -> bool {
        if self.npm_range_syntax().is_some() {
            version.and_then(|v| npm_range_membership(range, v, self)) == Some(true)
        } else if self.strict_native_semver_ranges() {
            native_strict_range(range)
                .zip(version.and_then(|v| v.parse::<node_semver::Version>().ok()))
                .is_some_and(|(range, version)| range.satisfies(&version))
        } else {
            matches_version(range, version)
        }
    }

    pub(super) fn implicit_workspace_selector(self, selector: &str) -> bool {
        is_dist_tag(selector) || self.valid_range(selector)
    }
}

impl WorkspaceConfig {
    /// pnpm 11.1 added npm:<range> as shorthand for a range on the dependency's own name.
    /// Native alias disambiguation uses the strict range predicate, before
    /// the registry resolver applies its separate loose picker grammar.
    pub(crate) fn registry_specifier<'a>(&self, specifier: &'a str) -> &'a str {
        if let Some(range) = specifier.strip_prefix("npm:")
            && self.runner_semantics().npm_range_shorthand()
            && self.valid_range(range)
        {
            range
        } else {
            specifier
        }
    }

    pub(crate) fn valid_range(&self, range: &str) -> bool {
        self.runner_semantics().valid_range(range)
    }

    pub(crate) fn version_matches(&self, range: &str, version: Option<&str>) -> bool {
        self.runner_semantics().version_matches(range, version)
    }

    /// Registry range parsing follows the resolver's loose native grammar,
    /// not the strict workspace/override/peer predicate.
    pub(crate) fn valid_registry_range(&self, range: &str) -> bool {
        crate::DependencyRange::parse(range, self.runner_semantics()).is_some()
    }

    pub(crate) fn valid_version(&self, version: &str) -> bool {
        self.runner_semantics().valid_version(version)
    }

    pub(crate) fn catalog_specifier<'a>(
        &'a self,
        name: &str,
        specifier: &'a str,
    ) -> Option<&'a str> {
        let Some(catalog) = super::schema::catalog_name(specifier) else {
            return Some(specifier);
        };
        self.catalogs.get(catalog)?.get(name).map(String::as_str)
    }

    pub(crate) fn registry_request<'a>(
        &self,
        name: &'a str,
        specifier: &'a str,
    ) -> (&'a str, &'a str) {
        let specifier = self.registry_specifier(specifier);
        alias(specifier).unwrap_or((name, specifier))
    }
}

/// nodejs-semver 7 limits numeric components below npm's safe integer
/// maximum. Keep its version representation for comparing wider releases.
pub(crate) fn extended_version(text: &str) -> Option<node_semver::Version> {
    use node_semver::Identifier;
    let version = super::manifest::parse_npm_version(text)?;
    let identifiers = |s: String| {
        s.split_terminator('.')
            .map(|id| {
                id.parse()
                    .map(Identifier::Numeric)
                    .unwrap_or_else(|_| Identifier::AlphaNumeric(id.to_owned()))
            })
            .collect()
    };
    Some(node_semver::Version::new(
        version.major,
        version.minor,
        version.patch,
        identifiers(version.pre_release.to_string()),
        identifiers(version.build.to_string()),
    ))
}

pub(crate) fn matches_version(range: &str, version: Option<&str>) -> bool {
    let range = range.parse::<node_semver::Range>();
    let version = version.and_then(|s| s.parse::<node_semver::Version>().ok());
    matches!((range, version), (Ok(range), Some(version)) if version.satisfies(&range))
}

// A recorded tag witnesses its own selection. A retained wildcard also
// accepts a locked prerelease that would not be selected by a new range lookup.
pub(crate) fn retains_declared_release(
    name: &str,
    specifier: &str,
    range: &str,
    reference: &str,
    recorded: Option<&str>,
    config: &WorkspaceConfig,
) -> bool {
    let range = pinned_specifier(range, reference, Some(config));
    retains_interpreted_release(name, specifier, range, reference, recorded, config)
}

/// Test an already resolved registry selector without allowing a candidate
/// reference to reinterpret its identity.
pub(crate) fn retains_interpreted_release(
    name: &str,
    specifier: &str,
    range: &str,
    reference: &str,
    recorded: Option<&str>,
    config: &WorkspaceConfig,
) -> bool {
    let same = recorded == Some(specifier);
    if reference.starts_with("link:") {
        // Local references require the workspace's directory and runner policy.
        return false;
    }
    if same && recorded_alias(name, specifier, reference, config) {
        return true;
    }
    if range == "*"
        && config
            .runner_semantics()
            .accepts_wildcard_prerelease(specifier)
        && version_from_pin(name, name, package_key(reference))
            .is_some_and(|v| config.valid_version(v))
    {
        return true;
    }
    if range.starts_with("npm:") || config.valid_registry_range(range) {
        return range_accepts(name, range, reference, config);
    }
    same
}

/// npm accepts exact release versions beyond the native parser's component
/// range. Keep this fallback strictly identity-based, and only for JS runners.
pub(crate) fn exact_legacy_release_matches(
    name: &str,
    specifier: &str,
    reference: &str,
    configuration: &WorkspaceConfig,
) -> bool {
    if !configuration.runner_semantics().javascript_resolver() {
        return false;
    }
    let (target, release) = alias(specifier).unwrap_or((name, specifier));
    release.parse::<node_semver::Range>().is_err()
        && js_semver::Version::parse(release).is_ok()
        && version_from_pin(name, target, package_key(reference)) == Some(release)
}

pub(crate) fn range_accepts(
    name: &str,
    specifier: &str,
    reference: &str,
    configuration: &WorkspaceConfig,
) -> bool {
    let (target, range) = alias(specifier).unwrap_or((name, specifier));
    let version = version_from_pin(name, target, package_key(reference));
    let runner = configuration.runner_semantics();
    crate::DependencyRange::parse(range, runner)
        .zip(version.and_then(|v| crate::DependencyVersion::parse(v, runner)))
        .is_some_and(|(range, version)| range.matches(&version))
}

pub(crate) fn version_from_pin<'a>(name: &str, target: &str, pin: &'a str) -> Option<&'a str> {
    // Check the name before passing a locator to a version parser. A package
    // named "1.2.0" can otherwise look like a bare version in loose grammars.
    if let Some((package, locator)) = package_parts(pin)
        && !package.contains(':')
    {
        return (package == target).then_some(locator);
    }
    (name == target).then_some(pin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn package_name_and_manifest_version_are_independent_of_artifact_locator() {
        let local = json!({"version":"1.2.3"});
        assert_eq!(
            package_parts("@scope/leaf@https://example.org/leaf@2.tgz"),
            Some(("@scope/leaf", "https://example.org/leaf@2.tgz"))
        );
        assert_eq!(
            manifest_identity("local@file:vendor/local", &local),
            Some(("local", "1.2.3"))
        );
        assert_eq!(
            manifest_identity("local@1.0.0", &local),
            Some(("local", "1.0.0"))
        );
        assert!(package_parts("link:vendor/local").is_none());
    }

    #[test]
    fn a_link_cannot_prove_a_registry_release_even_for_an_unchanged_request() {
        let config = WorkspaceConfig::default();
        for request in ["^1", "*", "next", "npm:other@^1"] {
            assert!(!retains_declared_release(
                "lib",
                request,
                request,
                "link:lib",
                Some(request),
                &config
            ));
        }
    }

    #[test]
    fn registry_and_workspace_ranges_are_distinct_after_native_strict_boundary() {
        for runner in ["12.22.0", "12.28.0", "12.29.0"] {
            let config =
                WorkspaceConfig::from_pnpm_version(&json!({}), &runner.parse().unwrap()).unwrap();
            assert!(config.version_matches("^1", Some("1.2.0")));
            assert!(!config.version_matches("^1", Some("2.0.0")));
            assert!(!config.version_matches("^1 trailing", Some("1.2.0")));
            assert!(config.valid_registry_range("^1 trailing"));
            assert_eq!(
                config.registry_request("leaf", "npm:^1 trailing"),
                ("^1 trailing", "*")
            );
            assert!(range_accepts("leaf", "^1 trailing", "1.2.0", &config));
            assert!(!range_accepts("leaf", "^1 trailing", "2.0.0", &config));
        }
    }

    #[test]
    fn range_membership_and_self_alias_use_the_runner_grammar() {
        for runner in ["9.15.9", "10.34.9", "11.28.12", "12.21.0"] {
            let config =
                WorkspaceConfig::from_pnpm_version(&json!({}), &runner.parse().unwrap()).unwrap();
            let legacy = !runner.starts_with("12.");
            let shorthand = runner.starts_with("11.");
            let range = "> =1.0.0";
            // The native parser can produce a (nonmatching) range for
            // this text, while npm recognizes the spaced comparator.
            if legacy {
                assert!(config.valid_range(range), "{runner}");
            }
            assert_eq!(config.version_matches(range, Some("1.2.0")), legacy);
            assert!(!config.version_matches(range, Some("0.9.0")));
            assert_eq!(range_accepts("leaf", range, "1.2.0", &config), legacy);
            assert!(!range_accepts("leaf", range, "0.9.0", &config));
            if legacy {
                assert_eq!(
                    config.registry_request("leaf", "npm:> =1.0.0"),
                    if shorthand {
                        ("leaf", range)
                    } else {
                        (range, "*")
                    }
                );
            }
            assert_eq!(
                config.registry_request("leaf", "npm:^1"),
                if runner.starts_with("11.") || runner.starts_with("12.") {
                    ("leaf", "^1")
                } else {
                    ("^1", "*")
                }
            );
            assert!(config.version_matches("^1", Some("1.2.0")));
        }
    }
}
