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
    workspace: &crate::model::workspace_links::FrozenWorkspace<'_>,
) -> Result<(), LockfileError> {
    for group in [
        "dependencies",
        "optionalDependencies",
        "peerDependencies",
        "dependenciesMeta",
        "peerDependenciesMeta",
    ] {
        if manifest
            .get(group)
            .is_some_and(|section| !section.is_object())
        {
            return Err(LockfileError::InvalidManifest(id.into()));
        }
    }
    let mut declared = directory_specifiers(id, manifest, package, overrides, lockfile_dir)?;
    if overrides
        .config
        .runner_semantics()
        .v13_directory_pins_only()
    {
        // 12.19 stores the selected pins, without input ranges. Check each
        // once, after optional duplicates and overrides have been resolved.
        for group in ["dependencies", "optionalDependencies"] {
            for (name, spec) in declared
                .get_mut(group)
                .and_then(Value::as_object_mut)
                .into_iter()
                .flatten()
            {
                let effective = spec.as_str().expect("effective directory selector");
                let Some(pin) = package["specifiers"][group][name].as_str() else {
                    return Err(mismatch(
                        id,
                        "workspace",
                        format!("missing directory pin for {name}"),
                    ));
                };
                if !workspace.directory_pin_matches(
                    overrides.document,
                    id,
                    name,
                    effective,
                    pin,
                    lockfile_dir,
                )? {
                    return Err(mismatch(
                        id,
                        "workspace",
                        format!(
                            "{name}: snapshot pin {pin} does not satisfy {effective} declared in {id}"
                        ),
                    ));
                }
                *spec = pin.into();
            }
        }
    }
    let (peers, meta) =
        peer_declarations(id, manifest, &declared["optionalDependencies"], overrides)?;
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

pub(crate) fn directory_specifiers(
    id: &str,
    manifest: &Value,
    package: &Value,
    overrides: &Overrides<'_>,
    lockfile_dir: Option<&std::path::Path>,
) -> Result<Value, LockfileError> {
    let bundled = ["bundledDependencies", "bundleDependencies"]
        .into_iter()
        .find_map(|key| manifest.get(key).filter(|v| !v.is_null()));
    let ignores_optional = overrides.optional_exclusion()?;
    let mut declared = json!({});
    let mut injected = BTreeSet::new();
    let pins_only = overrides
        .config
        .runner_semantics()
        .v13_directory_pins_only();
    // A duplicate moves to the optional group but keeps the production spec.
    for group in ["optionalDependencies", "dependencies"] {
        for (name, value) in schema::section(manifest, group).into_iter().flatten() {
            let optional = manifest["optionalDependencies"].get(name).is_some();
            // Process optional declarations first. Only a surviving duplicate
            // can take its production specifier.
            if optional
                && (ignores_optional(name)
                    || group == "dependencies"
                        && declared["optionalDependencies"].get(name).is_none())
            {
                continue;
            }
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
                    // An explicit runtime pin can be removed by an override.
                    // pnpm then synthesizes it again from engines.runtime.
                    if let Some((_, runtime)) = super::downloaded_runtimes(manifest, group)
                        .find(|(runtime, _)| *runtime == name)
                    {
                        declared[group][name] = runtime.into();
                    }
                    continue;
                };
                replaced
            } else {
                std::borrow::Cow::Borrowed(spec)
            };
            let target = if optional {
                "optionalDependencies"
            } else {
                group
            };
            let recorded = &package["specifiers"][target][name];
            // A peer can shadow a declared child without leaving an
            // ordinary pin in the original 12.19 encoding.
            if pins_only && recorded.is_null() && package["peerDependencies"].get(name).is_some() {
                continue;
            }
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
            if !pins_only && manifest["dependenciesMeta"][name]["injected"] == true {
                injected.insert(name);
            }
        }
    }
    let recorded = &package["specifiers"];
    if recorded.get("manifestSource").is_some() || recorded.get("dependenciesMeta").is_some() {
        // Before 12.22 pnpm compared the full metadata map and retained
        // the source it used to read this particular directory.
        if let Some(source) = recorded.get("manifestSource") {
            declared["manifestSource"] = source.clone();
        }
        if let Some(meta) = manifest.get("dependenciesMeta") {
            declared["dependenciesMeta"] = meta.clone();
        }
    } else if !injected.is_empty() {
        declared["injected"] = json!(injected);
    }
    for (name, spec) in runtime_dependencies(manifest, "dependencies") {
        let resolved = overrides.apply(manifest, id, name, &spec, Some("dependencies"))?;
        // pnpm re-reads engines.runtime after applying overrides. A removal
        // leaves the engine declaration in effect, a replacement takes priority.
        declared["dependencies"][name] = resolved.as_deref().unwrap_or(&spec).into();
    }
    Ok(declared)
}

fn peer_declarations(
    id: &str,
    manifest: &Value,
    effective_optional: &Value,
    overrides: &Overrides<'_>,
) -> Result<(Value, Value), LockfileError> {
    let mut peers = json!({});
    let mut meta = json!({});
    let mut generated = Vec::new();
    // pnpm adds missing type peers before it applies overrides. Optional
    // metadata alone declares a "*" peer but does not trigger a types peer.
    if overrides.document["settings"]["addMissingPeerTypes"] == true {
        for name in schema::section(manifest, "peerDependencies")
            .into_iter()
            .flat_map(|p| p.keys())
        {
            let Some(types) = super::types_peer_name(name) else {
                continue;
            };
            if ![
                "dependencies",
                "optionalDependencies",
                "peerDependencies",
                "peerDependenciesMeta",
            ]
            .iter()
            .any(|&group| manifest[group].get(&types).is_some())
            {
                generated.push(types);
            }
        }
    }
    let names = ["peerDependencies", "peerDependenciesMeta"]
        .into_iter()
        .filter_map(|g| schema::section(manifest, g))
        .flat_map(|m| m.keys())
        .collect::<BTreeSet<_>>();
    for (name, is_generated) in names
        .into_iter()
        .map(|n| (n, false))
        .chain(generated.iter().map(|n| (n, true)))
    {
        if manifest["name"] == *name || effective_optional.get(name).is_some() {
            continue;
        }
        let optional = is_generated || manifest["peerDependenciesMeta"][name]["optional"] == true;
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
