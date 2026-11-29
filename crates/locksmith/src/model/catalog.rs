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
        if pin_matches(name, Some(effective), version, reference) {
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
        return pin_matches(name, spec, version, reference);
    }
    pin::range_accepts(
        name,
        pin::pinned_specifier(specifier, reference, configuration),
        reference,
    )
}

fn same_tarball_url(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let decode = |s: &str| s.replace("%28", "(").replace("%29", ")");
    decode(a) == decode(b)
}

fn tarball_snapshot_key(name: &str, url: &str, reference: &str) -> Option<String> {
    let pin = pin::strip_peer_suffix(reference);
    if same_tarball_url(pin, url) {
        return Some(format!("{name}@{pin}"));
    }
    // Aliased tarball pins have the form `<real-package>@<url>` where `<url>` starts with http(s)://.
    let scheme_pos = pin.find("@https://").or_else(|| pin.find("@http://"))?;
    let pkg = &pin[..scheme_pos];
    let target_url = &pin[scheme_pos + 1..];
    (!pkg.is_empty() && same_tarball_url(target_url, url)).then(|| pin.to_owned())
}

fn pin_matches(name: &str, spec: Option<&str>, version: &str, reference: &str) -> bool {
    if let Some(url) = spec.filter(|s| s.starts_with("https://") || s.starts_with("http://")) {
        return tarball_snapshot_key(name, url, reference).is_some();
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
pub(crate) fn tarball_matches(
    document: &Value,
    name: &str,
    url: &str,
    reference: &str,
    entry: &Value,
) -> bool {
    let Some(snapshot_key) = tarball_snapshot_key(name, url, reference) else {
        return false;
    };
    let matches = |package: &Value| {
        package["resolution"]["tarball"]
            .as_str()
            .is_some_and(|tarball| same_tarball_url(tarball, url))
            && package["version"]
                .as_str()
                .is_some_and(|v| entry["version"] == v)
    };
    let packages = &document["packages"];
    packages
        .get(pin::package_key(&snapshot_key))
        .is_some_and(matches)
        || packages.get(&snapshot_key).is_some_and(matches)
}
