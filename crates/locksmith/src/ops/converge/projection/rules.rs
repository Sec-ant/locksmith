//! Validate the configuration represented by each lock and select the final
//! catalog pins and importer edges required by the edited rules.
use std::collections::{BTreeMap, BTreeSet};

use crate::model::error::missing;
use crate::ops::converge::importer_dependency;
use crate::{
    LockfileError, Value, WorkspaceConfig, model::catalog, model::graph, model::manifest,
    model::patch, model::pin, model::schema, resolve,
};

#[derive(PartialEq, Eq)]
pub(in crate::ops::converge) enum RootChoice {
    Baseline,
    Installed,
    /// A peer-free baseline release usable by a new catalog consumer.
    CatalogPin(Value),
}
pub(in crate::ops::converge) type RootChoices = BTreeMap<String, BTreeMap<String, RootChoice>>;
use schema::catalog_name;

fn catalog_pin_fits(
    (document, links): (&Value, &graph::LinkedProjects<'_>),
    importer: &str,
    name: &str,
    spec: catalog::CatalogSpecifier<'_, '_>,
    pin: &str,
    entry: Option<&Value>,
    config: &WorkspaceConfig,
) -> bool {
    if let Some(local) = catalog::local_consumer(document, importer, name, pin, Some(spec)) {
        links.contains_target(local.base, local.path)
            && entry.is_none_or(|entry| local.fits(spec, entry))
            && catalog_link_destination(spec.declared(), importer, config).is_none_or(
                |(from, declared)| {
                    graph::linked_importer(local.base, local.path)
                        == graph::linked_importer(from, declared)
                },
            )
    } else {
        spec.consumer_fits(document, name, pin, entry)
    }
}

fn catalog_link_destination<'a>(
    spec: &'a str,
    importer: &'a str,
    config: &WorkspaceConfig,
) -> Option<(&'a str, &'a str)> {
    if let Some(path) = spec
        .strip_prefix("workspace:")
        .map(str::trim)
        .filter(|path| path.starts_with('.'))
    {
        // pnpm 12.18 rebases relative workspace catalog paths to the catalog's root.
        let from = if config.runner_semantics().workspace_root_catalog_links() {
            "."
        } else {
            importer
        };
        return Some((from, path));
    }
    spec.strip_prefix("link:")
        .or_else(|| spec.starts_with('.').then_some(spec))
        .filter(|path| !path.starts_with('/'))
        .map(|path| (".", path))
}

pub(in crate::ops::converge) fn checked_overrides(
    doc: &Value,
    config: &WorkspaceConfig,
    root: Option<&Value>,
) -> Result<Option<Value>, LockfileError> {
    let expected = manifest::effective_overrides(config, root)?;
    let actual = doc.get("overrides");
    let mut header = serde_json::json!({});
    if let Some(ref value) = expected {
        header["overrides"] = value.clone();
    }
    if !manifest::same_overrides(doc, &header) {
        return Err(missing(
            &["overrides"],
            "locked selectors or their precedence differ from the workspace declarations",
        ));
    }
    Ok(expected.or_else(|| actual.cloned()))
}

/// Interpret the shared catalog once per source and installed artifact,
/// using each side's complete consumer evidence. A retained candidate must
/// satisfy the selected final interpretation, rather than create its own.
type InterpretedCatalogs<'cfg> =
    BTreeMap<&'cfg str, BTreeMap<&'cfg str, catalog::CatalogSpecifier<'cfg, 'cfg>>>;

pub(super) struct CatalogEvidence<'doc, 'cfg> {
    consumers: [catalog::Consumers<'doc>; 2],
    interpreted: [InterpretedCatalogs<'cfg>; 2],
}

impl<'doc, 'cfg> CatalogEvidence<'doc, 'cfg> {
    pub(super) fn new(
        docs: [&'doc Value; 2],
        configs: [&'cfg WorkspaceConfig; 2],
    ) -> Result<Self, LockfileError> {
        let consumers = [0, 1].map(|side| {
            if configs[side].catalogs.is_empty() {
                catalog::Consumers::new()
            } else {
                catalog::consumers(docs[side])
            }
        });
        let mut interpreted = [BTreeMap::new(), BTreeMap::new()];
        for (side, config) in configs.into_iter().enumerate() {
            for (catalog, entries) in &config.catalogs {
                let mut values = BTreeMap::new();
                for (name, spec) in entries {
                    let pins = consumers[side]
                        .get(&(catalog.as_str(), name.as_str()))
                        .into_iter()
                        .flatten()
                        .filter_map(|(_, _, dep)| dep["version"].as_str());
                    let specifier = catalog::CatalogSpecifier::from_pins(spec, pins, config)
                        .ok_or_else(|| {
                            missing(
                                &["catalogs", catalog, name],
                                "inconsistent catalog alias interpretations",
                            )
                        })?;
                    values.insert(name.as_str(), specifier);
                }
                interpreted[side].insert(catalog.as_str(), values);
            }
        }
        Ok(Self {
            consumers,
            interpreted,
        })
    }

    fn specifier(
        &self,
        side: usize,
        catalog: &str,
        name: &str,
    ) -> Option<catalog::CatalogSpecifier<'cfg, 'cfg>> {
        self.interpreted[side].get(catalog)?.get(name).copied()
    }

    fn identity_changed(&self, catalog: &str, name: &str) -> bool {
        self.specifier(0, catalog, name)
            .zip(self.specifier(1, catalog, name))
            .is_some_and(|(before, after)| !before.same_effective(after))
    }

    pub(super) fn identities_changed(&self) -> bool {
        self.interpreted[1].iter().any(|(catalog, entries)| {
            entries
                .keys()
                .any(|name| self.identity_changed(catalog, name))
        })
    }
}

pub(super) fn catalogs(
    output: &mut Value,
    docs: [&Value; 2],
    configs: [&WorkspaceConfig; 2],
    affected: &BTreeSet<String>,
    evidence: &CatalogEvidence<'_, '_>,
    keep_installed: &BTreeSet<(String, String)>,
) -> Result<RootChoices, LockfileError> {
    let mut choices = RootChoices::new();
    let links = docs.map(|doc| graph::LinkedProjects::new(doc.get("importers")));
    let consumers = &evidence.consumers;
    let [old, new] = configs.map(|c| &c.catalogs);
    let names: BTreeSet<_> = old.keys().chain(new.keys()).collect();
    for catalog in names {
        let slots = [old.get(catalog), new.get(catalog)];
        let names: BTreeSet<_> = slots.iter().flatten().flat_map(|m| m.keys()).collect();
        for name in names {
            let [before, after] = slots.map(|m| m.and_then(|v| v.get(name)));
            let [base, installed] = docs.map(|d| d.get("catalogs")?.get(catalog)?.get(name));
            if before == after && base == installed && !evidence.identity_changed(catalog, name) {
                continue;
            }
            let error = || {
                missing(
                    &["catalogs", catalog, name],
                    "locked catalog entry does not match its workspace declaration",
                )
            };
            let users = consumers.each_ref().map(|entries| {
                entries
                    .get(&(catalog.as_str(), name.as_str()))
                    .map_or(&[][..], Vec::as_slice)
            });
            let effective = [0, 1].map(|side| evidence.specifier(side, catalog, name));
            for (entry, interpreted) in [(base, effective[0]), (installed, effective[1])] {
                if let Some(entry) = entry
                    && interpreted.is_none_or(|specifier| {
                        specifier.entry_version(entry).is_none()
                            && !specifier.link_entry_fits(entry)
                    })
                {
                    return Err(error());
                }
            }
            if let (Some(spec), Some(installed)) = (after, installed) {
                let mut entry = installed.clone();
                let final_spec = effective[1].expect("configured catalog");
                let users = users[1].iter().copied();
                for (id, group, dep) in users.clone() {
                    if !dep["version"].as_str().is_some_and(|pin| {
                        catalog_pin_fits(
                            (docs[1], &links[1]),
                            id,
                            name,
                            final_spec,
                            pin,
                            Some(installed),
                            configs[1],
                        )
                    }) {
                        return Err(missing(
                            &["importers", id, group, name],
                            "installed pin does not satisfy its catalog declaration",
                        ));
                    }
                }
                if catalog::requested(&consumers[1], catalog, name, keep_installed).is_some() {
                    output["catalogs"][catalog][name] = entry;
                    continue;
                }
                // pnpm may omit the catalog record for an existing exact
                // release. A new consumer can use that same locked release.
                let (target, range) = final_spec.target_range(name);
                if before == after
                    && base.is_none()
                    && configs[1].valid_version(range)
                    && installed["version"].as_str() == Some(range)
                    && docs[0]["packages"]
                        .get(format!("{target}@{range}"))
                        .is_some()
                {
                    continue;
                }
                if let (Some(before), Some(pin)) =
                    (before, base.and_then(|v| v["version"].as_str()))
                    && effective[0].is_some_and(|prior| prior.target_range(name).0 == target)
                    && final_spec.version_fits(pin, before == spec)
                {
                    let key = format!("{target}@{pin}");
                    // A peer-free snapshot can serve a new importer directly. A
                    // contextual instance needs evidence from that consumer.
                    let portable = docs[0]["snapshots"].get(&key).is_some()
                        && !affected.contains(&key)
                        && resolve::peer_names(docs[0], &key).is_empty();
                    let reference = pin::reference(name, &key);
                    let mut retained_entry = entry.clone();
                    retained_entry["version"] = pin.into();
                    let fits = |dep: &Value| {
                        dep["version"]
                            .as_str()
                            .is_some_and(|v| pin::package_key(v) == reference)
                    };
                    let retains_own_pin = |id: &str| {
                        importer_dependency(docs[0], id, name)
                            .and_then(|(_, dep)| dep["version"].as_str())
                            .is_some_and(|p| {
                                catalog_pin_fits(
                                    (docs[0], &links[0]),
                                    id,
                                    name,
                                    final_spec,
                                    p,
                                    Some(&retained_entry),
                                    configs[1],
                                )
                            })
                    };
                    if users
                        .clone()
                        .all(|(id, _, dep)| fits(dep) || portable || retains_own_pin(id))
                    {
                        if portable {
                            for (id, _, dep) in users.clone() {
                                if !fits(dep) && !retains_own_pin(id) {
                                    let mut record = (*dep).clone();
                                    record["version"] = reference.as_str().into();
                                    choices
                                        .entry((*id).clone())
                                        .or_default()
                                        .insert(name.clone(), RootChoice::CatalogPin(record));
                                }
                            }
                        }
                        entry = retained_entry;
                    }
                }
                output["catalogs"][catalog][name] = entry;
            } else if let Some(catalogs) = output.get_mut("catalogs") {
                graph::remove_from_section(catalogs, catalog, name);
            }
        }
    }
    if output
        .get("catalogs")
        .and_then(Value::as_object)
        .is_some_and(|m| m.is_empty())
        && docs[1].get("catalogs").is_none()
    {
        output.as_object_mut().unwrap().remove("catalogs");
    }
    Ok(choices)
}

pub(in crate::ops::converge) fn override_names(docs: [&Value; 2]) -> BTreeSet<&str> {
    let groups = docs.map(|d| {
        let mut by_name = BTreeMap::<_, Vec<_>>::new();
        for (selector, value) in graph::section(d, "overrides").into_iter().flatten() {
            by_name
                .entry(manifest::override_selector(selector).1)
                .or_default()
                .push((selector, value));
        }
        by_name
    });
    groups[0]
        .keys()
        .chain(groups[1].keys())
        .copied()
        .filter(|n| groups[0].get(n) != groups[1].get(n))
        .collect()
}

pub(super) fn importer_choices(
    docs: [&Value; 2],
    configs: [&WorkspaceConfig; 2],
    output: &Value,
    overrides: &BTreeSet<&str>,
    mut choices: RootChoices,
    evidence: &CatalogEvidence<'_, '_>,
) -> Result<RootChoices, LockfileError> {
    if configs[0].catalogs == configs[1].catalogs
        && overrides.is_empty()
        && docs[0].get("catalogs") == docs[1].get("catalogs")
        && !evidence.identities_changed()
    {
        return Ok(choices);
    }
    let [base_links, installed_links] =
        docs.map(|doc| graph::LinkedProjects::new(doc.get("importers")));
    for (id, root) in graph::section(docs[0], "importers").into_iter().flatten() {
        let Some(current) = docs[1]["importers"].get(id) else {
            continue;
        };
        let names: BTreeSet<_> = schema::DEPENDENCY_GROUPS
            .into_iter()
            .flat_map(|g| {
                [root, current]
                    .into_iter()
                    .filter_map(move |r| graph::section(r, g))
            })
            .flat_map(|deps| deps.keys())
            .collect();
        for name in names {
            if choices.get(id).and_then(|m| m.get(name)).is_some() {
                continue;
            }
            // A manifest can move a name between dependency groups.
            let found = docs.map(|doc| importer_dependency(doc, id, name));
            let entries = found.map(|d| d.map(|(_, v)| v));
            let [old, new] = entries.map(|e| e.and_then(|v| v["specifier"].as_str()));
            let changed_catalog = [old, new]
                .into_iter()
                .flatten()
                .filter_map(catalog_name)
                .any(|c| {
                    configs[0].catalogs.get(c).and_then(|m| m.get(name))
                        != configs[1].catalogs.get(c).and_then(|m| m.get(name))
                        || docs[0]["catalogs"][c].get(name) != docs[1]["catalogs"][c].get(name)
                        || evidence.identity_changed(c, name)
                });
            if !(changed_catalog || overrides.contains(name.as_str()) && old != new) {
                continue;
            }
            let choice = match (entries[0], entries[1], new) {
                (Some(left), Some(right), Some(spec)) => {
                    let catalog = catalog_name(spec);
                    let entry = catalog.and_then(|c| output["catalogs"][c].get(name));
                    let interpreted = catalog
                        .map(|c| {
                            evidence.specifier(1, c, name).ok_or_else(|| {
                                missing(
                                    &["catalogs", c, name],
                                    "referenced catalog declaration is missing",
                                )
                            })
                        })
                        .transpose()?;
                    let effective = interpreted.map_or(spec, |specifier| specifier.declared());
                    let accepts = |dep: &Value, doc: &Value, links: &graph::LinkedProjects<'_>| {
                        dep["version"].as_str().is_some_and(|pin| {
                            let fits = match interpreted {
                                Some(specifier)
                                    if catalog::local_consumer(doc, id, name, pin, interpreted)
                                        .is_some() =>
                                {
                                    catalog_pin_fits(
                                        (doc, links),
                                        id,
                                        name,
                                        specifier,
                                        pin,
                                        entry,
                                        configs[1],
                                    )
                                }
                                Some(specifier) => {
                                    // A dist-tag has no semver range. Its recorded
                                    // catalog entry witnesses the consumer's release.
                                    let recorded = dep["specifier"]
                                        .as_str()
                                        .and_then(catalog_name)
                                        .filter(|&slot| Some(slot) == catalog)
                                        .and_then(|slot| doc["catalogs"][slot].get(name));
                                    let selector = specifier.target_range(name).1;
                                    specifier.range_accepts(name, pin)
                                        || pin::is_dist_tag(selector)
                                            && !configs[1].valid_registry_range(selector)
                                            && recorded.is_some_and(|record| {
                                                specifier
                                                    .entry_version(record)
                                                    .is_some_and(|v| configs[1].valid_version(v))
                                                    && specifier
                                                        .matches_header_pin(doc, name, record, pin)
                                            })
                                }
                                None => catalog::accepts_pin(name, effective, pin, doc, configs[1]),
                            };
                            fits || (!checkable_registry_selector(configs[1], effective)
                                && dep == right)
                        })
                    };
                    if !accepts(right, docs[1], &installed_links) {
                        return Err(missing(
                            &["importers", id, found[1].expect("installed edge").0, name],
                            "installed pin does not satisfy the final declaration",
                        ));
                    }
                    let fits_catalog = entry.is_none()
                        || interpreted.is_some_and(|specifier| {
                            left["version"].as_str().is_some_and(|p| {
                                catalog_pin_fits(
                                    (docs[0], &base_links),
                                    id,
                                    name,
                                    specifier,
                                    p,
                                    entry,
                                    configs[1],
                                )
                            })
                        });
                    if accepts(left, docs[0], &base_links) && fits_catalog {
                        RootChoice::Baseline
                    } else {
                        RootChoice::Installed
                    }
                }
                _ => RootChoice::Installed,
            };
            choices
                .entry(id.clone())
                .or_default()
                .insert(name.clone(), choice);
        }
    }
    Ok(choices)
}

/// Projected publication evidence. An ordinary declaration can provide
/// a peer internally; an external binding is not an authored ordinary edge.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PublicationRole {
    NotChecked,
    ProvenAbsent,
    Ordinary(&'static str),
    ExternalPeer,
}

impl PublicationRole {
    pub(super) fn constraint<'a>(
        declaration: resolve::published::EffectiveDependencyDeclaration,
        key: &str,
        name: &str,
        reference: Option<&str>,
        hashed_bindings: impl FnOnce() -> Option<BTreeMap<String, String>>,
    ) -> Result<(Option<std::borrow::Cow<'a, str>>, Self), LockfileError> {
        use resolve::published::{ExposedDependency, KnownDependencyRole};
        Ok(match declaration.role {
            KnownDependencyRole::Present(ExposedDependency::Ordinary {
                group,
                specifier,
                peer_metadata,
            }) => {
                // The publication may carry both a peer and an ordinary
                // fallback. A peer-qualified instance proves which role
                // supplied the edge; the snapshot group cannot do so.
                if let Some((range, _)) = peer_metadata
                    && resolve::published::verified_ordinary_peer_binding(
                        key,
                        name,
                        &specifier,
                        reference,
                        hashed_bindings,
                    )?
                {
                    (Some(std::borrow::Cow::Owned(range)), Self::ExternalPeer)
                } else {
                    (
                        Some(std::borrow::Cow::Owned(specifier)),
                        Self::Ordinary(group),
                    )
                }
            }
            KnownDependencyRole::Present(ExposedDependency::Peer(specifier, _)) => {
                let invalid = match reference {
                    Some(_) => (!resolve::published::verified_peer_binding(
                        key,
                        name,
                        reference,
                        hashed_bindings,
                    )?)
                    .then_some("cannot verify the effective peer binding"),
                    None => {
                        let names = [
                            Some(name),
                            pin::alias(&specifier).map(|(provider, _)| provider),
                        ];
                        let bound = if let Some(bindings) = crate::peer::explicit_bindings(key) {
                            names
                                .into_iter()
                                .flatten()
                                .any(|name| bindings.contains_key(name))
                        } else {
                            let bindings = hashed_bindings().ok_or_else(|| {
                                missing(
                                    &["snapshots", key, name],
                                    "cannot verify the effective peer binding",
                                )
                            })?;
                            names
                                .into_iter()
                                .flatten()
                                .any(|name| bindings.contains_key(name))
                        };
                        bound.then_some("recorded peer binding has no snapshot edge")
                    }
                };
                if let Some(reason) = invalid {
                    return Err(missing(&["snapshots", key, name], reason));
                }
                (Some(std::borrow::Cow::Owned(specifier)), Self::ExternalPeer)
            }
            KnownDependencyRole::Absent => (None, Self::ProvenAbsent),
        })
    }

    /// Both early and late publication checks follow the same
    /// installed-instance context, including opaque pnpm peer suffixes.
    pub(super) fn verified_for_instance<'a>(
        cache: &mut resolve::published::PublicationProjectionCache,
        context: resolve::published::PublicationContext<'_, '_>,
        (baseline, package): (Option<&Value>, &Value),
        [key, name, reason]: [&str; 3],
        reference: Option<&str>,
        peers: &mut crate::peer::Merger<'_>,
    ) -> Result<(Option<std::borrow::Cow<'a, str>>, Self, bool), LockfileError> {
        let declaration = cache.dependency_with_supplied_peer(
            context,
            package,
            key,
            name,
            reason,
            |specifier| {
                let Some(reference) = reference else {
                    return Ok(false);
                };
                if !peers.owners_supply_fallback(1, key, name, reference, specifier, context.1) {
                    return Ok(false);
                }
                resolve::published::verified_peer_binding(key, name, Some(reference), || {
                    peers.publication_bindings(
                        1,
                        key,
                        name,
                        context.1.resolution.workspace_root_peers,
                    )
                })
            },
        )?;
        declaration.check_peer_metadata(baseline, package, key, name)?;
        let overridden = declaration.overridden;
        let (specifier, role) = Self::constraint(declaration, key, name, reference, || {
            peers.publication_bindings(1, key, name, context.1.resolution.workspace_root_peers)
        })?;
        if role == Self::ExternalPeer
            && let Some(reference) = reference
            && let Some((target, _)) = specifier.as_deref().and_then(pin::alias)
            && crate::peer::canonical_binding(name, reference).0 != target
            && !peers.importers_admit_registry_peer(
                1,
                key,
                name,
                reference,
                false,
                context.1.resolution.workspace_root_peers,
            )
        {
            return Err(missing(
                &["snapshots", key, name],
                "recorded peer edge targets a different package than the published peer alias",
            ));
        }
        Ok((specifier, role, overridden))
    }

    pub(super) fn group(self) -> Option<&'static str> {
        match self {
            Self::Ordinary(group) => Some(group),
            _ => None,
        }
    }

    pub(super) fn ordinary(self, otherwise: bool) -> bool {
        match self {
            Self::NotChecked => otherwise,
            Self::Ordinary(_) => true,
            _ => false,
        }
    }

    pub(super) fn permits_omission(self, otherwise: impl FnOnce() -> bool) -> bool {
        match self {
            Self::NotChecked => otherwise(),
            Self::ProvenAbsent | Self::ExternalPeer => true,
            Self::Ordinary(group) => group == "optionalDependencies",
        }
    }
}

// Keep opaque recorded specifiers as witnesses, but verify every registry
// range, exact release and alias using the selected runner's grammar.
pub(super) fn checkable_registry_selector(config: &WorkspaceConfig, specifier: &str) -> bool {
    config.valid_registry_range(specifier)
        || config.valid_version(specifier)
        || pin::alias(specifier).is_some()
}

/// The installed edge has an independently checkable, fixed replacement
/// only when a relevant override was changed and final selection is
/// unconditional. An extension may mention an otherwise unaffected edge.
fn changed_fixed_rule(
    previous: &manifest::Overrides<'_>,
    current: &manifest::Overrides<'_>,
    name: &str,
    parent: &str,
    version: &str,
    changed: bool,
) -> bool {
    match changed {
        false => false,
        true => {
            !current.same_applicable_rules(previous, name, parent, version)
                && manifest::OverrideTarget::all_unconditional(
                    &current.relevant(name, parent, version),
                )
        }
    }
}

/// Check the installed records used as a unit. A package extension fills
/// missing published fields. An unconditional override can replace that value.
pub(in crate::ops::converge) fn check_installed_rules_with_patches(
    [base, donor]: [&Value; 2],
    [before, after]: [&WorkspaceConfig; 2],
    policy: &crate::model::config::ResolutionCompatibility<'_>,
    changed: &BTreeSet<&str>,
    registry: Option<&crate::RegistryMetadata>,
    neutral_patches: patch::ManifestNeutralPatches,
    file_roots: Option<crate::FileRoots<'_>>,
) -> Result<(), LockfileError> {
    let previous = manifest::Overrides::new(base, before);
    let current = manifest::Overrides::new(donor, after);
    let prior_instances = resolve::published::PriorInstances::new(base);
    let mut group_edits = std::collections::HashMap::<&str, BTreeSet<&str>>::new();
    let mut peer_contexts = None;
    let peer_context = || crate::peer::Merger::new([Some(base), Some(donor), None]);
    let mut previous_publications =
        resolve::published::PublicationProjectionCache::with_patches(neutral_patches.clone());
    let mut publications =
        resolve::published::PublicationProjectionCache::with_patches(neutral_patches);
    let packages = graph::section(donor, "snapshots")
        .into_iter()
        .flatten()
        .filter_map(|(key, body)| {
            let pkg = pin::package_key(key);
            let new_pkg = &donor["packages"][pkg];
            let (parent, version) = pin::manifest_identity(pkg, new_pkg)?;
            Some((key, body, pkg, new_pkg, parent, version))
        });
    for (key, body, pkg, new_pkg, parent, version) in packages {
        let old = prior_instances.sources(key).next().map(|(_, body)| body);
        let expected = policy
            .installed_extensions(parent, version)
            .ok_or_else(|| missing(&["packageExtensions", pkg], "invalid extension declaration"))?;
        let previous_package = &base["packages"][pkg];
        for (index, field) in ["peerDependencies", "peerDependenciesMeta"]
            .into_iter()
            .enumerate()
        {
            for (&name, &val) in &expected[1][index + 2] {
                if expected[0][index + 2].get(name) != Some(&val)
                    && new_pkg[field].get(name) != Some(val)
                    && current.relevant(name, parent, version).is_empty()
                    && !(previous_package[field].get(name).is_some()
                        && previous_package["resolution"] == new_pkg["resolution"]
                        && pin::manifest_identity(pkg, previous_package) == Some((parent, version)))
                {
                    return Err(missing(
                        &["packages", pkg, field, name],
                        "installed package is missing the declared peer extension",
                    ));
                }
            }
        }
        let changed_groups = group_edits.entry(pkg).or_insert_with(|| {
            current
                .changed_group_overrides(&previous, parent, version, Some(changed))
                .into_iter()
                .collect()
        });
        let changed_edges = super::edges(body)
            .map(|(_, n, _)| n.as_str())
            .chain(
                old.into_iter()
                    .flat_map(super::edges)
                    .map(|(_, n, _)| n.as_str()),
            )
            .filter(|n| changed.contains(*n))
            .chain(expected[1][0].keys().chain(expected[1][1].keys()).copied())
            .chain(changed_groups.iter().copied())
            .collect::<BTreeSet<_>>();
        for name in changed_edges {
            let group_changed = changed_groups.contains(&name);
            let extension = after.ordinary_extension(&expected[1], name);
            let required = extension.is_some_and(|field| !field.optional);
            let ext = extension.and_then(|field| {
                field
                    .value
                    .as_str()
                    .map(|spec| (spec, Some(field.authored_group)))
            });
            let overridden = changed_fixed_rule(
                &previous,
                &current,
                name,
                parent,
                version,
                changed.contains(name),
            );
            let pin = super::dependency(body, name);
            let previous_edge = old.and_then(|r| super::dependency(r, name));
            let competing = changed.contains(name)
                && !current.same_applicable_rules(&previous, name, parent, version)
                && super::rule_edges::competing_override(&current, name, parent, version)
                && previous_edge.is_some();
            let identity = serde_json::json!({"name":parent,"version":version});
            let extension_removed = if !competing
                && !group_changed
                && let Some((spec, group)) = ext
            {
                current.apply(&identity, ".", name, spec, group)?.is_none()
            } else {
                false
            };
            let final_rules = current.relevant(name, parent, version);
            let remove_metadata_only_peers =
                crate::model::manifest::removes_metadata_only_peers(after);
            let has_peer_metadata = |package: &Value| {
                package["peerDependencies"].get(name).is_some()
                    || package["peerDependenciesMeta"].get(name).is_some()
            };
            let unconditional_removal = !final_rules.is_empty()
                && manifest::OverrideTarget::all_unconditional(&final_rules)
                && final_rules
                    .iter()
                    .all(|rule| rule.value.as_str() == Some("-"));
            if unconditional_removal
                && pin.is_none()
                && !has_peer_metadata(new_pkg)
                && (remove_metadata_only_peers || !has_peer_metadata(&base["packages"][pkg]))
            {
                continue;
            }
            if group_changed
                && ext.is_none()
                && registry.is_none_or(|data| !data.releases.contains_key(pkg))
                && resolve::published::retains_omission(
                    [base, donor],
                    [&previous, &current],
                    [key, key],
                    (parent, version),
                    name,
                )
            {
                continue;
            }
            let verify_publication = competing || extension_removed || group_changed;
            if new_pkg["peerDependencies"].get(name).is_some() && !verify_publication {
                continue;
            }
            let (spec, published_group) = if verify_publication {
                PublicationRole::verified_for_instance(
                    &mut publications,
                    (registry, after, &current),
                    (base["packages"].get(pkg), new_pkg),
                    [
                        key,
                        name,
                        "original dependency declaration is needed to verify the override",
                    ],
                    pin.map(|(_, reference)| reference),
                    peer_contexts.get_or_insert_with(peer_context),
                )
                .map(|(spec, role, _)| (spec, role))?
            } else {
                let Some((spec, group)) = ext.or(overridden.then_some(("*", None))) else {
                    continue;
                };
                let parent = serde_json::json!({"name":parent,"version":version});
                (
                    current.apply(&parent, ".", name, spec, group)?,
                    PublicationRole::NotChecked,
                )
            };
            let valid = match (spec.as_deref(), pin) {
                (spec, None) => published_group.permits_omission(|| spec.is_none() || !required),
                (None, Some(_)) => false,
                (Some(s), Some((group, p)))
                    if competing
                        || extension_removed
                        || group_changed
                        || overridden
                        || previous_edge.is_none() =>
                {
                    if published_group.ordinary(true)
                        && published_group
                            .group()
                            .is_none_or(|expected| expected == group)
                        && resolve::published::registry_tag(after, name, s).is_some()
                        && previous_publications.retains_tag_from_baseline(
                            (registry, before, &previous),
                            after,
                            &prior_instances,
                            new_pkg,
                            ([key, name, group, s], pin),
                            |prior| {
                                peer_contexts
                                    .get_or_insert_with(peer_context)
                                    .binding_context(0, prior, &BTreeMap::new())
                            },
                        )
                    {
                        continue;
                    }
                    let exact = if published_group.ordinary(true) {
                        resolve::published::selected_tag(
                            registry,
                            after,
                            &["snapshots", key, name],
                            name,
                            s,
                        )?
                    } else {
                        None
                    };
                    let s = exact.as_deref().unwrap_or(s);
                    published_group
                        .group()
                        .is_none_or(|expected| expected == group)
                        && (!published_group.ordinary(true)
                            || catalog::direct_snapshot_artifact_matches(
                                donor, name, s, p, file_roots,
                            )
                            .unwrap_or_else(|| {
                                !checkable_registry_selector(after, s)
                                    || catalog::accepts_pin(name, s, p, donor, after)
                            }))
                }
                _ => true,
            };
            if !valid {
                return Err(missing(
                    &["snapshots", key, name],
                    "installed dependency does not match the final workspace rule",
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
fn check_installed_rules(
    docs: [&Value; 2],
    configs: [&WorkspaceConfig; 2],
    policy: &crate::model::config::ResolutionCompatibility<'_>,
    changed: &BTreeSet<&str>,
    registry: Option<&crate::RegistryMetadata>,
) -> Result<(), LockfileError> {
    check_installed_rules_with_patches(
        docs,
        configs,
        policy,
        changed,
        registry,
        Default::default(),
        None,
    )
}

#[cfg(test)]
mod override_transition_contracts {
    use super::*;
    use serde_json::json;

    #[test]
    fn absent_peer_edge_requires_evidence_that_the_peer_is_unbound() {
        use resolve::published::{EffectiveDependencyDeclaration, ExposedDependency};
        let check = |key: &str, spec: &str, bindings| {
            PublicationRole::constraint(
                EffectiveDependencyDeclaration {
                    role: Some(ExposedDependency::Peer(spec.into(), true)).into(),
                    overridden: false,
                    peer_metadata_authoritative: true,
                },
                key,
                "leaf",
                None,
                || bindings,
            )
        };
        let hashed = "host@1.0.0(7fd77320040ef5b473411bf31df662eb)";
        assert!(
            matches!(check(hashed, "^2", None), Err(LockfileError::ResolutionRequired { message, .. })
            if message.contains("cannot verify the effective peer binding"))
        );
        assert!(check(hashed, "^2", Some(BTreeMap::new())).is_ok());
        assert!(
            matches!(check("host@1.0.0(actual@2.0.0)", "npm:actual@^2", None),
            Err(LockfileError::ResolutionRequired { message, .. })
            if message.contains("recorded peer binding has no snapshot edge"))
        );
    }

    #[test]
    fn installed_fallback_checks_selected_alias_tag_before_acceptance() {
        use crate::{RegistryMetadata, RegistryRequest};
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSUFU=";
        let version = "12.29.0".parse().unwrap();
        let before = WorkspaceConfig::from_pnpm_version(&json!({}), &version).unwrap();
        let rules = json!({"host>leaf:prod":"npm:replacement@latest"});
        let after =
            WorkspaceConfig::from_pnpm_version(&json!({"overrides":rules}), &version).unwrap();
        let base = json!({"packages":{"host@1.0.0":{"resolution":{"integrity":integrity}}},
            "snapshots":{"host@1.0.0":{"dependencies":{"leaf":"1.0.0"}}}});
        let policy = crate::model::config::ResolutionCompatibility::new(&before, &after, &base);
        let changed = BTreeSet::from(["leaf"]);
        let mut registry = RegistryMetadata::default();
        registry
            .insert(
                &RegistryRequest::Manifest {
                    name: "host".into(),
                    version: "1.0.0".into(),
                },
                json!({"name":"host","version":"1.0.0","dependencies":{"leaf":"^1"},
                "dist":{"integrity":integrity,"tarball":"https://example.org/host.tgz"}}),
                "https://example.org/",
                false,
            )
            .unwrap();
        let mut donor = base.clone();
        donor["overrides"] = rules;
        donor["snapshots"]["host@1.0.0"]["dependencies"]["leaf"] = "replacement@2.0.0".into();
        let check = |candidate: &Value, registry: &RegistryMetadata| {
            check_installed_rules(
                [&base, candidate],
                [&before, &after],
                &policy,
                &changed,
                Some(registry),
            )
        };
        assert!(matches!(check(&donor,&registry),
            Err(LockfileError::ResolutionRequired { request: Some(request), .. })
            if matches!(request.as_ref(), RegistryRequest::Version {name,selector} if name == "replacement" && selector == "latest")
        ));
        registry.insert(&RegistryRequest::Version{name:"replacement".into(),selector:"latest".into()},
            json!({"name":"replacement","version":"2.0.0","dist":{"integrity":integrity,"tarball":"https://example.org/replacement.tgz"}}),
            "https://example.org/", false).unwrap();
        check(&donor, &registry).unwrap();
        donor["snapshots"]["host@1.0.0"]["dependencies"]["leaf"] = "replacement@3.0.0".into();
        assert!(matches!(
            check(&donor, &registry),
            Err(LockfileError::ResolutionRequired { request: None, .. })
        ));
    }

    #[test]
    fn adding_an_inapplicable_peer_rule_preserves_the_ordinary_tag_pin() {
        use crate::{RegistryMetadata, RegistryRequest};
        let runner = "12.29.0".parse().unwrap();
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSUFU=";
        let before_doc = json!({"overrides":{"host>leaf:prod":"npm:replacement@latest"}});
        let after_doc =
            json!({"overrides":{"host>leaf:prod":"npm:replacement@latest","host>leaf:peer":"^2"}});
        let before = WorkspaceConfig::from_pnpm_version(&before_doc, &runner).unwrap();
        let after = WorkspaceConfig::from_pnpm_version(&after_doc, &runner).unwrap();
        let base = json!({"overrides":before_doc["overrides"],"packages":{"host@1.0.0":{"resolution":{"integrity":integrity}}},"snapshots":{"host@1.0.0":{"dependencies":{"leaf":"replacement@1.0.0"}}}});
        let mut donor = base.clone();
        donor["overrides"] = after_doc["overrides"].clone();
        let mut registry = RegistryMetadata::default();
        registry.insert(&RegistryRequest::Manifest{name:"host".into(),version:"1.0.0".into()},json!({"name":"host","version":"1.0.0","dependencies":{"leaf":"^1"},"dist":{"integrity":integrity,"tarball":"https://example.org/host.tgz"}}),"https://example.org/",false).unwrap();
        registry.insert(&RegistryRequest::Version{name:"replacement".into(),selector:"latest".into()},json!({"name":"replacement","version":"2.0.0","dist":{"integrity":integrity,"tarball":"https://example.org/replacement.tgz"}}),"https://example.org/",false).unwrap();
        let policy = crate::model::config::ResolutionCompatibility::new(&before, &after, &base);
        check_installed_rules(
            [&base, &donor],
            [&before, &after],
            &policy,
            &BTreeSet::from(["leaf"]),
            Some(&registry),
        )
        .unwrap();
        // Changing an unrelated peer suffix does not change the historical
        // ordinary selector or its installed tag selection.
        let mut prior = base.clone();
        let mut next = donor.clone();
        let body = prior["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove("host@1.0.0")
            .unwrap();
        prior["snapshots"]["host@1.0.0(a@1.0.0)"] = body.clone();
        next["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove("host@1.0.0");
        next["snapshots"]["host@1.0.0(a@2.0.0)"] = body;
        let policy = crate::model::config::ResolutionCompatibility::new(&before, &after, &prior);
        check_installed_rules(
            [&prior, &next],
            [&before, &after],
            &policy,
            &BTreeSet::from(["leaf"]),
            Some(&registry),
        )
        .unwrap();
    }

    #[test]
    fn installed_fallback_retains_a_local_tag_in_an_unrelated_hashed_peer_context() {
        use crate::model::checksum::{HashStyle, digest};
        use crate::{RegistryMetadata, RegistryRequest};
        let runner = "12.29.0".parse().unwrap();
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSUFU=";
        let before_doc = json!({"overrides":{"host>leaf:prod":"latest"},"peersSuffixMaxLength":4});
        let after_doc = json!({"overrides":{"host>leaf:prod":"latest","host>leaf:peer":"*"},"peersSuffixMaxLength":4});
        let before = WorkspaceConfig::from_pnpm_version(&before_doc, &runner).unwrap();
        let after = WorkspaceConfig::from_pnpm_version(&after_doc, &runner).unwrap();
        let hash = digest("a@1.0.0", HashStyle::Sha256);
        let key = format!("host@1.0.0({hash})");
        let base = json!({"overrides":before_doc["overrides"],"settings":{"peersSuffixMaxLength":4},
            "packages":{"host@1.0.0":{"resolution":{"integrity":integrity},"peerDependencies":{"a":"*","leaf":"*"}},"a@1.0.0":{"resolution":{}},"leaf@1.0.0":{"resolution":{}}},
            "snapshots":{(&key):{"dependencies":{"a":"1.0.0","leaf":"1.0.0"}},"a@1.0.0":{},"leaf@1.0.0":{}},
            "importers":{".":{"dependencies":{"host":{"specifier":"1","version":format!("1.0.0({hash})")},"a":{"specifier":"1","version":"1.0.0"}}}}});
        let mut donor = base.clone();
        donor["overrides"] = after_doc["overrides"].clone();
        let mut registry = RegistryMetadata::default();
        registry.insert(&RegistryRequest::Manifest{name:"host".into(),version:"1.0.0".into()},json!({"name":"host","version":"1.0.0","dependencies":{"leaf":"^1"},"peerDependencies":{"a":"*","leaf":"*"},"dist":{"integrity":integrity,"tarball":"https://example.org/host.tgz"}}),"https://example.org/",false).unwrap();
        let policy = crate::model::config::ResolutionCompatibility::new(&before, &after, &base);
        check_installed_rules(
            [&base, &donor],
            [&before, &after],
            &policy,
            &BTreeSet::from(["leaf"]),
            Some(&registry),
        )
        .unwrap();
        // A subsequent explicit representation still has to recover the
        // original opaque context without using the new binding as evidence.
        let explicit = "host@1.0.0(a@1.0.0)";
        let body = donor["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove(&key)
            .unwrap();
        donor["snapshots"][explicit] = body;
        donor["importers"]["."]["dependencies"]["host"]["version"] = "1.0.0(a@1.0.0)".into();
        check_installed_rules(
            [&base, &donor],
            [&before, &after],
            &policy,
            &BTreeSet::from(["leaf"]),
            Some(&registry),
        )
        .unwrap();
    }

    #[test]
    fn installed_fallback_retains_unchanged_tag_without_reselecting_it() {
        let runner = "12.29.0".parse().unwrap();
        let before=WorkspaceConfig::from_pnpm_version(&json!({"packageExtensions":{"host":{"dependencies":{"leaf":"npm:replacement@latest","extra":"1.0.0"}}}}),&runner).unwrap();
        let after=WorkspaceConfig::from_pnpm_version(&json!({"packageExtensions":{"host":{"dependencies":{"leaf":"npm:replacement@latest","extra":"2.0.0"}}}}),&runner).unwrap();
        let base = json!({"packages":{"host@1.0.0":{"resolution":{}}},"snapshots":{"host@1.0.0":{"dependencies":{"leaf":"replacement@1.0.0","extra":"1.0.0"}}}});
        let mut donor = base.clone();
        donor["snapshots"]["host@1.0.0"]["dependencies"]["extra"] = "2.0.0".into();
        let policy = crate::model::config::ResolutionCompatibility::new(&before, &after, &base);
        check_installed_rules(
            [&base, &donor],
            [&before, &after],
            &policy,
            &BTreeSet::new(),
            None,
        )
        .unwrap();
    }

    #[test]
    fn installed_fallback_accepts_unconditional_removal_without_publication() {
        for version in ["9.15.9", "12.29.0"] {
            let runner = version.parse().unwrap();
            let before = WorkspaceConfig::from_pnpm_version(&json!({}), &runner).unwrap();
            let settings = json!({"overrides":{"host>leaf":"-"},"packageExtensions":{"host":{"dependencies":{"leaf":"^1"}}}});
            let after = WorkspaceConfig::from_pnpm_version(&settings, &runner).unwrap();
            let base = json!({"packages":{"host@1.0.0":{"resolution":{}}},"snapshots":{"host@1.0.0":{"dependencies":{"leaf":"1.0.0"}}}});
            let mut donor = base.clone();
            donor["overrides"] = settings["overrides"].clone();
            donor["snapshots"]["host@1.0.0"] = json!({});
            let policy = crate::model::config::ResolutionCompatibility::new(&before, &after, &base);
            check_installed_rules(
                [&base, &donor],
                [&before, &after],
                &policy,
                &BTreeSet::from(["leaf"]),
                None,
            )
            .unwrap();
        }
    }

    #[test]
    fn installed_fallback_verifies_a_removed_shadowed_extension() {
        use crate::{RegistryMetadata, RegistryRequest};
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSUFU=";
        let base = json!({"packages":{"host@1.0.0":{"resolution":{"integrity":integrity}}},
            "snapshots":{"host@1.0.0":{"dependencies":{"leaf":"3.0.0"}}}});
        let mut donor = base.clone();
        donor["overrides"] = json!({"host>leaf@^1":"-"});
        let before = WorkspaceConfig::from_pnpm(
            &json!({"packageExtensions":{"host":{"dependencies":{"leaf":"^2"}}}}),
        )
        .unwrap();
        let after = WorkspaceConfig::from_pnpm(&json!({"packageExtensions":{"host":{"dependencies":{"leaf":"^1"}}},"overrides":donor["overrides"]})).unwrap();
        let policy = crate::model::config::ResolutionCompatibility::new(&before, &after, &base);
        let changed = BTreeSet::from(["leaf"]);
        let check = |installed: &Value, registry: Option<&RegistryMetadata>| {
            check_installed_rules(
                [&base, installed],
                [&before, &after],
                &policy,
                &changed,
                registry,
            )
        };
        assert!(matches!(
            check(&donor, None),
            Err(LockfileError::ResolutionRequired {
                request: Some(_),
                ..
            })
        ));
        let mut removed_without_metadata = donor.clone();
        removed_without_metadata["snapshots"]["host@1.0.0"] = json!({});
        assert!(matches!(
            check(&removed_without_metadata, None),
            Err(LockfileError::ResolutionRequired {
                request: Some(_),
                ..
            })
        ));
        for (dependencies, survives) in [(json!({"leaf":"^3"}), true), (json!({}), false)] {
            let mut registry = RegistryMetadata::default();
            registry
                .insert(
                    &RegistryRequest::Manifest {
                        name: "host".into(),
                        version: "1.0.0".into(),
                    },
                    json!({"name":"host","version":"1.0.0","dependencies":dependencies,
                  "dist":{"integrity":integrity,"tarball":"https://example.org/host.tgz"}}),
                    "https://example.org/",
                    false,
                )
                .unwrap();
            assert_eq!(check(&donor, Some(&registry)).is_ok(), survives);
            let mut removed = donor.clone();
            removed["snapshots"]["host@1.0.0"] = json!({});
            assert_eq!(check(&removed, Some(&registry)).is_ok(), !survives);
        }
    }

    #[test]
    fn shared_publication_role_uses_explicit_or_verified_hashed_binding_evidence() {
        use resolve::published::{
            EffectiveDependencyDeclaration, ExposedDependency, KnownDependencyRole,
        };
        let dual = || EffectiveDependencyDeclaration {
            role: KnownDependencyRole::Present(ExposedDependency::Ordinary {
                group: "dependencies",
                specifier: "^1".into(),
                peer_metadata: Some(("^2".into(), true)),
            }),
            overridden: false,
            peer_metadata_authoritative: true,
        };
        for (key, context, expected) in [
            ("host@1.0.0", None, "^1"),
            ("host@1.0.0(leaf@2.0.0)", None, "^2"),
            ("host@1.0.0(opaquehash)", Some(BTreeMap::new()), "^1"),
            (
                "host@1.0.0(opaquehash)",
                Some(BTreeMap::from([("leaf".into(), "2.0.0".into())])),
                "^2",
            ),
        ] {
            let (spec, role) =
                PublicationRole::constraint(dual(), key, "leaf", Some("2.0.0"), || context)
                    .unwrap();
            assert_eq!(spec.as_deref(), Some(expected));
            assert_eq!(role.group(), (expected == "^1").then_some("dependencies"));
        }
        assert!(matches!(
            PublicationRole::constraint(
                dual(),
                "host@1.0.0(opaquehash)",
                "leaf",
                Some("2.0.0"),
                || None
            ),
            Err(LockfileError::ResolutionRequired { request: None, .. })
        ));
        // A verified dependency with no recorded edge uses the ordinary
        // fallback. A peer role has to carry its corresponding binding.
        let (spec, role) =
            PublicationRole::constraint(dual(), "host@1.0.0", "leaf", None, || None).unwrap();
        assert_eq!(spec.as_deref(), Some("^1"));
        assert_eq!(role.group(), Some("dependencies"));
        for (key, context) in [
            ("host@1.0.0(leaf@1.0.0)", None),
            (
                "host@1.0.0(opaquehash)",
                Some(BTreeMap::from([("leaf".into(), "1.0.0".into())])),
            ),
        ] {
            assert!(
                PublicationRole::constraint(dual(), key, "leaf", Some("2.0.0"), || context)
                    .is_err()
            );
        }
        // A workspace peer has a recorded exact path as well as its suffix token.
        for (specifier, valid) in [
            ("link:./packages/leaf", true),
            ("link:packages/other", false),
        ] {
            let declaration = EffectiveDependencyDeclaration {
                role: KnownDependencyRole::Present(ExposedDependency::Ordinary {
                    group: "dependencies",
                    specifier: specifier.into(),
                    peer_metadata: Some(("*".into(), false)),
                }),
                overridden: true,
                peer_metadata_authoritative: true,
            };
            let result = PublicationRole::constraint(
                declaration,
                "host@1.0.0(leaf@packages+leaf)",
                "leaf",
                Some("link:packages/leaf"),
                || None,
            );
            assert_eq!(result.is_ok(), valid);
        }
        let peer = EffectiveDependencyDeclaration {
            role: KnownDependencyRole::Present(ExposedDependency::Peer("^2".into(), false)),
            overridden: false,
            peer_metadata_authoritative: true,
        };
        assert!(
            PublicationRole::constraint(peer, "host@1.0.0", "leaf", Some("2.0.0"), || None)
                .is_err()
        );
        for (key, context) in [
            ("host@1.0.0(actual@2.0.0)", None),
            (
                "host@1.0.0(opaquehash)",
                Some(BTreeMap::from([("actual".into(), "2.0.0".into())])),
            ),
        ] {
            let (spec, role) =
                PublicationRole::constraint(dual(), key, "leaf", Some("actual@2.0.0"), || context)
                    .unwrap();
            assert_eq!(spec.as_deref(), Some("^2"));
            assert!(role == PublicationRole::ExternalPeer);
        }
    }

    #[test]
    fn installed_fallback_distinguishes_ordinary_supplied_peers_from_external_bindings() {
        use crate::{RegistryMetadata, RegistryRequest};
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSUFU=";
        let runner = "12.25.1".parse().unwrap();
        let mut registry = RegistryMetadata::default();
        registry
            .insert(
                &RegistryRequest::Manifest {
                    name: "host".into(),
                    version: "1.0.0".into(),
                },
                json!({"name":"host","version":"1.0.0","dependencies":{"leaf":"^1"},
                "peerDependencies":{"leaf":"^1"},"peerDependenciesMeta":{"leaf":{"optional":true}},
                "dist":{"integrity":integrity,"tarball":"https://example.org/host.tgz"}}),
                "https://example.org/",
                false,
            )
            .unwrap();
        for remove_ordinary in [false, true] {
            let rules = |range| {
                let mut r = json!({"host>leaf:peer":range});
                if remove_ordinary {
                    r["host>leaf:prod"] = "-".into();
                }
                r
            };
            let old_rules = rules("^1");
            let final_rules = rules("^2");
            let before =
                WorkspaceConfig::from_pnpm_version(&json!({"overrides":old_rules}), &runner)
                    .unwrap();
            let after =
                WorkspaceConfig::from_pnpm_version(&json!({"overrides":final_rules}), &runner)
                    .unwrap();
            let base = json!({"overrides":old_rules,"packages":{"host@1.0.0":{"resolution":{"integrity":integrity},
                "peerDependencies":{"leaf":"^1"},"peerDependenciesMeta":{"leaf":{"optional":true}}}},
                "snapshots":{"host@1.0.0":{"dependencies":{"leaf":"1.0.0"}}}});
            let mut donor = base.clone();
            donor["overrides"] = final_rules;
            donor["packages"]["host@1.0.0"]["peerDependencies"]["leaf"] = "^2".into();
            let policy = crate::model::config::ResolutionCompatibility::new(&before, &after, &base);
            let changed = BTreeSet::from(["leaf"]);
            for (group, pin) in [
                ("dependencies", Some("1.0.0")),
                ("dependencies", Some("2.0.0")),
                ("optionalDependencies", Some("1.0.0")),
                ("dependencies", None),
            ] {
                donor["snapshots"] = json!({});
                let key = if let (true, Some(pin)) = (remove_ordinary, pin) {
                    format!("host@1.0.0(leaf@{pin})")
                } else {
                    "host@1.0.0".into()
                };
                donor["snapshots"][&key] = match pin {
                    Some(pin) => json!({(group):{"leaf":pin}}),
                    None => json!({}),
                };
                let outcome = check_installed_rules(
                    [&base, &donor],
                    [&before, &after],
                    &policy,
                    &changed,
                    Some(&registry),
                );
                // Bound external peers are validated by the peer policy, not
                // by the ordinary dependency selector. Only the proved
                // ordinary declaration requires its group and matching pin.
                assert_eq!(
                    outcome.is_ok(),
                    remove_ordinary || (group == "dependencies" && pin == Some("1.0.0")),
                    "{remove_ordinary}/{group}/{pin:?}: {outcome:?}"
                );
            }
        }
    }

    #[test]
    fn installed_fallback_uses_verified_hashed_peer_context_and_skips_unqualified_peer_checks() {
        use crate::model::checksum::{HashStyle, digest};
        use crate::{RegistryMetadata, RegistryRequest};
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSUFU=";
        let v = "12.25.1".parse().unwrap();
        let old_rules = json!({"host>leaf:peer":"^1"});
        let new_rules = json!({"host>leaf:peer":"^2"});
        let config = |rule: &Value| {
            WorkspaceConfig::from_pnpm_version(
                &json!({"overrides":rule,"peersSuffixMaxLength":4}),
                &v,
            )
            .unwrap()
        };
        let base = json!({"overrides":old_rules,"settings":{"peersSuffixMaxLength":4},"packages":{
            "host@1.0.0":{"resolution":{"integrity":integrity},"peerDependencies":{"leaf":"^1"}},
            "leaf@1.0.0":{"resolution":{}}},"snapshots":{"host@1.0.0(leaf@1.0.0)":{"dependencies":{"leaf":"1.0.0"}},"leaf@1.0.0":{}},
            "importers":{".":{"dependencies":{"host":{"specifier":"1","version":"1.0.0(leaf@1.0.0)"},"leaf":{"specifier":"1","version":"1.0.0"}}}}});
        let hash = digest("leaf@2.0.0", HashStyle::Sha256);
        let key = format!("host@1.0.0({hash})");
        let donor = json!({"overrides":new_rules,"settings":{"peersSuffixMaxLength":4},"packages":{
            "host@1.0.0":{"resolution":{"integrity":integrity},"peerDependencies":{"leaf":"^2"}},
            "leaf@2.0.0":{"resolution":{}}},"snapshots":{(&key):{"dependencies":{"leaf":"2.0.0"}},"leaf@2.0.0":{}},
            "importers":{".":{"dependencies":{"host":{"specifier":"1","version":format!("1.0.0({hash})")},"leaf":{"specifier":"2","version":"2.0.0"}}}}});
        let before = config(&old_rules);
        let after = config(&new_rules);
        let policy = crate::model::config::ResolutionCompatibility::new(&before, &after, &base);
        let changed = BTreeSet::from(["leaf"]);
        let mut registry = RegistryMetadata::default();
        registry.insert(&RegistryRequest::Manifest{name:"host".into(),version:"1.0.0".into()},
            json!({"name":"host","version":"1.0.0","dependencies":{"leaf":"^1"},"peerDependencies":{"leaf":"^1"},
                "dist":{"integrity":integrity,"tarball":"https://example.org/host.tgz"}}),"https://example.org/",false).unwrap();
        check_installed_rules(
            [&base, &donor],
            [&before, &after],
            &policy,
            &changed,
            Some(&registry),
        )
        .unwrap();
        let unqualified = json!({"host>leaf":"^2"});
        let mut ordinary = donor.clone();
        ordinary["overrides"] = unqualified.clone();
        let unqualified_cfg = config(&unqualified);
        let old_unqualified = json!({"host>leaf":"^1"});
        let mut previous = base.clone();
        previous["overrides"] = old_unqualified.clone();
        let previous_cfg = config(&old_unqualified);
        let policy = crate::model::config::ResolutionCompatibility::new(
            &previous_cfg,
            &unqualified_cfg,
            &previous,
        );
        check_installed_rules(
            [&previous, &ordinary],
            [&previous_cfg, &unqualified_cfg],
            &policy,
            &changed,
            None,
        )
        .unwrap();
    }

    #[test]
    fn installed_fallback_verifies_local_file_artifacts() {
        use crate::{RegistryMetadata, RegistryRequest};
        let runner = "12.29.0".parse().unwrap();
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSUFU=";
        let before_doc = json!({"overrides":{"host>leaf:optional":"^1"}});
        let before = WorkspaceConfig::from_pnpm_version(&before_doc, &runner).unwrap();
        let base = json!({"overrides":before_doc["overrides"],"packages":{"host@1.0.0":{"resolution":{"integrity":integrity}}},"snapshots":{"host@1.0.0":{"optionalDependencies":{"leaf":"1.0.0"}}}});
        let mut registry = RegistryMetadata::default();
        registry.insert(&RegistryRequest::Manifest{name:"host".into(),version:"1.0.0".into()},json!({"name":"host","version":"1.0.0","optionalDependencies":{"leaf":"^1"},"dist":{"integrity":integrity,"tarball":"https://example.org/host.tgz"}}),"https://example.org/",false).unwrap();
        for (file, resolution) in [
            (
                "vendor/leaf",
                json!({"type":"directory","directory":"vendor/leaf"}),
            ),
            (
                "vendor/leaf.tgz",
                json!({"tarball":"file:vendor/leaf.tgz","integrity":integrity}),
            ),
        ] {
            let selector = format!("file:{file}");
            let local = format!("leaf@{selector}");
            let after_doc = json!({"overrides":{"host>leaf:optional":selector}});
            let after = WorkspaceConfig::from_pnpm_version(&after_doc, &runner).unwrap();
            let mut donor = base.clone();
            donor["overrides"] = after_doc["overrides"].clone();
            donor["snapshots"]["host@1.0.0"]["optionalDependencies"]["leaf"] = selector.into();
            donor["snapshots"][&local] = json!({});
            donor["packages"][&local] = json!({"version":"2.0.0","resolution":resolution});
            let policy = crate::model::config::ResolutionCompatibility::new(&before, &after, &base);
            let check = |doc: &Value| {
                check_installed_rules(
                    [&base, doc],
                    [&before, &after],
                    &policy,
                    &BTreeSet::from(["leaf"]),
                    Some(&registry),
                )
            };
            check(&donor).unwrap();
            donor["packages"][&local]["resolution"] =
                json!({"type":"directory","directory":"vendor/other"});
            assert!(check(&donor).is_err());
        }
    }

    #[test]
    fn installed_fallback_retains_only_the_checked_local_optional_omission() {
        let runner = "12.29.0".parse().unwrap();
        let key = "local@file:vendor/local";
        let base = json!({"packages":{(key):{"version":"1.0.0",
            "resolution":{"type":"directory","directory":"vendor/local"}}},"snapshots":{(key):{}}});
        let before = WorkspaceConfig::from_pnpm_version(&json!({}), &runner).unwrap();
        for (role, expected) in [("optional", true), ("prod", false)] {
            let mut donor = base.clone();
            donor["overrides"] = json!({(format!("leaf:{role}")):"2.0.0"});
            let after = WorkspaceConfig::from_pnpm_version(&donor, &runner).unwrap();
            let policy = crate::model::config::ResolutionCompatibility::new(&before, &after, &base);
            let check = |donor: &Value| {
                check_installed_rules(
                    [&base, donor],
                    [&before, &after],
                    &policy,
                    &BTreeSet::from(["leaf"]),
                    None,
                )
            };
            assert_eq!(check(&donor).is_ok(), expected);
            donor["packages"][key]["resolution"]["directory"] = "vendor/changed".into();
            assert!(check(&donor).is_err());
        }
    }

    #[test]
    fn installed_fallback_checks_changed_group_only_overrides() {
        use crate::{RegistryMetadata, RegistryRequest};
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSUFU=";
        let base = json!({"packages":{"host@1.0.0":{"resolution":{"integrity":integrity}}},
            "snapshots":{"host@1.0.0":{"dependencies":{"leaf":"1.0.0"}}}});
        let mut donor = base.clone();
        donor["overrides"] = json!({"host>leaf:prod":"2.0.0"});
        let runner = "12.25.1".parse().unwrap();
        let before = WorkspaceConfig::from_pnpm_version(&json!({}), &runner).unwrap();
        let after =
            WorkspaceConfig::from_pnpm_version(&json!({"overrides":donor["overrides"]}), &runner)
                .unwrap();
        let policy = crate::model::config::ResolutionCompatibility::new(&before, &after, &base);
        let changed = BTreeSet::from(["leaf"]);
        let check = |installed: &Value, registry: Option<&RegistryMetadata>| {
            check_installed_rules(
                [&base, installed],
                [&before, &after],
                &policy,
                &changed,
                registry,
            )
        };
        assert!(matches!(
            check(&donor, None),
            Err(LockfileError::ResolutionRequired {
                request: Some(request),
                ..
            }) if matches!(request.as_ref(), RegistryRequest::Manifest { name, version } if name == "host" && version == "1.0.0")
        ));
        let mut registry = RegistryMetadata::default();
        registry.insert(&RegistryRequest::Manifest{name:"host".into(),version:"1.0.0".into()},
            json!({"name":"host","version":"1.0.0","dependencies":{"leaf":"^1"},
                "dist":{"integrity":integrity,"tarball":"https://example.org/host/-/host-1.0.0.tgz"}}),"https://example.org/",false).unwrap();
        assert!(
            matches!(check(&donor, Some(&registry)), Err(LockfileError::ResolutionRequired { request: None, path, .. }) if path == ["snapshots", "host@1.0.0", "leaf"])
        );
        donor["snapshots"]["host@1.0.0"]["dependencies"]["leaf"] = "2.0.0".into();
        check(&donor, Some(&registry)).unwrap();
        let mut patched_donor = donor.clone();
        let record = patched_donor["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove("host@1.0.0")
            .unwrap();
        patched_donor["snapshots"]["host@1.0.0(patch_hash=abc)"] = record;
        assert!(matches!(check(&patched_donor, Some(&registry)),
            Err(LockfileError::ResolutionRequired { request: None, path, .. })
            if path == ["snapshots", "host@1.0.0(patch_hash=abc)", "leaf"]));
        let mut patched_base = base.clone();
        let original = patched_base["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove("host@1.0.0")
            .unwrap();
        patched_base["snapshots"]["host@1.0.0(patch_hash=abc)"] = original;
        let patched_policy =
            crate::model::config::ResolutionCompatibility::new(&before, &after, &patched_base);
        assert!(
            check_installed_rules(
                [&patched_base, &patched_donor],
                [&before, &after],
                &patched_policy,
                &changed,
                None,
            )
            .is_err()
        );
        let mut linked = donor.clone();
        linked["overrides"] = json!({"host>leaf:prod":"link:./local"});
        let link_config =
            WorkspaceConfig::from_pnpm_version(&json!({"overrides":linked["overrides"]}), &runner)
                .unwrap();
        let linked_policy =
            crate::model::config::ResolutionCompatibility::new(&before, &link_config, &base);
        for (pin, expected) in [("link:local", true), ("link:other", false)] {
            linked["snapshots"]["host@1.0.0"]["dependencies"]["leaf"] = pin.into();
            assert_eq!(
                check_installed_rules(
                    [&base, &linked],
                    [&before, &link_config],
                    &linked_policy,
                    &changed,
                    Some(&registry)
                )
                .is_ok(),
                expected
            );
        }
        // Both installed graphs can omit an edge removed by the old rule.
        // A changed role must still be checked with the publication.
        let mut removed = base.clone();
        removed["overrides"] = json!({"host>leaf:prod":"-"});
        removed["snapshots"]["host@1.0.0"] = json!({});
        let removed_config =
            WorkspaceConfig::from_pnpm_version(&json!({"overrides":removed["overrides"]}), &runner)
                .unwrap();
        let missing_policy =
            crate::model::config::ResolutionCompatibility::new(&removed_config, &after, &removed);
        let mut missing_edge = donor.clone();
        missing_edge["snapshots"]["host@1.0.0"] = json!({});
        let check_missing = |registry| {
            check_installed_rules(
                [&removed, &missing_edge],
                [&removed_config, &after],
                &missing_policy,
                &changed,
                registry,
            )
        };
        assert!(matches!(
            check_missing(None),
            Err(LockfileError::ResolutionRequired {
                request: Some(_),
                ..
            })
        ));
        assert!(check_missing(Some(&registry)).is_err());
    }

    #[test]
    fn installed_fallback_requires_the_same_competing_rule_evidence() {
        use crate::{RegistryMetadata, RegistryRequest};
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
        let base = json!({"packages":{"host@1.0.0":{"resolution":{"integrity":integrity}}},
            "snapshots":{"host@1.0.0":{"dependencies":{"leaf":"1.0.0"}}}});
        let rules = json!({"host>leaf":"1.0.0","host>leaf@^2":"2.0.0"});
        let mut donor = base.clone();
        donor["overrides"] = rules.clone();
        let before = WorkspaceConfig::default();
        let after = WorkspaceConfig::from_pnpm(&json!({"overrides":rules})).unwrap();
        let policy = crate::model::config::ResolutionCompatibility::new(&before, &after, &base);
        let changed = BTreeSet::from(["leaf"]);
        let check = |installed: &Value, registry: Option<&RegistryMetadata>| {
            check_installed_rules(
                [&base, installed],
                [&before, &after],
                &policy,
                &changed,
                registry,
            )
        };
        assert!(
            matches!(check(&donor,None),Err(LockfileError::ResolutionRequired{request:Some(request),..})
            if matches!(request.as_ref(),RegistryRequest::Manifest{name,..} if name=="host"))
        );
        for authored_group in ["dependencies", "optionalDependencies"] {
            for (selector, valid) in [("^1", true), ("^2", false)] {
                let mut registry = RegistryMetadata::default();
                registry.insert(&RegistryRequest::Manifest{name:"host".into(),version:"1.0.0".into()},
                    json!({"name":"host","version":"1.0.0",(authored_group):{"leaf":selector},
                        "dist":{"integrity":integrity,"tarball":"https://example.org/host/-/host-1.0.0.tgz"}}),"https://example.org/",false).unwrap();
                for installed_group in ["dependencies", "optionalDependencies"] {
                    let mut candidate = donor.clone();
                    candidate["snapshots"]["host@1.0.0"] =
                        json!({(installed_group):{"leaf":"1.0.0"}});
                    assert_eq!(
                        check(&candidate, Some(&registry)).is_ok(),
                        valid && authored_group == installed_group,
                        "{authored_group}, {installed_group}, {selector}"
                    );
                }
                let mut missing = donor.clone();
                missing["snapshots"]["host@1.0.0"] = json!({});
                let result = check(&missing, Some(&registry));
                if authored_group == "optionalDependencies" {
                    result.unwrap();
                } else {
                    assert!(
                        matches!(result,Err(LockfileError::ResolutionRequired{path,..})
                        if path==["snapshots","host@1.0.0","leaf"])
                    );
                }
            }
        }
        // A competing rule may also remove an independently published edge.
        let mut removed = donor.clone();
        removed["overrides"] = json!({"host>leaf":"1.0.0","host>leaf@^2":"-"});
        let remove_config =
            WorkspaceConfig::from_pnpm(&json!({"overrides":removed["overrides"]})).unwrap();
        let removal_policy =
            crate::model::config::ResolutionCompatibility::new(&before, &remove_config, &base);
        let mut registry = RegistryMetadata::default();
        registry.insert(&RegistryRequest::Manifest{name:"host".into(),version:"1.0.0".into()},
            json!({"name":"host","version":"1.0.0","dependencies":{"leaf":"^2"},
                "dist":{"integrity":integrity,"tarball":"https://example.org/host/-/host-1.0.0.tgz"}}),"https://example.org/",false).unwrap();
        assert!(
            check_installed_rules(
                [&base, &removed],
                [&before, &remove_config],
                &removal_policy,
                &changed,
                Some(&registry)
            )
            .is_err()
        );
        removed["snapshots"]["host@1.0.0"] = json!({});
        check_installed_rules(
            [&base, &removed],
            [&before, &remove_config],
            &removal_policy,
            &changed,
            Some(&registry),
        )
        .unwrap();
    }

    #[test]
    fn installed_fallback_checks_exact_releases_using_the_selected_runner() {
        use crate::{RegistryMetadata, RegistryRequest};
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
        let version = "11.28.12".parse().unwrap();
        let replacement = "1.0.900719925474100";
        assert!(replacement.parse::<node_semver::Range>().is_err());
        let before = WorkspaceConfig::from_pnpm_version(&json!({}), &version).unwrap();
        assert!(before.valid_version(replacement));
        let base = json!({"packages":{"host@1.0.0":{"resolution":{"integrity":integrity}}},
            "snapshots":{"host@1.0.0":{"dependencies":{"leaf":"1.0.0"}}}});
        let rules = json!({"host>leaf":replacement,"host>leaf@^2":"2.0.0"});
        let after =
            WorkspaceConfig::from_pnpm_version(&json!({"overrides":rules}), &version).unwrap();
        let policy = crate::model::config::ResolutionCompatibility::new(&before, &after, &base);
        let changed = BTreeSet::from(["leaf"]);
        let mut registry = RegistryMetadata::default();
        registry.insert(&RegistryRequest::Manifest{name:"host".into(),version:"1.0.0".into()},
            json!({"name":"host","version":"1.0.0","dependencies":{"leaf":"^1"},
                "dist":{"integrity":integrity,"tarball":"https://example.org/host/-/host-1.0.0.tgz"}}),"https://example.org/",false).unwrap();
        let mut candidate = base.clone();
        candidate["overrides"] = rules;
        for (pin, valid) in [("1.0.0", false), (replacement, true)] {
            candidate["snapshots"]["host@1.0.0"]["dependencies"]["leaf"] = pin.into();
            assert_eq!(
                check_installed_rules(
                    [&base, &candidate],
                    [&before, &after],
                    &policy,
                    &changed,
                    Some(&registry)
                )
                .is_ok(),
                valid,
                "{pin}"
            );
        }
    }

    #[test]
    fn installed_fallback_proves_the_promoted_ordinary_role_from_publication() {
        use crate::{RegistryMetadata, RegistryRequest};
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSUFU=";
        let version = "9.15.9".parse().unwrap();
        let old_rules = json!({"host>leaf":"npm:replacement@1.0.0"});
        let new_rules =
            json!({"host>leaf":"npm:replacement@2.0.0","host>leaf@^2":"npm:replacement@3.0.0"});
        let before =
            WorkspaceConfig::from_pnpm_version(&json!({"overrides":old_rules}), &version).unwrap();
        let after =
            WorkspaceConfig::from_pnpm_version(&json!({"overrides":new_rules}), &version).unwrap();
        // A non-range override promoted the authored peer to an ordinary
        // dependency on this runner, so there is no ordinary declaration
        // in the publication or peer metadata in the locked package.
        let base = json!({"overrides":old_rules,"packages":{"host@1.0.0":{"resolution":{"integrity":integrity}}},
            "snapshots":{"host@1.0.0":{"dependencies":{"leaf":"replacement@1.0.0"}}}});
        let policy = crate::model::config::ResolutionCompatibility::new(&before, &after, &base);
        let changed = BTreeSet::from(["leaf"]);
        let mut registry = RegistryMetadata::default();
        registry.insert(&RegistryRequest::Manifest{name:"host".into(),version:"1.0.0".into()},
            json!({"name":"host","version":"1.0.0","peerDependencies":{"leaf":"^1"},
                "dist":{"integrity":integrity,"tarball":"https://example.org/host/-/host-1.0.0.tgz"}}),"https://example.org/",false).unwrap();
        let mut donor = base.clone();
        donor["overrides"] = new_rules;
        for (pin, valid) in [("replacement@1.0.0", false), ("replacement@2.0.0", true)] {
            donor["snapshots"]["host@1.0.0"]["dependencies"]["leaf"] = pin.into();
            assert_eq!(
                check_installed_rules(
                    [&base, &donor],
                    [&before, &after],
                    &policy,
                    &changed,
                    Some(&registry)
                )
                .is_ok(),
                valid,
                "{pin}"
            );
        }
    }

    #[test]
    fn fixed_rule_check_requires_a_changed_applicable_unconditional_replacement() {
        let cfg = WorkspaceConfig::default();
        let contexts = [
            (json!({}), None),
            (json!({"leaf":"1.0.0"}), Some("1.0.0")),
            (json!({"leaf":"2.0.0"}), Some("2.0.0")),
            (json!({"leaf@^1":"2.0.0"}), None),
            (json!({"consumer>leaf":"2.0.0"}), Some("2.0.0")),
            (json!({"other>leaf":"2.0.0"}), None),
        ];
        for (left, _) in &contexts {
            let before = json!({"overrides":left});
            let old = manifest::Overrides::new(&before, &cfg);
            for (right, replacement) in &contexts {
                let after = json!({"overrides":right});
                let new = manifest::Overrides::new(&after, &cfg);
                for changed in [false, true] {
                    let expected = changed && left != right && replacement.is_some();
                    assert_eq!(
                        changed_fixed_rule(&old, &new, "leaf", "consumer", "1.2.0", changed),
                        expected,
                        "{left} -> {right} changed={changed}"
                    );
                }
            }
        }
    }
}
