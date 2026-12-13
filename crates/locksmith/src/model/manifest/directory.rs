//! v13 stores the declarations of installed directories alongside the
//! selected pins. A range edit can leave a valid pin but stale inputs.
use super::{LockfileError, Overrides, Value, mismatch, runtime_dependencies, schema};
use serde_json::json;
use std::collections::BTreeSet;

pub(crate) fn check_directory(
    id: &str,
    manifest: &Value,
    package: &Value,
    overrides: &Overrides<'_>,
    lockfile_dir: Option<&std::path::Path>,
) -> Result<(), LockfileError> {
    let declared = specifiers(id, manifest, package, overrides, lockfile_dir)?;
    let (peers, meta) = peer_declarations(id, manifest, overrides)?;
    let empty = json!({});
    for (field, expected) in [
        ("specifiers", declared),
        ("peerDependencies", peers),
        ("peerDependenciesMeta", meta),
    ] {
        if package.get(field).unwrap_or(&empty) != &expected {
            return Err(mismatch(
                id,
                "workspace",
                format!("directory package {field} differs"),
            ));
        }
    }
    Ok(())
}

fn specifiers(
    id: &str,
    manifest: &Value,
    package: &Value,
    overrides: &Overrides<'_>,
    lockfile_dir: Option<&std::path::Path>,
) -> Result<Value, LockfileError> {
    let bundled = ["bundledDependencies", "bundleDependencies"]
        .into_iter()
        .find_map(|key| manifest.get(key).filter(|v| !v.is_null()));
    let mut declared = json!({});
    let mut injected = BTreeSet::new();
    // A duplicate moves to the optional group but keeps the production spec.
    for group in ["optionalDependencies", "dependencies"] {
        for (name, value) in schema::section(manifest, group).into_iter().flatten() {
            if bundled.is_some_and(|list| {
                (list == true && manifest["dependencies"].get(name).is_some())
                    || list
                        .as_array()
                        .is_some_and(|items| items.iter().any(|v| v == name))
            }) {
                continue;
            }
            let spec = value
                .as_str()
                .ok_or_else(|| LockfileError::InvalidManifest(id.into()))?;
            let replacement = overrides.select(manifest, name, spec, Some(group))?;
            let effective = if let Some(value) = replacement {
                let Some(replaced) = overrides.resolve(id, name, value)? else {
                    continue;
                };
                replaced
            } else {
                std::borrow::Cow::Borrowed(spec)
            };
            let target = if manifest["optionalDependencies"].get(name).is_some() {
                "optionalDependencies"
            } else {
                group
            };
            let recorded = &package["specifiers"][target][name];
            // pnpm can record a workspace-relative override as an absolute path.
            let same_override = replacement.is_some_and(|raw| {
                ["file:", "link:"].iter().any(|&prefix| {
                    let Some((a, b)) = raw
                        .strip_prefix(prefix)
                        .zip(recorded.as_str().and_then(|p| p.strip_prefix(prefix)))
                    else {
                        return false;
                    };
                    super::super::workspace_links::same_file_target(
                        a,
                        b,
                        lockfile_dir.map(|lockfile_dir| crate::FileRoots {
                            lockfile_dir,
                            home_dir: None,
                        }),
                    )
                })
            });
            declared[target][name] = if same_override {
                recorded.clone()
            } else {
                effective.as_ref().into()
            };
            if manifest["dependenciesMeta"][name]["injected"] == true {
                injected.insert(name);
            }
        }
    }
    if !injected.is_empty() {
        declared["injected"] = json!(injected);
    }
    for (name, spec) in runtime_dependencies(manifest, "dependencies") {
        declared["dependencies"][name] = spec.into();
    }
    Ok(declared)
}

fn peer_declarations(
    id: &str,
    manifest: &Value,
    overrides: &Overrides<'_>,
) -> Result<(Value, Value), LockfileError> {
    let mut peers = json!({});
    let mut meta = json!({});
    // pnpm adds missing type peers before it applies overrides. Optional
    // metadata alone declares a "*" peer but does not trigger a types peer.
    if overrides.document["settings"]["addMissingPeerTypes"] == true {
        for name in schema::section(manifest, "peerDependencies")
            .into_iter()
            .flat_map(|p| p.keys())
        {
            if name.starts_with("@types/") {
                continue;
            }
            let types = format!(
                "@types/{}",
                name.trim_start_matches('@').replacen('/', "__", 1)
            );
            if ![
                "dependencies",
                "optionalDependencies",
                "peerDependencies",
                "peerDependenciesMeta",
            ]
            .iter()
            .any(|&group| manifest[group].get(&types).is_some())
            {
                peers[&types] = "*".into();
                meta[&types] = json!({"optional":true});
            }
        }
    }
    let names = ["peerDependencies", "peerDependenciesMeta"]
        .into_iter()
        .filter_map(|g| schema::section(manifest, g))
        .flat_map(|m| m.keys())
        .collect::<BTreeSet<_>>();
    for name in names {
        if manifest["name"] == *name || manifest["optionalDependencies"].get(name).is_some() {
            continue;
        }
        let optional = manifest["peerDependenciesMeta"][name]["optional"] == true;
        let Some(spec) = manifest["peerDependencies"][name]
            .as_str()
            .or(optional.then_some("*"))
        else {
            continue;
        };
        let Some(range) = overrides.apply(manifest, id, name, spec, Some("peerDependencies"))?
        else {
            continue;
        };
        // Alias and link overrides change the chosen provider, while a
        // registry range changes the peer declaration itself.
        peers[name] = if super::valid_peer_range(&range, overrides.config) {
            range.as_ref()
        } else {
            spec
        }
        .into();
        if optional {
            meta[name] = json!({"optional":true});
        }
    }
    Ok((peers, meta))
}
