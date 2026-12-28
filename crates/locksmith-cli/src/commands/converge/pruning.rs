//! pnpm can remove unused rules as a side effect of writing the candidate.
use crate::status::Result;
use locksmith::Lockfile;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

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
        } else if field == "allowBuilds"
            && !rule.is_boolean()
            && rule != "set this to true or false"
        {
            return None;
        }
        removed.push(key.as_str());
    }
    (!removed.is_empty()).then_some(removed)
}

fn name(key: &str) -> &str {
    let start = usize::from(key.starts_with('@'));
    key[start..]
        .split_once('@')
        .map_or(key, |(name, _)| &key[..start + name.len()])
}

/// pnpm 12.31 prunes permissions by package name, even for versioned
/// selectors. Workspace members and linked aliases count without snapshots.
pub(super) fn check_permissions(
    removed: &BTreeSet<&str>,
    lock: &Lockfile,
    members: &BTreeMap<String, Value>,
) -> Result<()> {
    if removed.is_empty() {
        return Ok(());
    }
    let names: BTreeSet<_> = removed.iter().map(|key| name(key)).collect();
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
            check(record["name"].as_str().unwrap_or_else(|| name(key)))?;
        }
        for importer in doc["importers"]
            .as_object()
            .into_iter()
            .flat_map(|m| m.values())
        {
            for group in ["dependencies", "devDependencies", "optionalDependencies"] {
                for (alias, pin) in importer[group].as_object().into_iter().flatten() {
                    if pin["version"]
                        .as_str()
                        .is_some_and(|v| v.starts_with("link:"))
                    {
                        check(alias)?;
                    }
                }
            }
        }
    }
    Ok(())
}
