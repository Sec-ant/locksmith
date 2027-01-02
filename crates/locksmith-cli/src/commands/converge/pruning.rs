//! pnpm can remove unused rules as a side effect of writing the candidate.
use crate::{status::Result, workspace::linked::WorkingTarget};
use locksmith::{Lockfile, LockfileError};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

// A grouped section retains its policy and an empty rules map. A flat
// section can disappear when its last entry is pruned.
pub(super) fn removed<'a>(before: &'a Value, after: &Value, field: &str) -> Option<Vec<&'a str>> {
    let patches = field == "patchedDependencies";
    if !patches
        && (before["permissions"]["unused"] != "prune" || after["permissions"]["unused"] != "prune")
    {
        return None;
    }
    let old = &before[field];
    let new = &after[field];
    let grouped = field != "allowBuilds" && old["rules"].is_object();
    let (rules, kept) = if grouped {
        if old["unused"] != new["unused"] || !new["rules"].is_object() {
            return None;
        }
        (&old["rules"], &new["rules"])
    } else {
        (old, new)
    };
    let entries = rules.as_object()?;
    if !kept.is_null()
        && !kept
            .as_object()?
            .iter()
            .all(|(name, rule)| entries.get(name) == Some(rule))
    {
        return None;
    }
    let mut removed = Vec::new();
    for (key, rule) in entries {
        if kept.get(key).is_some() {
            continue;
        }
        if patches {
            let policy = rule
                .get("unused")
                .or_else(|| grouped.then(|| &old["unused"]));
            if policy? != "prune" {
                return None;
            }
            removed.push(key.as_str());
        } else {
            if field == "allowBuilds" && !rule.is_boolean() && rule != "set this to true or false" {
                return None;
            }
            removed.push(permission_package(key)?);
        }
    }
    (!removed.is_empty()).then_some(removed)
}

fn name(key: &str) -> &str {
    let start = usize::from(key.starts_with('@'));
    key[start..]
        .split_once('@')
        .map_or(key, |(name, _)| &key[..start + name.len()])
}

/// The absence of a URL or a hashless Git selector from a package name
/// index says nothing about whether its permission is still in use.
fn permission_package(key: &str) -> Option<&str> {
    if let Some(tool) = key.strip_prefix("crate:") {
        return (tool.len() <= 64
            && tool.starts_with(|c: char| c.is_ascii_alphabetic())
            && tool
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')))
        .then_some(key);
    }
    if !key.contains('#') && (key.starts_with("git+") || key.contains("@git+")) {
        return None;
    }
    let package = name(key);
    (!package.is_empty() && !package.contains(':') && &key[package.len()..] != "@")
        .then_some(package)
}

/// pnpm 12.31 prunes permissions by package name, even for versioned
/// selectors. Workspace members and direct links count without package
/// records. A link only in a snapshot does not keep either name in use.
pub(super) fn check_permissions(
    names: &BTreeSet<&str>,
    lock: &Lockfile,
    members: &BTreeMap<String, Value>,
    read_link: impl Fn(&str) -> std::result::Result<WorkingTarget, LockfileError>,
) -> Result<()> {
    if names.is_empty() {
        return Ok(());
    }
    let check = |package: &str| -> Result<()> {
        if names.contains(package) {
            return Err(format!(
                "removed permission for {package} is retained by pnpm while the package is present"
            )
            .into());
        }
        Ok(())
    };
    for manifest in members.values() {
        if let Some(package) = manifest["name"].as_str() {
            check(package)?;
        }
    }
    for doc in [lock.project(), lock.environment()].into_iter().flatten() {
        for (key, record) in doc["packages"].as_object().into_iter().flatten() {
            let package = name(key);
            check(record["name"].as_str().unwrap_or(package))?;
            if key[package.len()..].starts_with("@crate:") {
                check(&format!("crate:{package}"))?;
            }
        }
        for (id, importer) in doc["importers"].as_object().into_iter().flatten() {
            for group in ["dependencies", "devDependencies", "optionalDependencies"] {
                for (alias, pin) in importer[group].as_object().into_iter().flatten() {
                    let Some(path) = pin["version"]
                        .as_str()
                        .and_then(|v| v.strip_prefix("link:"))
                    else {
                        continue;
                    };
                    // The alias always counts. A manifest can establish a
                    // second name only within the authorized workspace.
                    check(alias)?;
                    let target = Path::new(id).join(path);
                    if let WorkingTarget::Package(manifest) =
                        read_link(target.to_str().expect("UTF-8 importer and link"))?
                        && let Some(name) = manifest["name"].as_str()
                    {
                        check(name)?;
                    }
                }
            }
        }
    }
    Ok(())
}
