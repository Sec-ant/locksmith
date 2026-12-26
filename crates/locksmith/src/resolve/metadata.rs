//! Construct and check project-wide settings, catalogs, checksums and patch records.
use super::MergeContext;
use crate::model::error::missing;
use crate::{
    LockfileError, Value, WorkspaceConfig, model::catalog, model::graph, model::manifest,
    model::patch, model::pin, model::schema,
};
use serde_json::json;

pub(crate) fn check_transitive_file_overrides(
    doc: &Value,
    config: &WorkspaceConfig,
    registry: Option<&crate::RegistryMetadata>,
    lockfile_dir: Option<&std::path::Path>,
    patches: Option<&std::collections::BTreeMap<String, String>>,
) -> Result<(), LockfileError> {
    if lockfile_dir.is_some_and(|dir| !dir.is_absolute()) {
        return Err(LockfileError::InvalidDocument(
            "lockfile directory must be absolute".into(),
        ));
    }
    // Runners that check drive-like overrides do not expand transitive ~/ paths.
    let roots = lockfile_dir.map(|lockfile_dir| crate::FileRoots {
        lockfile_dir,
        home_dir: None,
    });
    // Only competing overrides can require publication evidence. Defer hashing
    // patch contents until such a declaration is actually needed.
    let checked = std::cell::OnceCell::new();
    manifest::check_transitive_file_overrides(doc, config, roots, |rules, key, group, name| {
        super::published::frozen_file_declaration(
            registry,
            rules,
            &doc["packages"][pin::package_key(key)],
            key,
            group,
            name,
            checked
                .get_or_init(|| patch::ManifestNeutralPatches::from_recorded(config, patches, doc)),
        )
    })
}

pub(super) fn check_merge_settings(
    doc: &Value,
    config: &WorkspaceConfig,
) -> Result<(), LockfileError> {
    if doc.get("settings").is_some_and(|value| !value.is_object()) {
        return Err(missing(&["settings"], "expected mapping"));
    }
    if config.runner_semantics().checks_all_merge_settings() {
        config.check_recorded_settings(doc)?;
    } else {
        config.check_recorded_peer_suffix(doc)?;
    }
    if let Some(field) = config.frozen_settings_mismatch(doc) {
        return Err(missing(
            &["settings", field],
            "lockfile setting differs from the workspace; regenerate the lockfile with pnpm",
        ));
    }
    Ok(())
}

pub(crate) fn check_repair_configuration(
    doc: &Value,
    metadata: &Value,
    cfg: &WorkspaceConfig,
) -> Result<(), LockfileError> {
    let mismatch = |field| {
        missing(
            &[field],
            "workspace configuration differs from the lock; its effects extend beyond a broken record",
        )
    };
    if cfg.read_lock_settings(doc)? != cfg.read_lock_settings(metadata)? {
        return Err(mismatch("settings"));
    }
    cfg.check_recorded_settings(doc)?;
    if !manifest::same_overrides(doc, metadata) {
        return Err(mismatch("overrides"));
    }
    if !patch::records_match(doc, metadata.get("patchedDependencies")) {
        return Err(mismatch("patchedDependencies"));
    }
    if !crate::model::checksum::extensions_match(
        cfg,
        doc.get("packageExtensionsChecksum")
            .filter(|hash| hash.is_string()),
    ) {
        return Err(mismatch("packageExtensionsChecksum"));
    }
    if !cfg.matches_pnpmfile(doc.get("pnpmfileChecksum")) {
        return Err(mismatch("pnpmfileChecksum"));
    }
    if !cfg.matches_optional_header_for_repair(doc)? {
        return Err(mismatch("ignoredOptionalDependencies"));
    }
    Ok(())
}

/// The final catalog interpretation is retained alongside the serialized
/// headers. Selection must not infer the registry package again from YAML.
#[derive(Default)]
pub(super) struct CatalogInterpretations<'a> {
    entries: std::collections::BTreeMap<(&'a str, &'a str), catalog::CatalogSpecifier<'a, 'a>>,
    requested: std::collections::BTreeSet<(&'a str, &'a str)>,
}

impl<'a> CatalogInterpretations<'a> {
    fn get(&self, name: &str, specifier: &str) -> Option<catalog::CatalogSpecifier<'a, 'a>> {
        let catalog = schema::catalog_name(specifier)?;
        self.entries.get(&(catalog, name)).copied()
    }

    /// Some runners allow a catalog consumer's qualified alias to differ
    /// from the header. Only a recorded importer can witness that selection.
    pub(super) fn keeps_consumer(
        &self,
        name: &str,
        specifier: &str,
        reference: &str,
        metadata: &Value,
        source: &Value,
    ) -> bool {
        schema::catalog_name(specifier).is_some_and(|slot| {
            self.requested.contains(&(slot, name))
                && self.entries[&(slot, name)].consumer_fits(
                    source,
                    name,
                    reference,
                    metadata["catalogs"][slot].get(name),
                )
        })
    }

    pub(super) fn target_range<'b>(
        &'b self,
        name: &'b str,
        specifier: &'b str,
        config: &'b WorkspaceConfig,
    ) -> Option<(&'b str, &'b str)> {
        if schema::catalog_name(specifier).is_some() {
            return self
                .get(name, specifier)
                .map(|spec| spec.target_range(name));
        }
        Some(config.registry_request(name, specifier))
    }

    pub(super) fn accepts_pin_from(
        &self,
        name: &str,
        specifier: &str,
        reference: &str,
        metadata: &Value,
        source: &Value,
        config: &WorkspaceConfig,
    ) -> bool {
        if let Some(catalog) = schema::catalog_name(specifier) {
            return self.get(name, specifier).is_some_and(|interpreted| {
                interpreted.matches_header_pin(
                    source,
                    name,
                    &metadata["catalogs"][catalog][name],
                    reference,
                )
            });
        }
        catalog::accepts_pin_from(name, specifier, reference, metadata, source, config)
    }

    pub(super) fn registry_request(
        &self,
        name: &str,
        specifier: &str,
        config: &WorkspaceConfig,
    ) -> Option<crate::RegistryRequest> {
        if schema::catalog_name(specifier).is_some() {
            return self.get(name, specifier)?.registry_request(name);
        }
        crate::RegistryRequest::version(
            name,
            config.registry_specifier(specifier),
            config.runner_semantics(),
        )
    }
}

pub(crate) struct ResolvedMetadata<'a> {
    pub(crate) document: Value,
    pub(super) catalogs: CatalogInterpretations<'a>,
}

impl<'a> ResolvedMetadata<'a> {
    pub(crate) fn catalog(
        &self,
        catalog: &str,
        name: &str,
    ) -> Option<catalog::CatalogSpecifier<'a, 'a>> {
        self.catalogs.entries.get(&(catalog, name)).copied()
    }
}

pub(crate) fn resolve<'a>(
    docs: [&Value; 3],
    order: [usize; 3],
    settings_source: usize,
    context: &MergeContext<'a>,
    keep_installed: Option<&std::collections::BTreeSet<(String, String)>>,
) -> Result<ResolvedMetadata<'a>, LockfileError> {
    let structural = [
        "importers",
        "packages",
        "snapshots",
        "catalogs",
        "overrides",
        "patchedDependencies",
        "time",
    ];
    let mut output = Value::Object(
        docs[order[0]]
            .as_object()
            .expect("parsed document")
            .iter()
            .filter(|(field, _)| !structural.contains(&field.as_str()))
            .map(|(field, value)| (field.clone(), value.clone()))
            .collect(),
    );
    let config = context.configuration;
    if settings_source != order[0] {
        output["lockfileVersion"] = docs[settings_source]["lockfileVersion"].clone();
        output["settings"] = docs[settings_source]
            .get("settings")
            .cloned()
            .unwrap_or_else(|| json!({}));
    }
    let settings = output
        .as_object_mut()
        .expect("project metadata")
        .entry("settings")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| missing(&["settings"], "expected mapping"))?;
    let recorded = config.recorded_settings();
    settings.insert(
        "autoInstallPeers".into(),
        json!(recorded.auto_install_peers),
    );
    if recorded.project_scoped_optional_peers {
        settings.insert("projectScopedOptionalPeers".into(), json!(true));
    } else {
        settings.remove("projectScopedOptionalPeers");
    }
    if recorded.dedupe_peers {
        settings.insert("dedupePeers".into(), json!(true));
    } else {
        settings.remove("dedupePeers");
    }
    settings.insert(
        "excludeLinksFromLockfile".into(),
        json!(recorded.exclude_links_from_lockfile),
    );
    for (field, lock_field, value, source_values) in [
        (
            "packageExtensions",
            "packageExtensionsChecksum",
            &config.resolution.package_extensions,
            context
                .configurations
                .map(|c| &c.resolution.package_extensions),
        ),
        (
            "ignoredOptionalDependencies",
            "ignoredOptionalDependencies",
            config.optional_exclusions_for(&output),
            std::array::from_fn(|i| context.configurations[i].optional_exclusions_for(docs[i])),
        ),
        (
            "pnpmfileChecksum",
            "pnpmfileChecksum",
            &config.resolution.pnpmfile_checksum,
            context
                .configurations
                .map(|c| &c.resolution.pnpmfile_checksum),
        ),
    ] {
        let source = order.iter().find(|&&side| {
            if source_values[side] != value {
                return false;
            }
            if field == "pnpmfileChecksum" {
                return config.matches_pnpmfile(docs[side].get(lock_field));
            }
            if field == "packageExtensions"
                && let Some(encoding) = config.extension_checksum
                && let Some(hash) = docs[side].get(lock_field).and_then(Value::as_str)
            {
                return (encoding == crate::ExtensionChecksum::Sha256)
                    == hash.starts_with("sha256-");
            }
            true
        });
        let recorded = if let Some(source) = source {
            docs[*source].get(lock_field).cloned()
        } else if field == "packageExtensions" {
            match value
                .as_ref()
                .filter(|v| !v.is_null() && v.as_object().is_none_or(|m| !m.is_empty()))
            {
                None => None,
                Some(value) => Some(Value::String(
                    order
                        .iter()
                        .find_map(|side| {
                            crate::model::checksum::extensions(
                                value,
                                source_values[*side].as_ref()?,
                                docs[*side].get(lock_field)?.as_str()?,
                                config.extension_checksum,
                            )
                        })
                        .ok_or_else(|| {
                            missing(
                                &[field],
                                "no source checksum verifies the configuration encoding",
                            )
                        })?,
                )),
            }
        } else {
            let reason = if field == "pnpmfileChecksum" {
                "no input lockfile records the hook for the effective workspace declarations; regenerate a source lockfile with pnpm"
            } else {
                "no input contains metadata for the final configuration"
            };
            return Err(missing(&[field], reason));
        };
        if let Some(value) = recorded {
            output[lock_field] = value;
        } else {
            output.as_object_mut().unwrap().remove(lock_field);
        }
    }
    if let Some(rules) = manifest::effective_overrides(config, context.manifests.get("."))? {
        output["overrides"] = rules;
    }
    let catalogs = &config.catalogs;
    let mut interpretations = CatalogInterpretations::default();
    // Historical consumers that disappeared from the effective final manifests
    // cannot determine the registry identity of the final shared catalog.
    let mut final_consumers = std::collections::BTreeMap::new();
    if config.pnpm_version.is_none()
        && catalogs.values().any(|entries| {
            entries
                .values()
                .any(|specifier| config.registry_specifier(specifier) != specifier)
        })
    {
        let overrides = manifest::Overrides::new(&output, config);
        for (id, value) in context.manifests {
            for (name, (_, specifier)) in manifest::declarations(value, &overrides, id)? {
                if let Some(catalog) = schema::catalog_name(&specifier) {
                    final_consumers
                        .entry(id.as_str())
                        .or_insert_with(std::collections::BTreeMap::new)
                        .insert(name.to_owned(), catalog.to_owned());
                }
            }
        }
    }
    // A direct dependency moved into a catalog retains the identity of its
    // unchanged authored declaration. Index only surviving final consumers
    // and never infer an identity from unrelated packages in the graph.
    let direct_consumers = docs.map(|doc| {
        let mut records = std::collections::BTreeMap::<_, Vec<&Value>>::new();
        for (id, entries) in &final_consumers {
            for (name, catalog) in entries {
                for group in schema::DEPENDENCY_GROUPS {
                    if let Some(dep) = doc["importers"][*id][group].get(name)
                        && dep["specifier"]
                            .as_str()
                            .is_some_and(|specifier| schema::catalog_name(specifier).is_none())
                    {
                        records
                            .entry((catalog.as_str(), name.as_str()))
                            .or_default()
                            .push(dep);
                    }
                }
            }
        }
        records
    });
    let consumers = docs.map(catalog::consumers);
    let mut tarball_refs = [None, None, None];
    let mut versions = std::array::from_fn::<_, 3, _>(|_| None);
    for (catalog, entries) in catalogs {
        for (name, specifier) in entries {
            let specifier = specifier.as_str();
            let final_consumers_ref = &final_consumers;
            let consumers_ref = &consumers;
            let direct_consumers_ref = &direct_consumers;
            let identities = |side: usize, final_only: bool| {
                consumers_ref[side]
                    .get(&(catalog.as_str(), name.as_str()))
                    .into_iter()
                    .flatten()
                    .filter_map(move |(id, _, dep)| {
                        if final_only
                            && !final_consumers_ref
                                .get(id.as_str())
                                .and_then(|names| names.get(name.as_str()))
                                .is_some_and(|selected| selected == catalog)
                        {
                            return None;
                        }
                        let declared = if final_only {
                            specifier
                        } else {
                            docs[side]["catalogs"][catalog][name]["specifier"].as_str()?
                        };
                        catalog::CatalogSpecifier::evidence_identity(
                            name,
                            declared,
                            dep,
                            context.configurations[side],
                        )
                    })
            };
            // Only records under the final declaration may disambiguate
            // an unknown runner's registry shorthand.
            let effective = catalog::CatalogSpecifier::from_identities(
                specifier,
                (0..3)
                    .filter(|&side| {
                        context.configurations[side]
                            .catalogs
                            .get(catalog)
                            .and_then(|entries| entries.get(name))
                            .is_some_and(|recorded| recorded == specifier)
                    })
                    .flat_map(|side| identities(side, true))
                    .chain((0..3).flat_map(|side| {
                        direct_consumers_ref[side]
                            .get(&(catalog.as_str(), name.as_str()))
                            .into_iter()
                            .flatten()
                            .filter_map(move |dep| {
                                (dep["specifier"].as_str() == Some(specifier)).then_some(())?;
                                catalog::CatalogSpecifier::evidence_identity(
                                    name,
                                    specifier,
                                    dep,
                                    context.configurations[side],
                                )
                            })
                    })),
                config,
            )
            .ok_or_else(|| {
                missing(
                    &["catalogs", catalog, name],
                    "inconsistent catalog alias interpretations",
                )
            })?;
            interpretations
                .entries
                .insert((catalog.as_str(), name.as_str()), effective);
            // During migration the installed source supplies the new wire
            // format. A requested catalog update also selects its header for
            // that slot, even when both inputs have identical runner settings.
            let mut catalog_order = order;
            if keep_installed.is_some_and(|keep| {
                catalog::requested(&consumers[settings_source], catalog, name, keep).is_some()
            }) {
                interpretations.requested.insert((catalog, name));
                catalog_order.sort_by_key(|&side| side != settings_source);
            }
            let entry = catalog_order
                .iter()
                .find_map(|side| {
                    let entry = docs[*side].get("catalogs")?.get(catalog)?.get(name)?;
                    let version = entry.get("version")?.as_str()?;
                    let declared = entry["specifier"].as_str()?;
                    let recorded = catalog::CatalogSpecifier::from_identities(
                        declared,
                        identities(*side, false),
                        context.configurations[*side],
                    )?;
                    if recorded.target_range(name).0 != effective.target_range(name).0 {
                        return None;
                    }
                    if let Some(url) = effective.tarball_url() {
                        let doc = docs[*side];
                        let refs = tarball_refs[*side]
                            .get_or_insert_with(|| catalog::tarball_references(doc));
                        if catalog::tarball_record_matches(doc, name, url, url, version)
                            == Some(false)
                            || refs
                                .get(&(catalog.as_str(), name.as_str()))
                                .is_some_and(|refs| {
                                    refs.iter().any(|r| {
                                        catalog::tarball_snapshot_key(name, url, r).is_some()
                                            && catalog::tarball_record_matches(
                                                doc, name, url, r, version,
                                            ) == Some(false)
                                    })
                                })
                        {
                            return None;
                        }
                    }
                    effective
                        .version_fits(version, effective.same_effective(recorded))
                        .then(|| json!({"specifier":specifier,"version":version}))
                })
                .or_else(|| {
                    let (actual, range) = effective.target_range(name);
                    let runner = config.runner_semantics();
                    let range = crate::DependencyRange::parse(range, runner)?;
                    catalog_order.iter().find_map(|&side| {
                        let index = versions[side].get_or_insert_with(|| {
                            let mut index = std::collections::HashMap::<_, Vec<_>>::new();
                            for key in graph::section(docs[side], "packages")
                                .into_iter()
                                .flat_map(|m| m.keys())
                            {
                                if let Some((name, version)) = key.rsplit_once('@') {
                                    index.entry(name).or_default().push(version);
                                }
                            }
                            index
                        });
                        let version = index
                            .get(actual)?
                            .iter()
                            .filter_map(|&v| {
                                let parsed = crate::DependencyVersion::parse(v, runner)?;
                                range.matches(&parsed).then_some((parsed, v))
                            })
                            .max_by(|(a, _), (b, _)| a.partial_cmp(b).expect("same runner grammar"))
                            .map(|(_, v)| v)?;
                        Some(json!({"specifier":specifier,"version":version}))
                    })
                })
                .or_else(|| {
                    super::published::catalog_version(
                        context.registry,
                        effective.target_range(name),
                    )
                    .map(|version| json!({"specifier":specifier,"version":version}))
                });
            if let Some(entry) = entry {
                if output.get("catalogs").is_none() {
                    output["catalogs"] = json!({});
                }
                if output["catalogs"].get(catalog).is_none() {
                    output["catalogs"][catalog] = json!({});
                }
                output["catalogs"][catalog][name] = entry;
            }
        }
    }
    if let Some(patches) = patch::records(config, context.patches, config.patch_encoding)? {
        output["patchedDependencies"] = patches;
    }
    Ok(ResolvedMetadata {
        document: output,
        catalogs: interpretations,
    })
}

/// pnpm records publication times for direct dependency locators only.
pub(crate) fn publication_times<const N: usize>(
    project: &Value,
    sources: [&Value; N],
    config: Option<&crate::WorkspaceConfig>,
) -> Option<Value> {
    let sources = sources.map(|doc| graph::section(doc, "time"));
    let mut times = serde_json::Map::new();
    if sources.iter().flatten().all(|times| times.is_empty()) {
        return sources
            .iter()
            .any(Option::is_some)
            .then(|| Value::Object(times));
    }
    let major = config
        .and_then(|c| c.pnpm_version.as_ref())
        .map(|v| v.major());
    let snapshots = graph::section(project, "snapshots");
    for (_, importer) in graph::section(project, "importers").into_iter().flatten() {
        for group in schema::DEPENDENCY_GROUPS {
            for (name, dep) in graph::section(importer, group).into_iter().flatten() {
                let Some(version) = dep["version"].as_str().filter(|v| !v.starts_with("link:"))
                else {
                    continue;
                };
                let key = graph::snapshot_key(name, version, snapshots);
                let key = pin::package_key(&key);
                let reference = pin::package_key(version);
                // pnpm 9 and 10 use /name@version, or the reference itself for files and paths.
                let legacy = if reference.starts_with("file:") || reference.contains('/') {
                    reference.to_owned()
                } else {
                    format!("/{name}@{reference}")
                };
                let keys: &[&str] = match major {
                    Some(..=10) => &[&legacy],
                    Some(_) => &[key],
                    None => &[key, &legacy],
                };
                if let Some((key, time)) = sources
                    .iter()
                    .flatten()
                    .find_map(|source| keys.iter().find_map(|key| source.get_key_value(*key)))
                {
                    times.insert(key.clone(), time.clone());
                }
            }
        }
    }
    Some(Value::Object(times))
}

/// pnpm records a catalog snapshot only for a direct dependency resolved
/// through that catalog. An override may replace the catalog specifier.
pub(super) fn retain_used_catalogs(output: &mut Value) {
    let Some(mut catalogs) = output.as_object_mut().expect("project").remove("catalogs") else {
        return;
    };
    let mut used = std::collections::HashSet::new();
    for (_, importer) in graph::section(output, "importers").into_iter().flatten() {
        for group in schema::DEPENDENCY_GROUPS {
            for (name, dep) in graph::section(importer, group).into_iter().flatten() {
                if let Some(catalog) = dep["specifier"].as_str().and_then(schema::catalog_name) {
                    used.insert((catalog, name.as_str()));
                }
            }
        }
    }
    let groups = catalogs.as_object_mut().expect("resolved catalogs");
    groups.retain(|catalog, entries| {
        let entries = entries.as_object_mut().expect("resolved catalog entries");
        entries.retain(|name, _| used.contains(&(catalog.as_str(), name.as_str())));
        !entries.is_empty()
    });
    if !groups.is_empty() {
        output["catalogs"] = catalogs;
    }
}
