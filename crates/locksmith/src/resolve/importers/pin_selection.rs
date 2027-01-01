//! Choose a compatible direct dependency pin from workspace, locked or published inputs.
use super::{Pin, PinSelector};
use crate::resolve::{PUBLISHED, opaque, preference, published};
use crate::{
    LockfileError, RegistryRequest, Value,
    model::{
        error::missing,
        graph, patch,
        pin::{self, reference},
        schema,
        workspace_links::{LinkEvidence, injected, prefers_member, same_link_pin},
    },
};

#[derive(Clone, Copy)]
enum CandidatePass {
    Exact,
    Compatible,
    Rebuild,
}

/// A workspace injection needs a checked importer witness. A coincidentally
/// matching catalog header or a transitive occurrence is never sufficient.
#[derive(Clone, Copy)]
enum PinSearch<'a> {
    InjectedWorkspace,
    Ordinary { local: Option<&'a String> },
}

#[derive(Clone, Copy)]
struct ImporterDependency<'a> {
    id: &'a str,
    name: &'a str,
    declared: &'a str,
    specifier: &'a str,
    release: Option<pin::PackageKey<&'a str>>,
}

impl PinSelector<'_, '_> {
    pub(super) fn select(
        &self,
        name: &str,
        group: &str,
        specifier: &str,
        id: &str,
        package: &Value,
        preferred: Option<usize>,
    ) -> Result<Pin, LockfileError> {
        let Self {
            context,
            sources,
            output,
            workspace_packages,
        } = self;
        let docs = sources.documents();
        let configuration = context.configuration;
        let evidence =
            workspace_packages.link_evidence(id, group, name, specifier, &docs, context.registry);
        let target = context.target.index();
        let recorded = self.source_order(preferred).map(|side| docs[side]);
        let resolved =
            workspace_packages.resolve(name, specifier, id, group, evidence, recorded)?;
        let local = resolved.as_ref().map(|(link, _)| link);
        let declared = specifier;
        let specifier = configuration.registry_specifier(declared);
        let mut dependency = ImporterDependency {
            id,
            name,
            declared,
            specifier,
            release: None,
        };
        if configuration
            .catalog_specifier(name, declared)
            .is_some_and(|s| s.starts_with("workspace:"))
        {
            let unresolved = || {
                missing(
                    &["importers", id, group, name],
                    format!("no locked resolution satisfies {declared}"),
                )
            };
            if injected(name, package, configuration) {
                return self
                    .locked_pin(dependency, PinSearch::InjectedWorkspace, preferred)
                    .ok_or_else(unresolved);
            }
            let link = local.ok_or_else(unresolved)?;
            let reference = docs[target]["importers"][id][group][name]["version"]
                .as_str()
                .filter(|prior| same_link_pin(prior, link))
                .unwrap_or(link);
            return Ok(Pin::link(target, reference.to_owned()));
        }
        let preferred_local = |key: &pin::SnapshotKey<String>| -> Option<Pin> {
            let (link, package) = resolved.as_ref()?;
            prefers_member(configuration, package.as_ref()?, key.package().as_str())
                .then(|| Pin::link(target, link.clone()))
        };
        // A configuration edit elsewhere in the workspace need not displace
        // the mainline's direct pin. Assembly still verifies its entire closure.
        if preferred.is_none()
            && context.configurations[target].matches_pnpm(context.configuration)
            && !sources.inputs[target].matches_configuration
            && sources.inputs[target].unchanged_rules
            && let Some(pin) = preference::dependency(docs[target], id, name)
            && sources.accepts_pin_from(name, specifier, pin, output, docs[target])
            && let Some(locator) = pin::SnapshotLocator::from_raw(pin)
        {
            let key = schema::typed_snapshot_key(
                name,
                locator,
                graph::section(docs[target], "snapshots"),
            );
            if sources.inputs[target].compatibility.unchanged(key.as_str())
                && docs[target]["snapshots"].get(key.as_str()).is_some()
                && sources.authorized_patch(key.as_str(), output)
            {
                return Ok(preferred_local(&key)
                    .unwrap_or_else(|| Pin::snapshot(target, key, pin.to_owned(), false)));
            }
        }
        // Repair may rebind peers of a retained release. Only a new or
        // incompatible declaration allows the registry to select another release.
        let retained = if sources.repair && local.is_none() {
            self.retained_release(dependency)
        } else {
            None
        };
        // Keep the release that outranked the workspace member. An older
        // transitive pin cannot stand in for that direct selection.
        dependency.release = retained
            .as_ref()
            .map(|key| pin::PackageKey::from_record(key.as_str()))
            .or(match evidence {
                LinkEvidence::Fresh(Some(key)) => Some(pin::PackageKey::from_record(key)),
                _ => None,
            });
        let selected = self
            .locked_pin(dependency, PinSearch::Ordinary { local }, preferred)
            .or_else(|| match dependency.release {
                Some(key) => self.publication_pin(name, key),
                None => self.published_pin(name, specifier),
            })
            .ok_or_else(|| {
                let path = ["importers", id, group, name];
                if let Some(key) = dependency.release {
                    let key = key.into_str();
                    return published::missing_locked(&path, key, configuration, sources.registry)
                        .unwrap_or_else(|| {
                            missing(&path, "missing instance of the locked release")
                        });
                }
                published::need_publication(
                    &path,
                    sources.registry_request(name, specifier),
                    configuration,
                    sources.registry,
                    format!("no locked resolution satisfies {specifier}"),
                )
            })?;
        Ok(selected
            .snapshot_key()
            .and_then(preferred_local)
            .unwrap_or(selected))
    }

    fn retained_release(
        &self,
        dependency: ImporterDependency<'_>,
    ) -> Option<pin::PackageKey<String>> {
        let doc = self.sources.inputs[self.context.target.index()].document;
        let importer = doc["importers"].get(dependency.id)?;
        let snapshots = graph::section(doc, "snapshots");
        let dep = schema::DEPENDENCY_GROUPS
            .iter()
            .find_map(|group| importer[*group].get(dependency.name))?;
        let reference = pin::ImporterReference::from_record(dep)?;
        let locator = reference.snapshot()?;
        let key = pin::SnapshotKey::from_record_owned(graph::repair_snapshot_key(
            dependency.name,
            locator.as_str(),
            snapshots,
        ));
        let reference = reference.as_str();
        let config = self.context.configuration;
        let range = config.catalog_specifier(dependency.name, dependency.specifier)?;
        let release = key.package();
        let request = if schema::catalog_name(dependency.specifier).is_some() {
            self.sources
                .registry_request(dependency.name, dependency.specifier)
        } else {
            RegistryRequest::version(
                dependency.name,
                pin::pinned_specifier(range, reference, Some(config)),
                config.runner_semantics(),
            )
        }?;
        (RegistryRequest::manifest(release.as_str())?.name() == request.name()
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

    fn source_order(&self, preferred: Option<usize>) -> [usize; 4] {
        let mut order = self.sources.order;
        if let Some(side) = preferred {
            order.sort_by_key(|choice| *choice != side);
        }
        order
    }

    fn locked_pin(
        &self,
        dependency: ImporterDependency<'_>,
        search: PinSearch<'_>,
        preferred: Option<usize>,
    ) -> Option<Pin> {
        let order = self.source_order(preferred);
        let local = match search {
            PinSearch::InjectedWorkspace => None,
            PinSearch::Ordinary { local } => local,
        };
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
                if matches!(search, PinSearch::Ordinary { .. })
                    && preferred == Some(side)
                    && let Some(pin) = self.alternative_pin(dependency, side, pass)
                {
                    return Some(pin);
                }
            }
            if let PinSearch::InjectedWorkspace = search {
                continue;
            }
            if let Some(link) = local {
                return Some(Pin::link(self.context.target.index(), link.clone()));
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
            let Some(importer_reference) = pin::ImporterReference::from_record(dep) else {
                continue;
            };
            let reference = importer_reference.as_str();
            let key = graph::snapshot_key(name, reference, snapshots);
            let matches_specifier = if let Some(release) = dependency.release {
                pin::SnapshotKey::from_record(&key).package() == release
            } else if let Some(accepted) = self.workspace_packages.accepts_local_pin(
                source.document,
                id,
                name,
                dependency.declared,
                dep,
                local.map(String::as_str),
            ) {
                accepted
            } else {
                self.sources.accepts_pin_from(
                    name,
                    dependency.specifier,
                    reference,
                    self.output,
                    source.document,
                ) || dep["specifier"].as_str() == Some(dependency.specifier)
                    && (opaque(dependency.specifier)
                        || pin::recorded_alias(
                            name,
                            dependency.specifier,
                            reference,
                            self.context.configuration,
                        )
                        || self.sources.catalogs.keeps_consumer(
                            name,
                            dependency.specifier,
                            reference,
                            self.output,
                            source.document,
                        ))
            };
            if !matches_specifier
                || !source.compatibility.accepts(&key)
                || source.compatibility.unchanged(&key) == matches!(pass, CandidatePass::Rebuild)
            {
                continue;
            }
            if importer_reference.link_path().is_some() {
                return Some(Pin::link(side, reference.to_owned()));
            }
            let key = pin::SnapshotKey::from_record_owned(key);
            // The importer already pinned this release. A fetched publication can
            // fill its missing snapshot without asking the registry to select again.
            if self.sources.repair
                && self.sources.registry.is_some()
                && !snapshots.is_some_and(|map| map.contains_key(key.as_str()))
            {
                let published = self.sources.inputs[PUBLISHED].document;
                let candidate = schema::typed_snapshot_key(
                    name,
                    importer_reference.snapshot().expect("not a link"),
                    graph::section(published, "snapshots"),
                );
                if published["snapshots"].get(candidate.as_str()).is_some()
                    && self
                        .sources
                        .authorized_patch(candidate.as_str(), self.output)
                {
                    return Some(Pin::snapshot(PUBLISHED, candidate, reference.into(), true));
                }
            }
            if source
                .document
                .get("snapshots")
                .and_then(|records| records.get(key.as_str()))
                .is_some()
                && let Ok(desired) = self.sources.desired_patch(key.as_str(), self.output)
            {
                let borrowed =
                    !self.sources.prefer_baseline && desired != patch::hash_in_key(key.as_str());
                let pin = Pin::snapshot(side, key, reference.to_owned(), borrowed);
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
        let old_key = schema::typed_snapshot_key(
            name,
            pin::SnapshotLocator::from_raw(old)?,
            graph::section(mainline, "snapshots"),
        );
        let locator = old_key.package();
        let (actual, _) = pin::package_parts(locator.as_str())?;
        for &(source, key) in self.sources.candidates().get(actual).into_iter().flatten() {
            if source != side
                || key.package() != locator
                || self.sources.inputs[side]
                    .compatibility
                    .unchanged(key.as_str())
                    == matches!(pass, CandidatePass::Rebuild)
                || !self.sources.authorized_patch(key.as_str(), self.output)
                || !preference::ordinary_edges_match(
                    mainline,
                    old_key.as_str(),
                    docs[side],
                    key.as_str(),
                    true,
                )
            {
                continue;
            }
            let version = reference(name, key.as_str());
            if self.sources.snapshot_accepts_pin_from(
                name,
                specifier,
                &version,
                self.output,
                docs[side],
            ) {
                return Some(Pin::snapshot(side, key.to_owned(), version, true));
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
        // A retained release already identifies the registry package; do
        // not derive another candidate bucket from its original declaration.
        let actual = if let Some(release) = dependency.release {
            release.into_str().rsplit_once('@')?.0
        } else {
            self.sources.registry_target(name, specifier)?.0
        };
        for &(side, key) in self.sources.candidates().get(actual).into_iter().flatten() {
            if side == PUBLISHED
                || dependency.release.is_some_and(|r| r != key.package())
                || !self.matches_pass(side, pass)
                || self.sources.inputs[side]
                    .compatibility
                    .unchanged(key.as_str())
                    == matches!(pass, CandidatePass::Rebuild)
            {
                continue;
            }
            let version = reference(name, key.as_str());
            if (dependency.release.is_some()
                || self.sources.accepts_pin_from(
                    name,
                    specifier,
                    &version,
                    self.output,
                    self.sources.inputs[side].document,
                ))
                && let Ok(desired) = self.sources.desired_patch(key.as_str(), self.output)
            {
                let pin = Pin::snapshot(side, key.to_owned(), version, true);
                if desired == patch::hash_in_key(key.as_str()) {
                    return Some(pin);
                }
                unpatched.get_or_insert(pin);
            }
        }
        None
    }

    fn published_pin(&self, name: &str, specifier: &str) -> Option<Pin> {
        let registry = self.sources.registry?;
        let (actual, selector) = self.sources.registry_target(name, specifier)?;
        let choice = registry.selected_direct(actual, selector)?;
        self.publication_pin(name, pin::PackageKey::from_record(choice))
    }

    fn publication_pin(&self, name: &str, choice: pin::PackageKey<&str>) -> Option<Pin> {
        let (actual, _) = choice.as_str().rsplit_once('@')?;
        self.sources
            .candidates()
            .get(actual)?
            .iter()
            .find_map(|&(side, key)| {
                (side == PUBLISHED && choice == key.package()).then(|| {
                    Pin::snapshot(side, key.to_owned(), reference(name, key.as_str()), true)
                })
            })
    }
}
