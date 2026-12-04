//! Choose a compatible direct dependency pin from workspace, locked or published inputs.
use super::{Pin, PinSelector};
use crate::resolve::{PUBLISHED, opaque, preference, published};
use crate::{
    LockfileError, RegistryRequest, Value,
    model::{
        catalog::accepts_pin_from,
        error::missing,
        graph, patch,
        pin::{self, reference},
        schema,
        workspace_links::{injected, same_link_pin},
    },
};

#[derive(Clone, Copy)]
enum CandidatePass {
    Exact,
    Compatible,
    Rebuild,
}

#[derive(Clone, Copy)]
struct ImporterDependency<'a> {
    id: &'a str,
    name: &'a str,
    specifier: &'a str,
    release: Option<&'a str>,
}

impl PinSelector<'_, '_> {
    pub(super) fn select(
        &self,
        name: &str,
        group: &str,
        specifier: &str,
        id: &str,
        package: &Value,
        alternative: bool,
    ) -> Result<Pin, LockfileError> {
        let Self {
            context,
            sources,
            output,
            workspace_packages,
        } = self;
        let docs = sources.documents();
        let configuration = context.configuration;
        let specifier = configuration.registry_specifier(specifier);
        let resolved = workspace_packages.resolve(name, specifier, id, package)?;
        let local = resolved.as_ref().map(|(link, _)| link);
        if specifier.starts_with("workspace:") && !injected(name, package, context.configuration) {
            let link = local.ok_or_else(|| {
                missing(
                    &["importers", id, group, name],
                    format!("no locked resolution satisfies {specifier}"),
                )
            })?;
            return Ok(Pin {
                side: context.target.index(),
                key: link.clone(),
                reference: link.clone(),
                borrowed: false,
            });
        }
        let target = context.target.index();
        let preferred_local = |key: &str| -> Option<Pin> {
            let (link, package) = resolved.as_ref()?;
            let workspace_version = package.as_ref()?["version"]
                .as_str()?
                .parse::<node_semver::Version>()
                .ok()?;
            let (_, version) = pin::package_key(key).rsplit_once('@')?;
            let locked = version.parse::<node_semver::Version>().ok()?;
            let prefer = context
                .configuration
                .resolution
                .parameters
                .get("preferWorkspacePackages")
                .is_some_and(|v| v == true);
            (workspace_version >= locked || prefer).then(|| Pin {
                side: target,
                key: link.clone(),
                reference: link.clone(),
                borrowed: false,
            })
        };
        // A configuration edit elsewhere in the workspace need not displace
        // the mainline's direct pin. Assembly still verifies its entire closure.
        if !alternative
            && context.configurations[target].matches_pnpm(context.configuration)
            && !sources.inputs[target].matches_configuration
            && sources.inputs[target].unchanged_rules
            && let Some(pin) = preference::dependency(docs[target], id, name)
            && accepts_pin_from(
                name,
                specifier,
                pin,
                output,
                docs[target],
                Some(configuration),
            )
        {
            let key = graph::snapshot_key(name, pin, graph::section(docs[target], "snapshots"));
            if sources.inputs[target].compatibility.unchanged(&key)
                && docs[target]["snapshots"].get(&key).is_some()
                && sources.authorized_patch(&key, output)
            {
                return Ok(preferred_local(&key).unwrap_or_else(|| Pin {
                    side: target,
                    key,
                    reference: pin.to_owned(),
                    borrowed: false,
                }));
            }
        }
        let mut dependency = ImporterDependency {
            id,
            name,
            specifier,
            release: None,
        };
        // Repair may rebind peers of a retained release. Only a new or
        // incompatible declaration allows the registry to select another release.
        let retained = if sources.repair && local.is_none() {
            self.retained_release(dependency)
        } else {
            None
        };
        dependency.release = retained.as_deref();
        let selected = self
            .locked_pin(dependency, local, alternative)
            .or_else(|| match dependency.release {
                Some(key) => self.publication_pin(name, key),
                None => self.published_pin(name, specifier),
            })
            .ok_or_else(|| {
                let path = ["importers", id, group, name];
                if let Some(key) = retained {
                    return published::missing_locked(&path, &key, configuration, sources.registry)
                        .unwrap_or_else(|| {
                            missing(&path, "missing instance of the locked release")
                        });
                }
                published::need_version(
                    &path,
                    name,
                    specifier,
                    configuration,
                    sources.registry,
                    format!("no locked resolution satisfies {specifier}"),
                )
            })?;
        Ok(preferred_local(&selected.key).unwrap_or(selected))
    }

    fn retained_release(&self, dependency: ImporterDependency<'_>) -> Option<String> {
        let doc = self.sources.inputs[self.context.target.index()].document;
        let importer = doc["importers"].get(dependency.id)?;
        let snapshots = graph::section(doc, "snapshots");
        let dep = schema::DEPENDENCY_GROUPS
            .iter()
            .find_map(|group| importer[*group].get(dependency.name))?;
        let reference = dep["version"].as_str()?;
        let key = graph::repair_snapshot_key(dependency.name, reference, snapshots);
        let config = self.context.configuration;
        let range = config.catalog_specifier(dependency.name, dependency.specifier)?;
        let release = pin::package_key(&key);
        let request = RegistryRequest::version(
            dependency.name,
            pin::pinned_specifier(range, reference, Some(config)),
        )?;
        (RegistryRequest::manifest(release)?.name() == request.name()
            && pin::retains_declared_release(
                dependency.name,
                dependency.specifier,
                range,
                reference,
                dep["specifier"].as_str(),
                config,
            ))
        .then(|| release.to_owned())
    }

    fn locked_pin(
        &self,
        dependency: ImporterDependency<'_>,
        local: Option<&String>,
        alternative: bool,
    ) -> Option<Pin> {
        let mut order = self.sources.order;
        let other = self.context.target.other_index();
        if alternative {
            order.sort_by_key(|side| *side != other);
        }
        let mut unpatched = None;
        for pass in [
            CandidatePass::Exact,
            CandidatePass::Compatible,
            CandidatePass::Rebuild,
        ] {
            if self.sources.prefer_baseline && matches!(pass, CandidatePass::Exact) {
                continue;
            }
            for side in order {
                if !self.matches_pass(side, pass) {
                    continue;
                }
                if let Some(pin) = self.importer_pin(dependency, local, side, pass, &mut unpatched)
                {
                    return Some(pin);
                }
                // An alternate branch can witness an artifact through a transitive edge.
                if alternative
                    && side == other
                    && let Some(pin) = self.alternative_pin(dependency, side, pass)
                {
                    return Some(pin);
                }
            }
            if let Some(link) = local {
                return Some(Pin {
                    side: self.context.target.index(),
                    key: link.clone(),
                    reference: link.clone(),
                    borrowed: false,
                });
            }
            if let Some(pin) = self.transitive_pin(dependency, pass, &mut unpatched) {
                return Some(pin);
            }
        }
        unpatched
    }

    fn matches_pass(&self, side: usize, pass: CandidatePass) -> bool {
        self.sources.prefer_baseline
            || self.sources.inputs[side].matches_configuration
                == matches!(pass, CandidatePass::Exact)
    }

    fn importer_pin(
        &self,
        dependency: ImporterDependency<'_>,
        local: Option<&String>,
        side: usize,
        pass: CandidatePass,
        unpatched: &mut Option<Pin>,
    ) -> Option<Pin> {
        let ImporterDependency { id, name, .. } = dependency;
        let source = &self.sources.inputs[side];
        let importer = source.document.get("importers")?.get(id)?;
        let snapshots = graph::section(source.document, "snapshots");
        for group in schema::DEPENDENCY_GROUPS {
            let Some(dep) = importer.get(group).and_then(|v| v.get(name)) else {
                continue;
            };
            let Some(reference) = dep.get("version").and_then(Value::as_str) else {
                continue;
            };
            let key = graph::snapshot_key(name, reference, snapshots);
            let matches_specifier = match dependency.release {
                Some(release) => pin::package_key(&key) == release,
                None => {
                    local.is_some_and(|pin| same_link_pin(pin, reference))
                        || accepts_pin_from(
                            name,
                            dependency.specifier,
                            reference,
                            self.output,
                            source.document,
                            Some(self.context.configuration),
                        )
                        || dep["specifier"].as_str() == Some(dependency.specifier)
                            && (opaque(dependency.specifier)
                                || pin::recorded_tag_alias(name, dependency.specifier, reference))
                }
            };
            if !matches_specifier
                || !source.compatibility.accepts(&key)
                || source.compatibility.unchanged(&key) == matches!(pass, CandidatePass::Rebuild)
            {
                continue;
            }
            if reference.starts_with("link:") {
                return Some(Pin {
                    side,
                    key,
                    reference: reference.to_owned(),
                    borrowed: false,
                });
            }
            // The importer already pinned this release. A fetched publication can
            // fill its missing snapshot without asking the registry to select again.
            if self.sources.repair
                && self.sources.registry.is_some()
                && !snapshots.is_some_and(|map| map.contains_key(&key))
            {
                let published = self.sources.inputs[PUBLISHED].document;
                let candidate =
                    graph::snapshot_key(name, reference, graph::section(published, "snapshots"));
                if published["snapshots"].get(&candidate).is_some()
                    && self.sources.authorized_patch(&candidate, self.output)
                {
                    return Some(Pin {
                        side: PUBLISHED,
                        key: candidate,
                        reference: reference.into(),
                        borrowed: true,
                    });
                }
            }
            if source
                .document
                .get("snapshots")
                .and_then(|records| records.get(&key))
                .is_some()
                && let Ok(desired) = self.sources.desired_patch(&key, self.output)
            {
                let borrowed = !self.sources.prefer_baseline && desired != patch::hash_in_key(&key);
                let pin = Pin {
                    side,
                    key,
                    reference: reference.to_owned(),
                    borrowed,
                };
                if !borrowed {
                    return Some(pin);
                }
                unpatched.get_or_insert(pin);
            }
        }
        None
    }

    fn alternative_pin(
        &self,
        dependency: ImporterDependency<'_>,
        side: usize,
        pass: CandidatePass,
    ) -> Option<Pin> {
        let ImporterDependency {
            id,
            name,
            specifier,
            ..
        } = dependency;
        let docs = self.sources.documents();
        let mainline = docs[self.context.target.index()];
        let old = preference::dependency(mainline, id, name)?;
        let old_key = graph::snapshot_key(name, old, graph::section(mainline, "snapshots"));
        let locator = pin::package_key(&old_key);
        let (actual, _) = locator.rsplit_once('@')?;
        for &(source, key) in self.sources.candidates().get(actual).into_iter().flatten() {
            if source != side
                || pin::package_key(key) != locator
                || self.sources.inputs[side].compatibility.unchanged(key)
                    == matches!(pass, CandidatePass::Rebuild)
                || !self.sources.authorized_patch(key, self.output)
                || !preference::ordinary_edges_match(mainline, &old_key, docs[side], key, true)
            {
                continue;
            }
            let version = reference(name, key);
            if accepts_pin_from(
                name,
                specifier,
                &version,
                self.output,
                docs[side],
                Some(self.context.configuration),
            ) {
                return Some(Pin {
                    side,
                    key: key.to_owned(),
                    reference: version,
                    borrowed: true,
                });
            }
        }
        None
    }

    fn transitive_pin(
        &self,
        dependency: ImporterDependency<'_>,
        pass: CandidatePass,
        unpatched: &mut Option<Pin>,
    ) -> Option<Pin> {
        let ImporterDependency {
            name, specifier, ..
        } = dependency;
        let configuration = self.context.configuration;
        let catalog_specifier = specifier.strip_prefix("catalog:").and_then(|catalog| {
            self.output
                .get("catalogs")?
                .get(if catalog.is_empty() {
                    "default"
                } else {
                    catalog
                })?
                .get(name)?
                .get("specifier")?
                .as_str()
        });
        let (actual, _) =
            configuration.registry_request(name, catalog_specifier.unwrap_or(specifier));
        for &(side, key) in self.sources.candidates().get(actual).into_iter().flatten() {
            if side == PUBLISHED
                || dependency
                    .release
                    .is_some_and(|r| r != pin::package_key(key))
                || !self.matches_pass(side, pass)
                || self.sources.inputs[side].compatibility.unchanged(key)
                    == matches!(pass, CandidatePass::Rebuild)
            {
                continue;
            }
            let version = reference(name, key);
            if (dependency.release.is_some()
                || accepts_pin_from(
                    name,
                    specifier,
                    &version,
                    self.output,
                    self.sources.inputs[side].document,
                    Some(configuration),
                ))
                && let Ok(desired) = self.sources.desired_patch(key, self.output)
            {
                let pin = Pin {
                    side,
                    key: key.to_owned(),
                    reference: version,
                    borrowed: true,
                };
                if desired == patch::hash_in_key(key) {
                    return Some(pin);
                }
                unpatched.get_or_insert(pin);
            }
        }
        None
    }

    fn published_pin(&self, name: &str, specifier: &str) -> Option<Pin> {
        let registry = self.sources.registry?;
        let configuration = self.context.configuration;
        let effective = configuration.catalog_specifier(name, specifier)?;
        let (actual, selector) = configuration.registry_request(name, effective);
        let choice = registry.selected_direct(actual, selector)?;
        self.publication_pin(name, choice)
    }

    fn publication_pin(&self, name: &str, choice: &str) -> Option<Pin> {
        let (actual, _) = choice.rsplit_once('@')?;
        self.sources
            .candidates()
            .get(actual)?
            .iter()
            .find_map(|&(side, key)| {
                (side == PUBLISHED && choice == pin::package_key(key)).then(|| Pin {
                    side,
                    key: key.to_owned(),
                    reference: reference(name, key),
                    borrowed: true,
                })
            })
    }
}
