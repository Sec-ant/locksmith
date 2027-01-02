//! Keep every compatible importer pin and update only stale declarations.
use super::Evidence;
use crate::{
    LockfileError, Value, WorkspaceConfig, model::catalog, model::error::missing, model::graph,
    model::manifest, model::pin, model::schema, model::workspace_links::RecordedImporter, resolve,
};
use serde_json::{Map, json};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

pub(super) type TarballPins = BTreeMap<(String, String), Vec<(String, &'static str)>>;

pub(super) fn repair<'a>(
    doc: &'a Value,
    resolved_metadata: &resolve::metadata::ResolvedMetadata<'_>,
    evidence: &mut Evidence<'_>,
    effective_manifests: bool,
    tarball_pins: &mut TarballPins,
) -> Result<Cow<'a, Value>, LockfileError> {
    let context = evidence.context;
    let metadata = &resolved_metadata.document;
    let mut result = Cow::Borrowed(doc);
    let mut files = Cow::Borrowed(doc);
    let mut donor = None;
    let mut used_catalogs = BTreeSet::new();
    let links = crate::model::workspace_links::WorkspaceLinks::new(
        context.manifests,
        context.configuration,
    );
    let overrides = manifest::Overrides::new(metadata, context.configuration);
    let allow_importer_edit = |id: &str| {
        if !effective_manifests && context.configuration.resolution.has_pnpmfile() {
            return Err(missing(
                &["importers", id],
                "pnpmfile may transform this manifest; repairing its importer requires the effective declarations",
            ));
        }
        Ok(())
    };
    for id in graph::section(doc, "importers")
        .into_iter()
        .flat_map(|m| m.keys())
    {
        if !context.manifests.contains_key(id) {
            allow_importer_edit(id)?;
            result.to_mut()["importers"]
                .as_object_mut()
                .expect("importers")
                .remove(id);
        }
    }
    for (id, manifest) in context.manifests {
        if !manifest.is_object() {
            return Err(LockfileError::InvalidManifest(id.clone()));
        }
        let record = doc["importers"].get(id);
        let empty = json!({});
        let old = record.unwrap_or(&empty);
        if !old.is_object() {
            return Err(missing(&["importers", id], "expected an importer mapping"));
        }
        let mut desired = manifest::declarations(manifest, &overrides, id)?;
        let mut next = Cow::Borrowed(old);
        for group in schema::DEPENDENCY_GROUPS {
            if old.get(group).is_some_and(|g| !g.is_object()) {
                return Err(missing(
                    &["importers", id, group],
                    "expected a dependency mapping",
                ));
            }
        }
        let recorded = RecordedImporter::new(doc, id);
        let mut omitted = Vec::new();
        for (&name, &(group, ref spec)) in &desired {
            let declaration = links.classify(id, name, spec)?;
            let Some(source) = declaration.platform_evidence(group, &[doc], context.registry)
            else {
                omitted.push(name);
                continue;
            };
            let catalog = declaration.catalog();
            let range = declaration.effective();
            let prior = graph::prior_importer_pin(old, group, name);
            let mut recovered;
            let prior = if let Some(dep) = prior
                && schema::is_v13(doc)
                && spec.starts_with("workspace:")
                && dep["version"].as_str() == Some(spec.as_ref())
            {
                recovered = dep.clone();
                recovered["version"] = evidence
                    .injected_reference(doc, &declaration, group)?
                    .into();
                Some(&recovered)
            } else {
                prior
            };
            let pin = prior.and_then(|dep| dep["version"].as_str());
            let mut file_check = Ok(());
            let file = if let Some(v) = pin
                && !context.parents.is_empty()
                && pin::file_pin(name, v).is_some()
            {
                file_check = evidence.supply_file(&mut files, name, v);
                Some(RecordedImporter::new(&files, id))
            } else {
                None
            };
            let workspace_link = if pin.is_some_and(|v| v.starts_with("link:")) {
                declaration.resolve(group, source, [doc])?.into_link()
            } else {
                None
            };
            let tarball = catalog.is_some() && catalog::is_tarball_url(range);
            // Carry the validated catalog header version with the retained
            // reference. Link and tarball headers have separate semantics.
            let retained = prior.and_then(|dep| {
                let v = dep["version"].as_str()?;
                if let Some(accepted) = declaration.accepts_local_pin(
                    file.as_ref().unwrap_or(&recorded),
                    dep,
                    workspace_link.as_ref().map(|(link, _)| link.as_str()),
                ) {
                    return accepted.then_some((v, v));
                }
                if let Some(catalog) = catalog.filter(|_| tarball) {
                    return metadata["catalogs"][catalog][name]["version"]
                        .as_str()
                        .filter(|version| {
                            catalog::tarball_record_matches(doc, name, range, v, version)
                                != Some(false)
                        })
                        .map(|version| (v, version));
                }
                let recorded = dep["specifier"].as_str();
                if let Some(catalog) = catalog {
                    resolved_metadata
                        .catalog(catalog, name)
                        .expect("configured catalog")
                        .retained_version(&files, name, spec, v, recorded, context.configuration)
                        .map(|version| (v, version))
                } else {
                    pin::retains_declared_release(
                        name,
                        spec,
                        range,
                        v,
                        recorded,
                        context.configuration,
                    )
                    .then_some((v, v))
                }
            });
            let header = retained.map(|(_, version)| version);
            let retained = retained.map(|(reference, _)| reference);
            let dangling = retained
                .filter(|pin| pin.contains('('))
                .and_then(pin::SnapshotLocator::from_raw)
                .map(|pin| graph::repair_snapshot_key(name, pin, &files))
                .filter(|key| {
                    files["packages"].get(key.package().as_str()).is_some()
                        && files["snapshots"].get(key.as_str()).is_none()
                        && context.parents.iter().flatten().all(|(lock, _)| {
                            lock.project()
                                .and_then(|p| p["snapshots"].get(key.as_str()))
                                .is_none()
                        })
                });
            let (source, version) = match retained {
                Some(v) if dangling.is_none() => (files.as_ref(), v),
                _ => {
                    // A contextual solve can replace a stale file. If that
                    // fallback is unavailable, report the actual conflict.
                    if !evidence.can_resolve() {
                        file_check?;
                    }
                    let source = evidence.resolved(doc, &mut donor)?;
                    let selected = source.pin(id, group, name)?;
                    if let Some(old) = dangling
                        && selected.instance_of(old.package()).is_none()
                    {
                        return Err(missing(
                            &["importers", id, group, name],
                            "no peer instance for the retained release",
                        ));
                    }
                    evidence.select_root(name, selected)?;
                    (source.document(), *selected.reference())
                }
            };
            if let Some(catalog) = catalog {
                used_catalogs.insert((catalog.to_owned(), name.to_owned()));
                let specifier = resolved_metadata
                    .catalog(catalog, name)
                    .expect("configured catalog");
                // Native writers recorded directory headers before frozen
                // installs began checking them. Preserve this evidence on
                // every runner, including a legacy member release.
                if let Some(local) =
                    catalog::local_consumer(source, id, name, version, Some(specifier))
                    && (context
                        .configuration
                        .runner_semantics()
                        .checks_catalog_link()
                        || !version.starts_with("link:"))
                {
                    // A retained local consumer needs no new header.
                    let current = result["catalogs"][catalog].get(name);
                    if current.map_or(retained.is_none(), |entry| !local.fits(specifier, entry)) {
                        result.to_mut()["catalogs"][catalog][name] =
                            json!({"specifier":range, "version":local.version(range)});
                    }
                } else {
                    update_catalog(
                        &mut result,
                        resolved_metadata,
                        context,
                        catalog,
                        name,
                        range,
                        header,
                        workspace_link.as_ref(),
                    )?;
                }
            }
            if let Some(catalog) = catalog.filter(|_| tarball && !version.starts_with("link:")) {
                tarball_pins
                    .entry((catalog.into(), name.into()))
                    .or_default()
                    .push((id.clone(), group));
            }
            if old[group][name]["specifier"].as_str() != Some(spec.as_ref())
                || old[group][name]["version"].as_str() != Some(version)
            {
                let mut dep = prior.cloned().unwrap_or_else(|| json!({}));
                if !dep.is_object() {
                    return Err(missing(
                        &["importers", id, group, name],
                        "expected a dependency mapping",
                    ));
                }
                dep["specifier"] = json!(spec);
                dep["version"] = json!(version);
                next.to_mut()[group][name] = dep;
            }
        }
        for name in omitted {
            desired.remove(name);
        }
        for group in schema::DEPENDENCY_GROUPS {
            for key in graph::section(old, group)
                .into_iter()
                .flat_map(|m| m.keys())
            {
                if desired.get(key.as_str()).is_none_or(|(g, _)| *g != group) {
                    graph::remove_from_section(next.to_mut(), group, key);
                }
            }
        }
        let meta = manifest::dependencies_meta(id, manifest, old, &desired, &overrides)?;
        for (key, value) in [
            (
                "dependenciesMeta",
                meta.as_deref()
                    .filter(|m| !m.as_object().is_some_and(Map::is_empty)),
            ),
            (
                "linkDirectory",
                manifest::link_directory(manifest, context.configuration),
            ),
            (
                "publishDirectory",
                manifest["publishConfig"].get("directory"),
            ),
        ] {
            if old.get(key) != value {
                match value {
                    Some(v) => next.to_mut()[key] = v.clone(),
                    None => {
                        next.to_mut().as_object_mut().unwrap().remove(key);
                    }
                }
            }
        }
        if record.is_none() || matches!(next, Cow::Owned(_)) {
            allow_importer_edit(id)?;
            result.to_mut()["importers"][id] = next.into_owned();
        }
    }
    prune_catalogs(doc, &mut result, context, &used_catalogs)?;
    if let Cow::Owned(project) = &mut result {
        catalog::record_linked_catalogs(project, context.configuration, None);
    }
    Ok(result)
}

/// Derive optionality for newly materialized records below new optional
/// pins. Retained records keep pnpm's existing path annotations.
pub(super) fn refresh_optional_pins(
    original: &Value,
    project: &mut Value,
) -> Result<(), LockfileError> {
    let mut pins = Vec::new();
    for (id, importer) in graph::section(project, "importers").into_iter().flatten() {
        let group = "optionalDependencies";
        for (name, dep) in graph::section(importer, group).into_iter().flatten() {
            if dep["version"] != original["importers"][id][group][name]["version"]
                && let Some(locator) = dep["version"]
                    .as_str()
                    .and_then(pin::SnapshotLocator::from_raw)
            {
                pins.push((name.as_str(), locator));
            }
        }
    }
    if !pins.is_empty() {
        let affected: std::collections::HashSet<_> =
            graph::reachable_from_references(project, pins, None)
                .into_iter()
                .filter(|key| original["snapshots"].get(key.as_str()).is_none())
                .map(|key| key.into_str().to_owned())
                .collect();
        if !affected.is_empty() {
            graph::refresh_optional_in(project, Some(&affected))?;
        }
    }
    Ok(())
}

// A missing package can leave multiple provisional catalog versions. Select one
// header against all its consumers once their package records have been restored.
pub(super) fn check_tarballs(
    result: &mut Cow<'_, Value>,
    context: &super::ParentSlots<'_>,
    pins: TarballPins,
) -> Result<(), LockfileError> {
    for ((catalog, name), consumers) in pins {
        let url = &context.configuration.catalogs[&catalog][&name];
        let matches = |entry: &Value| {
            catalog::entry_version(url, entry, Some(context.configuration)).is_some_and(|version| {
                consumers.iter().all(|(id, group)| {
                    result["importers"][id][*group][&name]["version"]
                        .as_str()
                        .is_some_and(|pin| {
                            catalog::tarball_record_matches(result, &name, url, pin, version)
                                == Some(true)
                        })
                })
            })
        };
        if matches(&result["catalogs"][&catalog][&name]) {
            continue;
        }
        let entry = context
            .parents
            .iter()
            .flatten()
            .filter_map(|(lock, _)| lock.project()?["catalogs"][&catalog].get(&name))
            .find(|entry| matches(entry))
            .ok_or_else(|| {
                missing(
                    &["catalogs", &catalog, &name],
                    "locked tarball does not match the catalog URL and version",
                )
            })?;
        result.to_mut()["catalogs"][&catalog][&name] = entry.clone();
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn update_catalog(
    result: &mut Cow<'_, Value>,
    resolved_metadata: &resolve::metadata::ResolvedMetadata<'_>,
    context: &super::ParentSlots<'_>,
    catalog: &str,
    name: &str,
    range: &str,
    retained: Option<&str>,
    workspace_link: Option<&(String, Option<&Value>)>,
) -> Result<(), LockfileError> {
    // pnpm accepts a satisfied importer even when the lock contains
    // no snapshot for this catalog entry.
    let config = context.configuration;
    let metadata = &resolved_metadata.document;
    let interpreted = resolved_metadata
        .catalog(catalog, name)
        .expect("configured catalog");
    let current = result["catalogs"][catalog].get(name);
    let entry_fits = |entry: &Value| {
        if workspace_link.is_some() {
            interpreted.link_entry_fits(entry)
        } else {
            interpreted.entry_version(entry).is_some()
        }
    };
    let tarball = catalog::is_tarball_url(range);
    let needs_entry = match current {
        Some(entry) => {
            !entry_fits(entry)
                || if tarball {
                    metadata["catalogs"][catalog][name]
                        .get("version")
                        .is_some_and(|v| v != &entry["version"])
                } else {
                    retained.is_none()
                }
        }
        None => tarball || retained.is_none(),
    };
    if needs_entry {
        let proposed = metadata["catalogs"][catalog].get(name);
        let entry = if let Some(entry) = proposed.filter(|e| entry_fits(e)) {
            entry.clone()
        } else if let Some(version) = retained.filter(|_| !tarball) {
            let version = if let Some((_, pkg)) = workspace_link {
                pkg.and_then(|p| p["version"].as_str())
                    .filter(|v| interpreted.version_fits(v, true))
                    .unwrap_or(range)
            } else {
                version
            };
            json!({"specifier":range,"version":version})
        } else {
            return Err(resolve::published::need_publication(
                &["catalogs", catalog, name],
                interpreted.registry_request(name),
                config,
                context.registry,
                "missing catalog resolution".into(),
            ));
        };
        if current != Some(&entry) {
            result.to_mut()["catalogs"][catalog][name] = entry;
        }
    }
    Ok(())
}

/// A compatible cached version can survive a declaration change only if the
/// runner also accepts it with the final consumers' recorded releases.
pub(super) fn restore_catalog_releases(
    result: &mut Cow<'_, Value>,
    metadata: &resolve::metadata::ResolvedMetadata<'_>,
    config: &WorkspaceConfig,
) -> Result<(), LockfileError> {
    if !config.runner_semantics().checks_catalog_release(false) || result.get("catalogs").is_none()
    {
        return Ok(());
    }
    let mut updates = Vec::new();
    for ((slot, name), consumers) in catalog::consumers(result) {
        let Some(entry) = result["catalogs"][slot].get(name) else {
            continue;
        };
        let spec = metadata.catalog(slot, name).expect("configured catalog");
        let mut releases = consumers.iter().filter_map(|(id, _, dep)| {
            let pin = dep["version"].as_str().expect("repaired importer");
            if config.runner_semantics().checks_catalog_link()
                && let Some(local) = catalog::local_consumer(result, id, name, pin, Some(spec))
            {
                return Some(local.version(spec.declared()));
            }
            spec.shared_registry_release(name, pin)
        });
        let Some(release) = releases.next() else {
            continue;
        };
        if releases.any(|other| other != release) {
            return Err(missing(
                &["catalogs", slot, name],
                "importers require different catalog versions",
            ));
        }
        if entry["version"] != release {
            updates.push((slot.to_owned(), name.to_owned(), release.to_owned()));
        }
    }
    for (slot, name, release) in updates {
        result.to_mut()["catalogs"][slot][name]["version"] = release.into();
    }
    Ok(())
}

fn prune_catalogs(
    doc: &Value,
    result: &mut Cow<'_, Value>,
    context: &super::ParentSlots<'_>,
    used_catalogs: &BTreeSet<(String, String)>,
) -> Result<(), LockfileError> {
    // pnpm compares every catalog snapshot in the lock with the workspace,
    // including entries left behind by a removed importer.
    for (catalog, entries) in graph::section(doc, "catalogs").into_iter().flatten() {
        for (name, entry) in entries
            .as_object()
            .ok_or_else(|| missing(&["catalogs", catalog], "expected a catalog mapping"))?
        {
            if !used_catalogs.contains(&(catalog.clone(), name.clone()))
                && context
                    .configuration
                    .catalogs
                    .get(catalog)
                    .and_then(|m| m.get(name))
                    .is_none_or(|r| {
                        let (target, _) = context.configuration.registry_request(name, r);
                        !(catalog_fits(r, entry, context.configuration)
                            || catalog::link_entry_fits(r, entry, Some(context.configuration))
                                && context
                                    .manifests
                                    .values()
                                    .any(|m| m["name"].as_str() == Some(target)))
                    })
            {
                let doc = result.to_mut();
                if let Some(catalogs) = doc.get_mut("catalogs") {
                    graph::remove_from_section(catalogs, catalog, name);
                    if catalogs.as_object().is_some_and(Map::is_empty) {
                        doc.as_object_mut().unwrap().remove("catalogs");
                    }
                }
            }
        }
    }
    Ok(())
}

fn catalog_fits(spec: &str, entry: &Value, config: &WorkspaceConfig) -> bool {
    catalog::entry_version(spec, entry, Some(config)).is_some()
}
