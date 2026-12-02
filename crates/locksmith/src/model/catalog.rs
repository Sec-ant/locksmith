//! Match catalog declarations and resolved pins against dependency references.
use crate::{Value, WorkspaceConfig, model::pin};

pub(crate) fn version_fits(specifier: &str, version: &str, recorded: Option<&str>) -> bool {
    let range = pin::alias(specifier).map_or(specifier, |(_, range)| range);
    match range.parse::<node_semver::Range>() {
        Ok(wanted) => version
            .parse::<node_semver::Version>()
            .is_ok_and(|pin| range == "*" || pin.satisfies(&wanted)),
        Err(_) => recorded == Some(specifier),
    }
}

pub(crate) fn entry_version<'a>(specifier: &str, entry: &'a Value) -> Option<&'a str> {
    let version = entry["version"].as_str()?;
    (entry["specifier"] == specifier && version_fits(specifier, version, Some(specifier)))
        .then_some(version)
}

pub(crate) fn link_entry_fits(specifier: &str, entry: &Value) -> bool {
    entry_version(specifier, entry).is_some()
        || (entry["specifier"] == specifier && entry["version"] == specifier)
}

/// pnpm can retain distinct catalog and importer pins within the declared range.
pub(crate) fn consumer_fits(
    document: &Value,
    name: &str,
    spec: &str,
    reference: &str,
    entry: Option<&Value>,
    configuration: Option<&WorkspaceConfig>,
) -> bool {
    let effective = pin::pinned_specifier(spec, reference, configuration);
    if let Some(entry) = entry {
        let Some(version) = entry_version(spec, entry) else {
            return false;
        };
        if effective != spec && !version_fits(effective, version, None) {
            return false;
        }
        if pin_matches(document, name, Some(effective), version, reference) {
            return true;
        }
    }
    pin::range_accepts(name, effective, reference)
}

pub(crate) fn accepts_pin(
    name: &str,
    specifier: &str,
    reference: &str,
    metadata: &Value,
    configuration: Option<&WorkspaceConfig>,
) -> bool {
    accepts_pin_from(
        name,
        specifier,
        reference,
        metadata,
        metadata,
        configuration,
    )
}

// A merge's final catalog header and the candidate's package record may come from different locks.
pub(crate) fn accepts_pin_from(
    name: &str,
    specifier: &str,
    reference: &str,
    metadata: &Value,
    source: &Value,
    configuration: Option<&WorkspaceConfig>,
) -> bool {
    if let Some(catalog) = specifier.strip_prefix("catalog:") {
        let catalog = if catalog.is_empty() {
            "default"
        } else {
            catalog
        };
        let Some(entry) = metadata
            .get("catalogs")
            .and_then(|v| v.get(catalog))
            .and_then(|v| v.get(name))
        else {
            return false;
        };
        let Some(version) = entry.get("version").and_then(Value::as_str) else {
            return false;
        };
        let spec = entry["specifier"]
            .as_str()
            .map(|s| pin::pinned_specifier(s, reference, configuration));
        return pin_matches(source, name, spec, version, reference);
    }
    pin::range_accepts(
        name,
        pin::pinned_specifier(specifier, reference, configuration),
        reference,
    )
}

pub(crate) fn is_tarball_url(spec: &str) -> bool {
    spec.starts_with("https://") || spec.starts_with("http://")
}

// pnpm serializes the declared URL with the WHATWG URL parser and can escape
// literal parentheses in references. Keep the lock's spelling for key lookup.
fn http_url(text: &str) -> Option<url::Url> {
    is_tarball_url(text)
        .then(|| url::Url::parse(text).ok())
        .flatten()
}

pub(crate) fn same_url(actual: &str, declared: &str) -> bool {
    actual == declared
        || http_url(actual)
            .zip(http_url(declared))
            .is_some_and(|(a, b)| {
                a == b
                    || a.as_str().replace("%28", "(").replace("%29", ")")
                        == b.as_str().replace("%28", "(").replace("%29", ")")
            })
}

// An immutable redirect may point at another HTTP origin. The lock binds that
// download to the declared package key with its recorded content digest.
fn content_digest(resolution: &Value) -> bool {
    resolution["integrity"].as_str().is_some_and(|s| {
        s.split_ascii_whitespace()
            .any(super::registry::valid_digest)
    })
}

/// URL-keyed importer references retain the lockfile spelling, including aliases.
pub(crate) fn tarball_references(
    doc: &Value,
) -> std::collections::HashMap<(&str, &str), Vec<&str>> {
    let mut refs = std::collections::HashMap::<_, Vec<_>>::new();
    for importer in super::schema::section(doc, "importers")
        .into_iter()
        .flat_map(|m| m.values())
    {
        for group in super::schema::DEPENDENCY_GROUPS {
            for (name, edge) in super::schema::section(importer, group)
                .into_iter()
                .flatten()
            {
                if let Some(catalog) = edge["specifier"]
                    .as_str()
                    .and_then(|s| s.strip_prefix("catalog:"))
                    && let Some(pin) = edge["version"].as_str().filter(|s| s.contains("://"))
                {
                    refs.entry((
                        if catalog.is_empty() {
                            "default"
                        } else {
                            catalog
                        },
                        name.as_str(),
                    ))
                    .or_default()
                    .push(pin);
                }
            }
        }
    }
    refs
}

pub(crate) fn tarball_snapshot_key(name: &str, url: &str, reference: &str) -> Option<String> {
    // The declared URL determines where its path/query ends. A literal "(peer@1)"
    // in that URL is indistinguishable from a suffix without this evidence.
    let (package, mut candidate) =
        if reference.starts_with("http://") || reference.starts_with("https://") {
            (name, reference)
        } else {
            let (i, _) = reference.match_indices('@').find(|(i, _)| {
                let tail = &reference[i + 1..];
                tail.starts_with("http://") || tail.starts_with("https://")
            })?;
            if i == 0 {
                return None;
            }
            (&reference[..i], &reference[i + 1..])
        };
    let literal_prefix = candidate
        .strip_prefix(url)
        .is_some_and(|tail| tail.starts_with('('));
    while !(candidate == url || !literal_prefix && same_url(candidate, url)) {
        candidate = pin::without_last_peer_suffix(candidate)?;
    }
    Some(format!("{package}@{candidate}"))
}

fn pin_matches(
    document: &Value,
    name: &str,
    spec: Option<&str>,
    version: &str,
    reference: &str,
) -> bool {
    if let Some(url) = spec.filter(|s| is_tarball_url(s)) {
        return tarball_record_matches(document, name, url, reference, version) == Some(true);
    }
    let pin = pin::package_key(reference);
    if let Some(request) = spec.and_then(|s| s.strip_prefix("workspace:"))
        && let Some(path) = version.strip_prefix("file:")
    {
        return pin::file_pin(name, reference).is_some_and(|(package, pinned_path)| {
            pinned_path == path
                && (request.starts_with('.') || package == pin::workspace_request(name, request).0)
        });
    }
    let target = spec.and_then(pin::alias).map_or(name, |(target, _)| target);
    pin::version_from_pin(name, target, pin) == Some(version)
}

/// A direct tarball is keyed by its URL (or `real-package@URL` for aliases),
/// while the `packages` map key strips trailing `(...)` groups like pnpm does.
/// A matching key with an absent package record can still be filled by repair.
pub(crate) fn tarball_record_matches(
    document: &Value,
    name: &str,
    url: &str,
    reference: &str,
    version: &str,
) -> Option<bool> {
    let Some(snapshot_key) = tarball_snapshot_key(name, url, reference) else {
        return Some(false);
    };
    let matches = |package: &Value| {
        package["resolution"]["tarball"]
            .as_str()
            .is_some_and(|tarball| {
                same_url(tarball, url)
                    || http_url(tarball).is_some() && content_digest(&package["resolution"])
            })
            && package["version"].as_str() == Some(version)
    };
    let packages = &document["packages"];
    packages
        .get(pin::package_key(&snapshot_key))
        .or_else(|| packages.get(&snapshot_key))
        .map(matches)
}
