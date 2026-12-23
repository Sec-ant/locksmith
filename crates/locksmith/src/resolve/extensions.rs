//! Repair ordinary dependencies declared by a package extension when the final
//! workspace overrides their version independently of the published range.
use std::collections::{BTreeSet, HashMap, HashSet};

use crate::{
    LockfileError, Value, WorkspaceConfig, model::catalog::snapshot_selector_matches,
    model::config, model::graph, model::manifest, model::patch, model::pin, peer,
};

#[derive(Default)]
pub(crate) struct Plan {
    edges: Vec<(String, &'static str, String, String)>,
    records: Vec<(&'static str, String, Value)>,
}

impl Plan {
    pub(crate) fn is_empty(&self) -> bool {
        self.edges.is_empty()
    }

    /// Apply a non-empty plan; callers must recompute its reachable scope.
    pub(crate) fn apply(self, doc: &mut Value) {
        for (section, key, value) in self.records {
            doc[section][key] = value;
        }
        for (key, group, name, pin) in self.edges {
            doc["snapshots"][key][group][name] = pin.into();
        }
    }
}

/// Find exact, consumer-specific corrections. An installed lock can also
/// witness records discarded when convergence selected a baseline subtree.
#[cfg(test)]
fn plan(
    graph: graph::RawGraph<'_>,
    cfg: &WorkspaceConfig,
    installed: Option<&Value>,
    registry: Option<&crate::RegistryMetadata>,
) -> Result<Plan, LockfileError> {
    plan_inner(graph.document(), cfg, installed, None, None, registry, None)
}

/// Convergence carries the previously checked source policy and graph into
/// final extension validation so a retained dist-tag has a stable witness.
pub(crate) fn plan_converge(
    graph: graph::RawGraph<'_>,
    cfg: &WorkspaceConfig,
    installed: Option<&Value>,
    baseline: (&Value, &WorkspaceConfig),
    file_roots: Option<crate::FileRoots<'_>>,
    registry: Option<&crate::RegistryMetadata>,
) -> Result<Plan, LockfileError> {
    plan_inner(
        graph.document(),
        cfg,
        installed,
        None,
        Some(baseline),
        registry,
        file_roots,
    )
}

/// Repair may preserve unrelated stale records. Its verified reachable scope
/// binds the closure to the exact document used for extension planning.
pub(crate) fn plan_scoped(
    graph: &graph::ScopedGraph<'_>,
    cfg: &WorkspaceConfig,
    registry: Option<&crate::RegistryMetadata>,
) -> Result<Plan, LockfileError> {
    plan_inner(
        graph.document(),
        cfg,
        None,
        Some(graph.closure()),
        None,
        registry,
        None,
    )
}

enum Constraint<'a> {
    Absent,
    Published {
        group: &'static str,
        peer_metadata: bool,
        spec: String,
    },
    ExactOverride {
        spec: std::borrow::Cow<'a, str>,
        optional: bool,
    },
    RetainOnly {
        group: &'static str,
        optional: bool,
        optional_excluded: bool,
        spec: Option<std::borrow::Cow<'a, str>>,
        shadowed_optional: bool,
        shadowed_range: bool,
        tag_requires_evidence: bool,
        verify_peer_tag: bool,
        installed: Option<&'a Value>,
    },
    InstalledWitness(&'a Value),
}

struct RewriteSelector<'a> {
    authored_group: Option<&'static str>,
    peer_metadata: bool,
    spec: &'a str,
}

impl Constraint<'_> {
    /// Authorize a selector rewrite or verify a retention-only witness.
    fn rewrite_selector(
        &self,
        (doc, file_roots): (&Value, Option<crate::FileRoots<'_>>),
        cfg: &WorkspaceConfig,
        registry: Option<&crate::RegistryMetadata>,
        key: &str,
        name: &str,
        edge: Option<(&str, &str)>,
    ) -> Result<Option<RewriteSelector<'_>>, LockfileError> {
        match self {
            Self::Published {
                group,
                peer_metadata,
                spec,
            } => Ok(Some(RewriteSelector {
                authored_group: Some(*group),
                peer_metadata: *peer_metadata,
                spec,
            })),
            Self::ExactOverride { spec, optional } => {
                if *optional && edge.is_none() {
                    return Ok(None);
                }
                Ok(Some(RewriteSelector {
                    authored_group: None,
                    peer_metadata: false,
                    spec,
                }))
            }
            Self::Absent => {
                if edge.is_some() {
                    return Err(crate::model::error::missing(
                        &["snapshots", key, name],
                        "recorded dependency was removed by the verified publication rules",
                    ));
                }
                Ok(None)
            }
            Self::RetainOnly {
                group,
                optional,
                optional_excluded,
                spec,
                shadowed_optional,
                shadowed_range,
                tag_requires_evidence,
                installed,
                ..
            } => {
                if *tag_requires_evidence
                    && let (Some((_, pin)), Some(spec)) = (edge, spec.as_deref())
                    && let Some(selected) = super::published::selected_tag(
                        registry,
                        cfg,
                        &["snapshots", key, name],
                        name,
                        spec,
                    )?
                    && !snapshot_selector_matches(doc, cfg, name, &selected, pin, file_roots)
                {
                    return Err(crate::model::error::missing(
                        &["snapshots", key, name],
                        "recorded dependency differs from the selected release",
                    ));
                }
                // A range-qualified rule may match the extension but not
                // the original dependency that shadows it. Under the
                // checked recorded policy a present edge is a retention
                // witness only; it cannot justify a replacement.
                let retains_excluded_edge =
                    *optional_excluded && matches!(edge, Some(("optionalDependencies", _)));
                let retained = !retains_excluded_edge
                    && installed.is_none_or(|donor| {
                        let release = pin::package_key(key);
                        donor["packages"].get(release) == doc["packages"].get(release)
                            && donor["snapshots"]
                                .get(key)
                                .is_some_and(|body| graph::dependency(body, name) == edge)
                    })
                    && match (edge, spec.as_deref()) {
                        (None, None) => true,
                        (None, Some(_)) => *optional,
                        (Some(("optionalDependencies", _)), _)
                            if *shadowed_optional
                                && (!cfg.runner_semantics().native_resolver()
                                    || spec.is_none()) =>
                        {
                            true
                        }
                        (Some((recorded, _)), _)
                            if *shadowed_range
                                && (recorded == *group
                                    || recorded == "optionalDependencies"
                                        && *shadowed_optional) =>
                        {
                            true
                        }
                        (Some((recorded, reference)), Some(spec)) => {
                            (recorded == *group
                                || recorded == "optionalDependencies" && *shadowed_optional)
                                && (snapshot_selector_matches(
                                    doc, cfg, name, spec, reference, file_roots,
                                ) || super::published::registry_tag(cfg, name, spec)
                                    .is_some_and(|(target, _)| {
                                        pin::version_from_pin(
                                            name,
                                            target,
                                            pin::package_key(reference),
                                        )
                                        .is_some_and(|v| cfg.valid_version(v))
                                    }))
                        }
                        (Some(_), None) => false,
                    };
                if !retained {
                    let release = pin::package_key(key);
                    let lookup = if registry.is_some_and(|r| r.manifest_unavailable(release)) {
                        None
                    } else {
                        crate::RegistryRequest::manifest(release)
                    };
                    return Err(super::published::request(
                        crate::model::error::missing(
                            &["snapshots", key, name],
                            "original declaration is needed to repair a group-qualified extension",
                        ),
                        lookup,
                    ));
                }
                Ok(None)
            }
            Self::InstalledWitness(donor) => {
                let snapshot = donor["snapshots"].get(key).ok_or_else(|| {
                    crate::model::error::missing(
                        &["snapshots", key, name],
                        "skipped publication requires an installed snapshot witness",
                    )
                })?;
                let witnessed = graph::dependency(snapshot, name);
                let release = pin::package_key(key);
                if edge != witnessed
                    || donor["packages"].get(release) != doc["packages"].get(release)
                {
                    return Err(crate::model::error::missing(
                        &["snapshots", key, name],
                        "skipped publication requires the same installed parent package and dependency edge",
                    ));
                }
                Ok(None)
            }
        }
    }
}

pub(crate) fn rules_by_package(
    extensions: &serde_json::Map<String, Value>,
) -> HashMap<&str, Vec<(&str, &Value)>> {
    let mut rules: HashMap<_, Vec<_>> = HashMap::new();
    for (selector, body) in extensions {
        let (_, name, _) = crate::model::schema::override_selector(selector);
        rules
            .entry(name)
            .or_default()
            .push((selector.as_str(), body));
    }
    rules
}

fn plan_inner(
    doc: &Value,
    cfg: &WorkspaceConfig,
    installed: Option<&Value>,
    reachable: Option<&graph::DependencyClosure>,
    baseline: Option<(&Value, &WorkspaceConfig)>,
    registry: Option<&crate::RegistryMetadata>,
    file_roots: Option<crate::FileRoots<'_>>,
) -> Result<Plan, LockfileError> {
    let mut plan = Plan::default();
    let Some(extensions) = cfg
        .resolution
        .package_extensions
        .as_ref()
        .and_then(Value::as_object)
    else {
        return Ok(plan);
    };
    if extensions.is_empty()
        || cfg.resolution.has_pnpmfile()
        || graph::section(doc, "overrides").is_none_or(|v| v.is_empty())
    {
        return Ok(plan);
    }

    let preserve_recorded_tags = reachable.is_some();
    let computed;
    let reachable = match reachable {
        Some(scope) => scope,
        None => {
            computed = graph::reachable(doc);
            &computed
        }
    };
    let rules = rules_by_package(extensions);
    let overrides = manifest::Overrides::new(doc, cfg);
    let ignores_optional = overrides.optional_exclusion()?;
    let baseline_rules = baseline.map(|(doc, cfg)| manifest::Overrides::new(doc, cfg));
    let mut baseline_publications = super::published::PublicationProjectionCache::default();
    let prior_instances = baseline.map(|(doc, _)| super::published::PriorInstances::new(doc));
    let mut baseline_peers = None;
    let mut publications = super::published::PublicationProjectionCache::default();
    // Publication evidence is demanded only for a release with an instance
    // this plan is allowed to edit. A package-only record or patched instance
    // cannot witness a correction, even if its extension selector matches.
    let eligible = |(key, _): &(&String, &Value)| {
        reachable.snapshots.contains(*key) && patch::hash_in_key(key).is_none()
    };
    let editable: HashSet<_> = graph::section(doc, "snapshots")
        .into_iter()
        .flatten()
        .filter(eligible)
        .map(|(key, _)| pin::package_key(key))
        .collect();
    let mut constraints = HashMap::new();
    for (release, pkg) in graph::section(doc, "packages").into_iter().flatten() {
        if !editable.contains(release.as_str()) {
            continue;
        }
        let Some((parent, version)) = pin::manifest_identity(release, pkg) else {
            continue;
        };
        let Some(rules) = rules.get(parent) else {
            continue;
        };
        let fields = config::extension_fields(rules, parent, version).ok_or_else(|| {
            crate::model::error::missing(
                &["packageExtensions", release],
                "expected dependency mappings",
            )
        })?;
        let identity = serde_json::json!({"name":parent,"version":version});
        let names: BTreeSet<_> = fields[0].keys().chain(fields[1].keys()).copied().collect();
        for name in names {
            let extension = cfg
                .ordinary_extension(&fields, name)
                .expect("ordinary extension name");
            let extension_group = extension.authored_group;
            let relevant = overrides.relevant(name, parent, version);
            let group_qualified = relevant.iter().any(|rule| rule.requires_authored_group());
            let has_peer_role = fields[2].contains_key(name)
                || pkg["peerDependencies"].get(name).is_some()
                || pkg["peerDependenciesMeta"].get(name).is_some();
            if !group_qualified && (extension_group != "dependencies" || has_peer_role) {
                continue;
            }
            let constraint = if group_qualified {
                // A real publication can shadow an extension or promote a
                // peer. A snapshot group cannot establish the authored role.
                // Convergence alone may retain a checked installed witness
                // after the registry has marked this publication unavailable.
                // An optional replacement leaves the production selector intact,
                // even when a duplicate stores that pin in optionalDependencies.
                // An optional removal can clear both declarations.
                let optional_keeps_production = extension_group == "dependencies"
                    && relevant.iter().all(|rule| {
                        rule.excludes_group("dependencies")
                            && !rule.excludes_group("optionalDependencies")
                            && rule.value.as_str().is_some_and(|value| value != "-")
                    });
                let retention_group = if cfg.runner_semantics().native_resolver()
                    && fields[1].get(name).is_some_and(|value| value.is_string())
                    && !fields[3].contains_key(name)
                    && (optional_keeps_production
                        || relevant.iter().all(|rule| rule.removes_any_optional()))
                {
                    "optionalDependencies"
                } else {
                    extension_group
                };
                let selector_group = if optional_keeps_production {
                    extension_group
                } else {
                    retention_group
                };
                // A fixed ordinary tag has no historical version to look up.
                // Repair may retain the recorded registry release once each
                // instance proves the edge agrees with its own peer context.
                let fixed_peer_tag = preserve_recorded_tags
                    && has_peer_role
                    && retention_group == "dependencies"
                    && pkg["peerDependencies"]
                        .get(name)
                        .is_some_and(Value::is_string)
                    && relevant
                        .iter()
                        .all(|rule| !rule.depends_on_authored_range())
                    && overrides
                        .apply(&identity, ".", name, "*", Some(retention_group))?
                        .as_deref()
                        .is_some_and(|spec| {
                            super::published::registry_tag(cfg, name, spec).is_some()
                        });
                if let Some(donor) = installed
                    && registry.is_some_and(|r| r.manifest_unavailable(release))
                {
                    Some(Constraint::InstalledWitness(donor))
                } else if (preserve_recorded_tags || (baseline.is_some() && installed.is_some()))
                    && (!has_peer_role || fixed_peer_tag)
                    && registry.is_none_or(|r| !r.releases.contains_key(release))
                    && (optional_keeps_production
                        || manifest::OverrideTarget::compatible_recorded_group(
                            &relevant,
                            retention_group,
                            cfg,
                        ))
                    && let Some(declaration) = extension.value.as_str()
                {
                    // Repair has checked the existing configuration and reachable
                    // records. This evidence permits retention only, never a rewrite.
                    Some(Constraint::RetainOnly {
                        // The final convergence stage can only retain the exact
                        // checked donor edge; it cannot use this evidence to
                        // reconstruct another pin or another artifact.
                        installed: if preserve_recorded_tags {
                            None
                        } else {
                            installed
                        },
                        group: retention_group,
                        optional: extension.optional,
                        optional_excluded: ignores_optional(name),
                        verify_peer_tag: fixed_peer_tag,
                        tag_requires_evidence: baseline_rules.as_ref().is_some_and(|previous| {
                            !overrides.same_applicable_rules(previous, name, parent, version)
                        }),
                        spec: overrides.apply(
                            &identity,
                            ".",
                            name,
                            declaration,
                            Some(selector_group),
                        )?,
                        shadowed_range: !optional_keeps_production
                            && relevant.iter().all(|rule| rule.depends_on_authored_range()),
                        shadowed_optional: retention_group == "dependencies"
                            && relevant
                                .iter()
                                .all(|rule| rule.excludes_group("optionalDependencies")),
                    })
                } else {
                    use super::published::{ExposedDependency, KnownDependencyRole};
                    let declaration = publications.dependency(
                        (registry, cfg, &overrides),
                        pkg,
                        release,
                        name,
                        "original declaration is needed to repair a group-qualified extension",
                    )?;
                    let prior = baseline.and_then(|(base, _)| base["packages"].get(release));
                    declaration.check_peer_metadata(prior, pkg, release, name)?;
                    match declaration.role {
                        KnownDependencyRole::Absent => Some(Constraint::Absent),
                        KnownDependencyRole::Present(ExposedDependency::Ordinary {
                            group,
                            specifier,
                            peer_metadata,
                        }) if declaration.overridden => Some(Constraint::Published {
                            group,
                            // A peer retained from the baseline still contributes
                            // to this instance's identity before any rewrite.
                            peer_metadata: peer_metadata.is_some()
                                || pkg["peerDependencies"].get(name).is_some(),
                            spec: specifier,
                        }),
                        _ => None,
                    }
                }
            } else if manifest::OverrideTarget::all_unconditional(&relevant) {
                let Some(declaration) = extension.value.as_str() else {
                    continue;
                };
                overrides
                    .apply(&identity, ".", name, declaration, Some("dependencies"))?
                    .filter(|spec| {
                        let selector = pin::alias(spec).map_or(spec.as_ref(), |(_, v)| v);
                        selector.parse::<node_semver::Version>().is_ok()
                    })
                    .map(|spec| Constraint::ExactOverride {
                        spec,
                        optional: extension.optional,
                    })
            } else {
                continue;
            };
            if let Some(constraint) = constraint {
                constraints
                    .entry(release.as_str())
                    .or_insert_with(Vec::new)
                    .push((name, constraint));
            }
        }
    }
    if constraints.is_empty() {
        return Ok(plan);
    }
    let mut peers = peer::Merger::new([Some(doc), installed, None]);
    let mut needed = BTreeSet::new();
    for (key, body) in graph::section(doc, "snapshots")
        .into_iter()
        .flatten()
        .filter(eligible)
    {
        let Some(targets) = constraints.get(pin::package_key(key)) else {
            continue;
        };
        let mut changes = Vec::new();
        for (name, constraint) in targets {
            let edge = graph::dependency(body, name);
            if let Constraint::RetainOnly {
                verify_peer_tag: true,
                ..
            } = constraint
            {
                super::published::verified_peer_binding(
                    key,
                    name,
                    edge.map(|(_, pin)| pin),
                    || {
                        peers.publication_bindings(
                            0,
                            key,
                            name,
                            cfg.resolution.workspace_root_peers,
                        )
                    },
                )?;
            }
            let Some(RewriteSelector {
                authored_group,
                peer_metadata,
                spec,
            }) = constraint.rewrite_selector((doc, file_roots), cfg, registry, key, name, edge)?
            else {
                continue;
            };
            if authored_group.is_some()
                && graph::SNAPSHOT_GROUPS
                    .into_iter()
                    .all(|group| body[group].get(name).is_some())
            {
                return Err(crate::model::error::missing(
                    &["snapshots", key, name],
                    "dependency is recorded in both production and optional groups",
                ));
            }
            if peer_metadata
                && super::published::verified_ordinary_peer_binding(
                    key,
                    name,
                    spec,
                    edge.map(|(_, pin)| pin),
                    || {
                        peers.publication_bindings(
                            0,
                            key,
                            name,
                            cfg.resolution.workspace_root_peers,
                        )
                    },
                )?
            {
                continue;
            }
            if let Some(group) = authored_group {
                if edge.is_some_and(|(recorded, _)| recorded != group) {
                    return Err(crate::model::error::missing(
                        &["snapshots", key, name],
                        "recorded dependency group differs from the verified publication",
                    ));
                }
                // An optional authored declaration may be omitted by the
                // runner; repairing a version must not invent an edge.
                if group == "optionalDependencies" && edge.is_none() {
                    continue;
                }
            }
            // Repair preserves an already locked release of the declared
            // target, even when the registry has since advanced its tag.
            if let Some(group) = authored_group
                && let Some((target, _)) = super::published::registry_tag(cfg, name, spec)
                && edge.is_some_and(|(_, reference)| {
                    pin::version_from_pin(name, target, pin::package_key(reference))
                        .is_some_and(|version| cfg.valid_version(version))
                })
            {
                let unchanged = if let Some(((base, before), previous)) =
                    baseline.zip(baseline_rules.as_ref())
                {
                    let release = pin::package_key(key);
                    baseline_publications.retains_tag_from_baseline(
                        (registry, before, previous),
                        cfg,
                        prior_instances.as_ref().expect("baseline history"),
                        &doc["packages"][release],
                        ([key, name, group, spec], edge),
                        |prior| {
                            baseline_peers
                                .get_or_insert_with(|| peer::Merger::new([Some(base), None, None]))
                                .binding_context(0, prior, &std::collections::BTreeMap::new())
                        },
                    )
                } else {
                    false
                };
                if preserve_recorded_tags || unchanged {
                    continue;
                }
            }
            let exact = if authored_group.is_some() {
                super::published::selected_tag(
                    registry,
                    cfg,
                    &["snapshots", key, name],
                    name,
                    spec,
                )?
            } else {
                None
            };
            let spec = exact.as_deref().unwrap_or(spec);
            if edge.is_some_and(|(_, pin)| {
                snapshot_selector_matches(doc, cfg, name, spec, pin, file_roots)
            }) {
                continue;
            }
            // Publication-backed ranges must be checked even when the
            // correction planner cannot construct a unique exact pin.
            // Never silently report success for a contradictory witness.
            if pin::alias(spec)
                .map_or(spec, |(_, v)| v)
                .parse::<node_semver::Version>()
                .is_err()
            {
                return Err(crate::model::error::missing(
                    &["snapshots", key, name],
                    format!("recorded dependency does not satisfy the verified selector {spec}"),
                ));
            }
            let pin = peers
                .exact_override(&[key], cfg, name, spec)
                .or_else(|| {
                    let donor = installed?;
                    let (_, selected) = graph::dependency(donor["snapshots"].get(key)?, name)?;
                    let pin = peers.exact_override(&[key, key], cfg, name, spec)?;
                    (pin == selected).then_some(pin)
                })
                .ok_or_else(|| {
                    crate::model::error::missing(
                        &["snapshots", key, name],
                        format!(
                            "no unique locked instance of {spec} matches this consumer's peers"
                        ),
                    )
                })?;
            if let Some(donor) = installed
                && doc["snapshots"]
                    .get(graph::snapshot_key(
                        name,
                        &pin,
                        graph::section(doc, "snapshots"),
                    ))
                    .is_none()
            {
                needed.insert(graph::snapshot_key(
                    name,
                    &pin,
                    graph::section(donor, "snapshots"),
                ));
            }
            changes.push((
                authored_group
                    .or_else(|| edge.map(|(group, _)| group))
                    .unwrap_or("dependencies"),
                *name,
                pin,
            ));
        }
        verify_sibling_bindings([doc, installed.unwrap_or(doc)], key, body, &changes)?;
        plan.edges.extend(
            changes
                .into_iter()
                .map(|(group, name, pin)| (key.clone(), group, name.to_owned(), pin)),
        );
    }
    if !needed.is_empty() {
        let donor = installed.expect("missing targets came from the installed lock");
        let closure =
            graph::closure_from_edges(donor, &serde_json::json!({}), None, &needed, Some(cfg))?;
        for (section, keys) in [
            ("packages", closure.packages),
            ("snapshots", closure.snapshots),
        ] {
            for key in keys {
                let record = &donor[section][&key];
                match doc[section].get(&key) {
                    Some(existing) if existing != record => {
                        return Err(crate::model::error::missing(
                            &[section, &key],
                            "the installed override requires a different record for a shared identity",
                        ));
                    }
                    Some(_) => (),
                    None => plan.records.push((section, key, record.clone())),
                }
            }
        }
    }
    Ok(plan)
}

fn verify_sibling_bindings(
    documents: [&Value; 2],
    key: &str,
    body: &Value,
    changes: &[(&str, &str, String)],
) -> Result<(), LockfileError> {
    let edited_names: BTreeSet<_> = changes.iter().map(|(_, name, _)| *name).collect();
    for (_, name, pin) in changes {
        if graph::transitive(body).any(|peer| peer == *name)
            || peer::explicit_bindings(key).is_some_and(|m| m.contains_key(name))
        {
            return Err(crate::model::error::missing(
                &["snapshots", key, name],
                "the override also changes the parent’s peer identity",
            ));
        }
        // Check the final set of siblings, including other edges repaired in
        // this same record, before reusing the parent's existing identity.
        let retained = graph::dep_edges(body)
            .filter_map(|(_, sibling, value)| value.as_str().map(|reference| (sibling, reference)));
        for (sibling, reference) in retained {
            if !edited_names.contains(sibling.as_str()) {
                verify_provider(documents, key, sibling, reference, name, pin)?;
            }
        }
        for (_, sibling, reference) in changes {
            if sibling != name {
                verify_provider(documents, key, sibling, reference, name, pin)?;
            }
        }
    }
    Ok(())
}

fn verify_provider(
    [primary, donor]: [&Value; 2],
    parent: &str,
    sibling: &str,
    reference: &str,
    name: &str,
    pin: &str,
) -> Result<(), LockfileError> {
    let primary_key = graph::snapshot_key(sibling, reference, graph::section(primary, "snapshots"));
    let (doc, key) = if primary["snapshots"].get(&primary_key).is_some() {
        (primary, primary_key)
    } else {
        (
            donor,
            graph::snapshot_key(sibling, reference, graph::section(donor, "snapshots")),
        )
    };
    let body = &doc["snapshots"][&key];
    let declares_peer = doc["packages"][pin::package_key(&key)]["peerDependencies"]
        .get(name)
        .is_some();
    if declares_peer || graph::transitive(body).any(|n| n == name) {
        let bound = if declares_peer {
            graph::dependency(body, name).map(|(_, v)| v)
        } else {
            peer::explicit_bindings(&key).and_then(|b| b.get(name).copied())
        };
        if bound != Some(pin) {
            return Err(crate::model::error::missing(
                &["snapshots", parent, sibling],
                format!("peer {name} also needs rebinding to {pin}"),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod authored_group_contract {
    use super::*;
    use crate::{DocumentKind, RegistryMetadata, RegistryRequest};
    use serde_json::json;

    #[test]
    fn checked_repair_preserves_optional_omissions_and_non_promoting_peer_rules() {
        for (overrides, optional, ignored, snapshots, accepted) in [
            (json!({"host>leaf":"2.0.0"}), true, true, json!({}), true),
            (
                json!({"host>leaf:optional":"-"}),
                true,
                true,
                json!({}),
                true,
            ),
            (
                json!({"host>leaf:optional":"3.0.0"}),
                true,
                true,
                json!({}),
                true,
            ),
            (
                json!({"host>leaf:optional":"3.0.0"}),
                true,
                true,
                json!({"optionalDependencies":{"leaf":"1.0.0"}}),
                false,
            ),
            (
                json!({"host>leaf:optional":"3.0.0"}),
                true,
                false,
                json!({"optionalDependencies":{"leaf":"1.0.0"}}),
                true,
            ),
            (
                json!({"host>leaf:peer":"^1"}),
                false,
                true,
                json!({"dependencies":{"leaf":"1.0.0"}}),
                true,
            ),
        ] {
            let mut fields = json!({"dependencies":{"leaf":"^1"}});
            if optional {
                fields["optionalDependencies"] = json!({"leaf":"^2"});
            }
            let settings = json!({
                "overrides":overrides,
                "ignoredOptionalDependencies": if ignored { &["leaf"][..] } else { &[][..] },
                "packageExtensions":{"host":fields}
            });
            let config =
                WorkspaceConfig::from_pnpm_version(&settings, &"12.29.0".parse().unwrap()).unwrap();
            let doc = json!({
                "overrides":overrides,
                "importers":{".":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"}}}},
                "packages":{"host@1.0.0":{"resolution":{}},"leaf@1.0.0":{"resolution":{}}},
                "snapshots":{"host@1.0.0":snapshots,"leaf@1.0.0":{}}
            });
            let graph = graph::RawGraph::new(&doc, DocumentKind::Project)
                .check_scope(&BTreeSet::from([".".into()]), None)
                .unwrap();
            let mut repaired = doc.clone();
            let plan = plan_scoped(&graph, &config, None);
            if accepted {
                plan.unwrap().apply(&mut repaired);
                assert_eq!(repaired, doc, "{settings}");
            } else {
                assert!(matches!(
                    plan,
                    Err(LockfileError::ResolutionRequired {
                        request: Some(_),
                        ..
                    })
                ));
            }
        }
    }

    #[test]
    fn convergence_requires_evidence_before_retaining_a_pin_under_a_changed_tag() {
        let build = |tag: &str| {
            let overrides = json!({"host>leaf:prod":tag});
            let config = WorkspaceConfig::from_pnpm_version(
                &json!({"overrides":overrides,"packageExtensions":{"host":{"dependencies":{"leaf":"^1"}}}}),
                &"12.29.0".parse().unwrap(),
            ).unwrap();
            let document = json!({
                "overrides":overrides,
                "importers":{".":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"}}}},
                "packages":{"host@1.0.0":{"resolution":{}},"leaf@1.0.0":{"resolution":{}}},
                "snapshots":{"host@1.0.0":{"dependencies":{"leaf":"1.0.0"}},"leaf@1.0.0":{}}
            });
            (config, document)
        };
        let (before, base) = build("stable");
        for tag in ["stable", "latest"] {
            let (after, donor) = build(tag);
            let result = plan_converge(
                graph::RawGraph::new(&donor, DocumentKind::Project),
                &after,
                Some(&donor),
                (&base, &before),
                None,
                None,
            );
            if tag == "stable" {
                assert!(result.unwrap().is_empty());
            } else {
                assert!(matches!(
                    result,
                    Err(LockfileError::ResolutionRequired {
                        request: Some(_),
                        ..
                    })
                ));
            }
        }
        let (after, donor) = build("latest");
        for (version, accepted) in [("1.0.0", true), ("2.0.0", false)] {
            let mut registry = RegistryMetadata::default();
            registry
                .insert(
                    &RegistryRequest::Version {
                        name: "leaf".into(),
                        selector: "latest".into(),
                    },
                    json!({"name":"leaf","version":version,"dist":{
                        "integrity":"sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSUFU=",
                        "tarball":"https://example.org/leaf.tgz"
                    }}),
                    "https://example.org/",
                    false,
                )
                .unwrap();
            let result = plan_converge(
                graph::RawGraph::new(&donor, DocumentKind::Project),
                &after,
                Some(&donor),
                (&base, &before),
                None,
                Some(&registry),
            );
            assert_eq!(result.is_ok(), accepted, "{version}");
        }
    }

    #[test]
    fn checked_repair_refuses_edits_to_the_parents_current_peer_identity() {
        let overrides = json!({"host>leaf":"2.0.0","host>other":"2.0.0"});
        let config = WorkspaceConfig::from_pnpm(&json!({
            "overrides":overrides,
            "packageExtensions":{"host":{"dependencies":{"leaf":"^1","other":"^1"}}}
        }))
        .unwrap();
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSUFU=";
        let doc = json!({
            "overrides":overrides,
            "importers":{".":{"dependencies":{
                "host":{"specifier":"1.0.0","version":"1.0.0"},
                "leaf":{"specifier":"2.0.0","version":"2.0.0"},
                "other":{"specifier":"2.0.0","version":"2.0.0"}
            }}},
            "packages":{"host@1.0.0":{"resolution":{"integrity":integrity}},"leaf@1.0.0":{"resolution":{"integrity":integrity}},"leaf@2.0.0":{"resolution":{"integrity":integrity}},
                "other@1.0.0":{"resolution":{"integrity":integrity}},"other@2.0.0":{"resolution":{"integrity":integrity}},"shared@1.0.0":{"resolution":{"integrity":integrity}}},
            "snapshots":{"host@1.0.0":{"dependencies":{"leaf":"1.0.0","other":"1.0.0","shared":"1.0.0"}},
                "leaf@1.0.0":{},"leaf@2.0.0":{},"other@1.0.0":{},"other@2.0.0":{},"shared@1.0.0":{}}
        });
        for transitive in [false, true] {
            let mut input = doc.clone();
            if transitive {
                input["snapshots"]["host@1.0.0"]["transitivePeerDependencies"] = json!(["leaf"]);
            }
            let graph = graph::RawGraph::new(&input, DocumentKind::Project)
                .check_scope(&BTreeSet::from([".".into()]), None)
                .unwrap();
            let result = plan_scoped(&graph, &config, None);
            if transitive {
                assert!(
                    matches!(result, Err(LockfileError::ResolutionRequired { message, .. })
                    if message.contains("also changes the parent"))
                );
            } else {
                let mut output = input.clone();
                result.unwrap().apply(&mut output);
                assert_eq!(
                    output["snapshots"]["host@1.0.0"]["dependencies"],
                    json!({"leaf":"2.0.0","other":"2.0.0","shared":"1.0.0"})
                );
            }
        }
    }

    #[test]
    fn extension_constraints_require_publication_or_an_unchanged_installed_witness() {
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSUFU=";
        for group in ["dependencies", "optionalDependencies"] {
            for overridden in [false, true] {
                let rules = if overridden {
                    json!({"host>leaf":"2.0.0","host>leaf:peer":"3.0.0"})
                } else {
                    json!({"host>leaf:peer":"3.0.0"})
                };
                let settings = json!({"overrides":rules,"packageExtensions":{"host":{"dependencies":{"leaf":"^1"}}}});
                let cfg =
                    WorkspaceConfig::from_pnpm_version(&settings, &"12.25.1".parse().unwrap())
                        .unwrap();
                let mut doc = json!({"overrides":rules,"packages":{
                    "host@1.0.0":{"resolution":{"integrity":integrity}},
                    "leaf@1.0.0":{"resolution":{"integrity":integrity}},
                    "leaf@2.0.0":{"resolution":{"integrity":integrity}}
                },"importers":{".":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"}}}},"snapshots":{"host@1.0.0":{(group):{"leaf":"1.0.0"}},"leaf@1.0.0":{},"leaf@2.0.0":{}}});
                let mut publication = RegistryMetadata::default();
                publication
                    .insert(
                        &RegistryRequest::Manifest {
                            name: "host".into(),
                            version: "1.0.0".into(),
                        },
                        json!({"name":"host","version":"1.0.0",(group):{"leaf":"^1"},
                    "dist":{"integrity":integrity,"tarball":"https://example.org/host.tgz"}}),
                        "https://example.org/",
                        false,
                    )
                    .unwrap();
                let mut skipped = RegistryMetadata::default();
                skipped.skip_manifest("host", "1.0.0");
                fn graph(doc: &Value) -> graph::RawGraph<'_> {
                    graph::RawGraph::new(doc, DocumentKind::Project)
                }
                assert!(plan(graph(&doc), &cfg, None, Some(&skipped)).is_err());
                assert!(
                    plan(graph(&doc), &cfg, Some(&doc), Some(&skipped))
                        .unwrap()
                        .is_empty()
                );
                let mut contradictory = doc.clone();
                contradictory["snapshots"]["host@1.0.0"][group]["leaf"] = "2.0.0".into();
                assert!(matches!(
                    plan(graph(&doc), &cfg, Some(&contradictory), Some(&skipped)),
                    Err(LockfileError::ResolutionRequired { request: None, .. })
                ));
                if overridden {
                    let mut mismatched = doc.clone();
                    let other = if group == "dependencies" {
                        "optionalDependencies"
                    } else {
                        "dependencies"
                    };
                    mismatched["snapshots"]["host@1.0.0"] = json!({(other):{"leaf":"1.0.0"}});
                    assert!(matches!(
                        plan(graph(&mismatched), &cfg, None, Some(&publication)),
                        Err(LockfileError::ResolutionRequired { request: None, .. })
                    ));
                    let mut omitted = doc.clone();
                    omitted["snapshots"]["host@1.0.0"] = json!({});
                    let omission = plan(graph(&omitted), &cfg, None, Some(&publication)).unwrap();
                    assert_eq!(omission.is_empty(), group == "optionalDependencies");
                }
                let proposal = plan(graph(&doc), &cfg, None, Some(&publication)).unwrap();
                assert_eq!(proposal.is_empty(), !overridden, "{group}, {overridden}");
                proposal.apply(&mut doc);
                assert_eq!(
                    doc["snapshots"]["host@1.0.0"][group]["leaf"],
                    if overridden { "2.0.0" } else { "1.0.0" }
                );
            }
        }
    }

    #[test]
    fn group_qualified_extension_repair_uses_published_role() {
        let settings = json!({"overrides":{"host>leaf:prod":"2.0.0"},
            "packageExtensions":{"host":{"dependencies":{"leaf":"^1"}}}});
        let cfg =
            WorkspaceConfig::from_pnpm_version(&settings, &"12.25.1".parse().unwrap()).unwrap();
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSUFU=";
        let mut doc = json!({"overrides":settings["overrides"],"packages":{
            "host@1.0.0":{"resolution":{"integrity":integrity}},
            "leaf@1.0.0":{"resolution":{"integrity":integrity}},"leaf@2.0.0":{"resolution":{"integrity":integrity}}
        },"importers":{".":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"}}}},"snapshots":{"host@1.0.0":{"dependencies":{"leaf":"1.0.0"}},"leaf@1.0.0":{},"leaf@2.0.0":{}}});
        let plan_for = |doc: &Value, registry| {
            plan(
                graph::RawGraph::new(doc, DocumentKind::Project),
                &cfg,
                None,
                registry,
            )
        };
        assert!(matches!(
            plan_for(&doc, None),
            Err(LockfileError::ResolutionRequired {
                request: Some(_),
                ..
            })
        ));
        // Package records without an editable instance cannot require
        // publication metadata, even when the selector matches exactly.
        let mut ineligible = doc.clone();
        let host = ineligible["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove("host@1.0.0")
            .unwrap();
        assert!(plan_for(&ineligible, None).unwrap().is_empty());
        ineligible["snapshots"]["host@1.0.0(patch_hash=abc)"] = host.clone();
        ineligible["importers"]["."]["dependencies"]["host"]["version"] =
            "1.0.0(patch_hash=abc)".into();
        assert!(plan_for(&ineligible, None).unwrap().is_empty());
        ineligible["snapshots"]["host@1.0.0"] = host;
        ineligible["importers"]["."]["dependencies"]["host"]["version"] = "1.0.0".into();
        assert!(matches!(
            plan_for(&ineligible, None),
            Err(LockfileError::ResolutionRequired {
                request: Some(_),
                ..
            })
        ));
        let mut registry = RegistryMetadata::default();
        registry.insert(&RegistryRequest::Manifest{name:"host".into(),version:"1.0.0".into()},
            json!({"name":"host","version":"1.0.0","dist":{"integrity":integrity,"tarball":"https://example.org/host/-/host-1.0.0.tgz"}}),"https://example.org/",false).unwrap();
        let plan = plan_for(&doc, Some(&registry)).unwrap();
        assert!(!plan.is_empty());
        plan.apply(&mut doc);
        assert_eq!(
            doc["snapshots"]["host@1.0.0"]["dependencies"]["leaf"],
            "2.0.0"
        );
        assert!(plan_for(&doc, Some(&registry)).unwrap().is_empty());
        let ranged = json!({"overrides":{"host>leaf:prod":"^2"},"packageExtensions":{"host":{"dependencies":{"leaf":"^1"}}}});
        let ranged_config =
            WorkspaceConfig::from_pnpm_version(&ranged, &"12.25.1".parse().unwrap()).unwrap();
        let mut ranged_doc = doc.clone();
        ranged_doc["overrides"] = ranged["overrides"].clone();
        let range_plan = |doc: &Value| {
            super::plan(
                graph::RawGraph::new(doc, DocumentKind::Project),
                &ranged_config,
                None,
                Some(&registry),
            )
        };
        assert!(range_plan(&ranged_doc).unwrap().is_empty());
        ranged_doc["snapshots"]["host@1.0.0"]["dependencies"]["leaf"] = "1.0.0".into();
        assert!(
            matches!(range_plan(&ranged_doc), Err(LockfileError::ResolutionRequired { request:None, path, .. }) if path == ["snapshots","host@1.0.0","leaf"])
        );
        // The planner must not invent an authored selector from a malformed
        // extension value, even when an unconditional override is present.
        let malformed = json!({"overrides":{"host>leaf":"2.0.0"},
            "packageExtensions":{"host":{"dependencies":{"leaf":null}}}});
        let cfg =
            WorkspaceConfig::from_pnpm_version(&malformed, &"12.25.1".parse().unwrap()).unwrap();
        doc["overrides"] = malformed["overrides"].clone();
        assert!(
            super::plan(
                graph::RawGraph::new(&doc, DocumentKind::Project),
                &cfg,
                None,
                None
            )
            .unwrap()
            .is_empty()
        );
    }
}

#[cfg(test)]
mod role_evidence_tests {
    use super::*;
    use crate::{DocumentKind, RegistryMetadata, RegistryRequest};
    use serde_json::json;

    #[test]
    fn offline_removal_and_duplicate_edge_retention_use_recorded_storage() {
        let key = "host@1.0.0";
        for (runner, replacement, group, pin, accepted) in [
            (Some("12.29.0"), "-", None, None, true),
            (
                Some("12.29.0"),
                "-",
                Some("dependencies"),
                Some("1.0.0"),
                false,
            ),
            (
                Some("12.29.0"),
                "-",
                Some("optionalDependencies"),
                Some("1.0.0"),
                true,
            ),
            (
                Some("12.29.0"),
                "2.0.0",
                Some("optionalDependencies"),
                Some("2.0.0"),
                true,
            ),
            (
                Some("12.29.0"),
                "2.0.0",
                Some("optionalDependencies"),
                Some("1.0.0"),
                false,
            ),
            (
                None,
                "2.0.0",
                Some("optionalDependencies"),
                Some("1.0.0"),
                true,
            ),
        ] {
            let settings = json!({"overrides":{"host>leaf:prod":replacement},
                "packageExtensions":{"host":{"dependencies":{"leaf":"^1"}}}});
            let cfg = match runner {
                Some(v) => {
                    WorkspaceConfig::from_pnpm_version(&settings, &v.parse().unwrap()).unwrap()
                }
                None => WorkspaceConfig::from_pnpm(&settings).unwrap(),
            };
            let mut doc = json!({"overrides":settings["overrides"],
                "packages":{key:{"resolution":{}},"leaf@1.0.0":{"resolution":{}},"leaf@2.0.0":{"resolution":{}}},
                "importers":{".":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"}}}},
                "snapshots":{key:{},"leaf@1.0.0":{},"leaf@2.0.0":{}}});
            if let (Some(group), Some(pin)) = (group, pin) {
                doc["snapshots"][key][group]["leaf"] = pin.into();
            }
            let checked = graph::RawGraph::new(&doc, DocumentKind::Project)
                .check_scope(&BTreeSet::from([".".to_owned()]), None)
                .unwrap();
            let result = plan_scoped(&checked, &cfg, None);
            assert_eq!(
                result.is_ok(),
                accepted,
                "{runner:?} {replacement} {group:?} {pin:?}"
            );
            if let Ok(plan) = result {
                assert!(plan.is_empty());
            }
        }
    }

    #[test]
    fn group_qualified_extension_requires_an_authoritative_role_and_witness() {
        let key = "host@1.0.0";
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSUFU=";
        let build = |replacement: &str, edge: Option<&str>| {
            let settings = json!({"overrides":{"host>leaf:prod":replacement},
                "packageExtensions":{"host":{"dependencies":{"leaf":"^1"}}}});
            let cfg =
                WorkspaceConfig::from_pnpm_version(&settings, &"12.29.0".parse().unwrap()).unwrap();
            let mut doc = json!({"overrides":settings["overrides"],
                "packages":{key:{"resolution":{"integrity":integrity}}},
                "snapshots":{key:{}},"importers":{".":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"}}}}});
            if let Some(edge) = edge {
                doc["snapshots"][key]["dependencies"]["leaf"] = edge.into();
            }
            (cfg, doc)
        };
        let mut registry = RegistryMetadata::default();
        registry
            .insert(
                &RegistryRequest::Manifest {
                    name: "host".into(),
                    version: "1.0.0".into(),
                },
                json!({"name":"host","version":"1.0.0","dist":{"integrity":integrity,
                "tarball":"https://example.org/host.tgz"}}),
                "https://example.org/",
                false,
            )
            .unwrap();
        let check = |cfg: &WorkspaceConfig,
                     doc: &Value,
                     donor: Option<&Value>,
                     registry: &RegistryMetadata| {
            plan(
                graph::RawGraph::new(doc, DocumentKind::Project),
                cfg,
                donor,
                Some(registry),
            )
        };
        for (replacement, edge, valid) in [
            ("-", None, true),
            ("-", Some("1.0.0"), false),
            ("link:./local", Some("link:local"), true),
            ("link:./local", Some("link:other"), false),
        ] {
            let (cfg, doc) = build(replacement, edge);
            let result = check(&cfg, &doc, None, &registry);
            assert_eq!(result.is_ok(), valid, "{replacement} {edge:?}");
            if let Ok(plan) = result {
                assert!(plan.is_empty());
            }
        }

        // Publication-backed tarball declarations retain a matching locked artifact.
        let url = "https://example.org/leaf.tgz";
        let (cfg, mut doc) = build(url, Some(url));
        let release = format!("leaf@{url}");
        doc["packages"][&release] = json!({"version":"1.0.0","resolution":{"tarball":url}});
        doc["snapshots"][&release] = json!({});
        assert!(check(&cfg, &doc, None, &registry).unwrap().is_empty());

        let mut skipped = RegistryMetadata::default();
        skipped.skip_manifest("host", "1.0.0");
        let (cfg, doc) = build("-", None);
        let empty = json!({"snapshots":{}});
        assert!(matches!(
            check(&cfg, &doc, Some(&empty), &skipped),
            Err(LockfileError::ResolutionRequired { request: None, .. })
        ));
        assert!(check(&cfg, &doc, Some(&doc), &skipped).unwrap().is_empty());
        let (_, changed) = build("-", Some("1.0.0"));
        assert!(matches!(
            check(&cfg, &doc, Some(&changed), &skipped),
            Err(LockfileError::ResolutionRequired { request: None, .. })
        ));
    }
    #[test]
    fn healthy_group_extensions_can_be_retained_offline_but_not_rewritten() {
        use crate::model::graph::RawGraph;
        let key = "host@1.0.0";
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSUFU=";
        for (group, suffix, range) in [
            ("dependencies", "prod", ""),
            ("dependencies", "prod", "@^1"),
            ("optionalDependencies", "optional", ""),
            ("optionalDependencies", "optional", "@^1"),
        ] {
            let settings = json!({"overrides":{(format!("host>leaf{range}:{suffix}")):"2.0.0"},"packageExtensions":{"host":{(group):{"leaf":"^1"}}}});
            let cfg =
                WorkspaceConfig::from_pnpm_version(&settings, &"12.29.0".parse().unwrap()).unwrap();
            let mut doc = json!({"overrides":settings["overrides"],"packages":{key:{"resolution":{"integrity":integrity}},
                "leaf@1.0.0":{"resolution":{"integrity":integrity}},"leaf@2.0.0":{"resolution":{"integrity":integrity}}},
                "importers":{".":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"}}}},
                "snapshots":{key:{(group):{"leaf":"2.0.0"}},"leaf@1.0.0":{},"leaf@2.0.0":{}}});
            let check = |doc: &Value, registry: Option<&RegistryMetadata>| {
                let graph = RawGraph::new(doc, DocumentKind::Project)
                    .check_scope(&BTreeSet::from([".".to_owned()]), None)
                    .unwrap();
                plan_scoped(&graph, &cfg, registry)
            };
            assert!(check(&doc, None).unwrap().is_empty());
            doc["snapshots"][key][group]["leaf"] = "1.0.0".into();
            let mut skipped = RegistryMetadata::default();
            skipped.skip_manifest("host", "1.0.0");
            if range.is_empty() {
                assert!(matches!(
                    check(&doc, None),
                    Err(LockfileError::ResolutionRequired {
                        request: Some(_),
                        ..
                    })
                ));
                assert!(matches!(
                    check(&doc, Some(&skipped)),
                    Err(LockfileError::ResolutionRequired { request: None, .. })
                ));
            } else {
                // A publication with a different selector can shadow this extension.
                // Checked recorded rules and a present pin authorize retention only.
                assert!(check(&doc, None).unwrap().is_empty());
                assert!(check(&doc, Some(&skipped)).unwrap().is_empty());
            }
            let mut registry = RegistryMetadata::default();
            registry.insert(&RegistryRequest::Manifest{name:"host".into(),version:"1.0.0".into()},json!({"name":"host","version":"1.0.0","dist":{"integrity":integrity,"tarball":"https://example.org/host.tgz"}}),"https://example.org/",false).unwrap();
            let proposal = check(&doc, Some(&registry)).unwrap();
            assert!(!proposal.is_empty());
            proposal.apply(&mut doc);
            assert_eq!(doc["snapshots"][key][group]["leaf"], "2.0.0");
            doc["snapshots"][key] = json!({});
            assert_eq!(check(&doc, None).is_ok(), group == "optionalDependencies");
        }
    }

    #[test]
    fn checked_donor_can_retain_a_shadowed_range_but_not_a_different_artifact() {
        let key = "host@1.0.0";
        let settings = json!({"overrides":{"host>leaf@^1:prod":"1.0.0"},
            "packageExtensions":{"host":{"dependencies":{"leaf":"^1"},"optionalDependencies":{"leaf":"^2"}}}});
        let cfg =
            WorkspaceConfig::from_pnpm_version(&settings, &"12.29.0".parse().unwrap()).unwrap();
        let doc = json!({"overrides":settings["overrides"],"packages":{key:{"resolution":{"integrity":"sha512-existing"}},"leaf@2.0.0":{"resolution":{}}},
            "importers":{".":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"}}}},
            "snapshots":{key:{"optionalDependencies":{"leaf":"2.0.0"}},"leaf@2.0.0":{}}});
        let check = |candidate: &Value, donor: &Value| {
            plan_converge(
                graph::RawGraph::new(candidate, DocumentKind::Project),
                &cfg,
                Some(donor),
                (&doc, &cfg),
                None,
                None,
            )
        };
        assert!(check(&doc, &doc).unwrap().is_empty());
        let mut changed = doc.clone();
        changed["packages"][key]["resolution"]["integrity"] = "sha512-different".into();
        assert!(matches!(
            check(&changed, &doc),
            Err(LockfileError::ResolutionRequired {
                request: Some(_),
                ..
            })
        ));
        changed = doc.clone();
        changed["snapshots"][key]["optionalDependencies"]["leaf"] = "1.0.0".into();
        assert!(matches!(
            check(&changed, &doc),
            Err(LockfileError::ResolutionRequired {
                request: Some(_),
                ..
            })
        ));
    }

    #[test]
    fn directory_selector_uses_the_locked_artifact_location() {
        let cfg =
            WorkspaceConfig::from_pnpm_version(&json!({}), &"12.29.0".parse().unwrap()).unwrap();
        let mut doc = json!({"packages":{"leaf@file:vendor/leaf":{"resolution":{"type":"directory","directory":"vendor/leaf"}}},"snapshots":{"leaf@file:vendor/leaf":{}}});
        assert!(snapshot_selector_matches(
            &doc,
            &cfg,
            "leaf",
            "file:./vendor/leaf",
            "file:vendor/leaf",
            None
        ));
        assert!(!snapshot_selector_matches(
            &doc,
            &cfg,
            "leaf",
            "file:vendor/other",
            "file:vendor/leaf",
            None
        ));
        assert!(!snapshot_selector_matches(
            &doc,
            &cfg,
            "leaf",
            "file:vendor/leaf",
            "1.0.0",
            None
        ));
        doc["packages"]["leaf@file:vendor/leaf"]["resolution"]["directory"] = "vendor/other".into();
        assert!(!snapshot_selector_matches(
            &doc,
            &cfg,
            "leaf",
            "file:vendor/leaf",
            "file:vendor/leaf",
            None
        ));
        let directory = json!({"packages":{"leaf@file:vendor/leaf":{"resolution":{"type":"directory","directory":"vendor/leaf"}}},"snapshots":{"leaf@file:vendor/leaf":{}}});
        assert!(!snapshot_selector_matches(
            &directory,
            &cfg,
            "leaf",
            "file:/vendor/leaf",
            "file:vendor/leaf",
            None
        ));
        let archive = json!({"packages":{"leaf@file:vendor/leaf.tgz":{"resolution":{"tarball":"file:vendor/leaf.tgz"}}},"snapshots":{"leaf@file:vendor/leaf.tgz":{}}});
        assert!(snapshot_selector_matches(
            &archive,
            &cfg,
            "leaf",
            "file:./vendor/leaf.tgz",
            "file:vendor/leaf.tgz",
            None
        ));
        assert!(!snapshot_selector_matches(
            &archive,
            &cfg,
            "leaf",
            "file:vendor/other.tgz",
            "file:vendor/leaf.tgz",
            None
        ));
    }

    #[test]
    fn ordinary_extension_pin_is_checked_when_publication_also_has_peer_metadata() {
        let key = "host@1.0.0";
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSUFU=";
        let settings = json!({"overrides":{"host>leaf:prod":"2.0.0"},"packageExtensions":{"host":{"dependencies":{"leaf":"^1"}}}});
        let cfg =
            WorkspaceConfig::from_pnpm_version(&settings, &"12.29.0".parse().unwrap()).unwrap();
        let mut registry = RegistryMetadata::default();
        registry.insert(&RegistryRequest::Manifest{name:"host".into(),version:"1.0.0".into()},
            json!({"name":"host","version":"1.0.0","dependencies":{"leaf":"^1"},"peerDependencies":{"leaf":"*"},"dist":{"integrity":integrity,"tarball":"https://example.org/host.tgz"}}),
            "https://example.org/",false).unwrap();
        let mut doc = json!({"overrides":settings["overrides"],"packages":{
            key:{"resolution":{"integrity":integrity},"peerDependencies":{"leaf":"*"}},
            "leaf@1.0.0":{"resolution":{"integrity":integrity}},"leaf@2.0.0":{"resolution":{"integrity":integrity}}
        },"importers":{".":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "snapshots":{key:{"dependencies":{"leaf":"1.0.0"}},"leaf@1.0.0":{},"leaf@2.0.0":{}}});
        let proposal = plan(
            graph::RawGraph::new(&doc, DocumentKind::Project),
            &cfg,
            None,
            Some(&registry),
        )
        .unwrap();
        assert!(!proposal.is_empty());
        proposal.apply(&mut doc);
        assert_eq!(doc["snapshots"][key]["dependencies"]["leaf"], "2.0.0");
        assert!(
            plan(
                graph::RawGraph::new(&doc, DocumentKind::Project),
                &cfg,
                None,
                Some(&registry)
            )
            .unwrap()
            .is_empty()
        );
        // An external binding to the original provider is a peer edge rather
        // than a local fallback, so its identity must not be rewritten.
        let external = "host@1.0.0(leaf@1.0.0)";
        doc["snapshots"].as_object_mut().unwrap().remove(key);
        doc["snapshots"][external] = json!({"dependencies":{"leaf":"1.0.0"}});
        doc["importers"]["."]["dependencies"]["host"]["version"] = "1.0.0(leaf@1.0.0)".into();
        assert!(
            plan(
                graph::RawGraph::new(&doc, DocumentKind::Project),
                &cfg,
                None,
                Some(&registry)
            )
            .unwrap()
            .is_empty()
        );
        // Use a normal pnpm hashed binding, resolved from the root provider.
        // Hashed and explicit representations must make the same decision.
        use crate::model::checksum::{HashStyle, digest};
        let hash = digest("leaf@1.0.0", HashStyle::Sha256);
        let hashed = format!("host@1.0.0({hash})");
        let body = doc["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove(external)
            .unwrap();
        doc["snapshots"][&hashed] = body;
        doc["settings"]["peersSuffixMaxLength"] = 4.into();
        doc["importers"]["."]["dependencies"]["host"]["version"] = format!("1.0.0({hash})").into();
        doc["importers"]["."]["dependencies"]["leaf"] =
            json!({"specifier":"1.0.0","version":"1.0.0"});
        assert!(
            plan(
                graph::RawGraph::new(&doc, DocumentKind::Project),
                &cfg,
                None,
                Some(&registry)
            )
            .unwrap()
            .is_empty()
        );
        // If the installed graph no longer establishes the recorded hashed
        // binding, stop rather than treating it as an ordinary local edge.
        doc["snapshots"][&hashed]["dependencies"]["leaf"] = "2.0.0".into();
        doc["importers"]["."]["dependencies"]["leaf"] =
            json!({"specifier":"2.0.0","version":"2.0.0"});
        assert!(matches!(
            plan(
                graph::RawGraph::new(&doc, DocumentKind::Project),
                &cfg,
                None,
                Some(&registry)
            ),
            Err(LockfileError::ResolutionRequired { request: None, .. })
        ));
    }

    #[test]
    fn extension_tag_history_uses_the_old_hashed_peer_context() {
        use crate::model::checksum::{HashStyle, digest};
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSUFU=";
        let settings = json!({"overrides":{"host>leaf:prod":"latest"},"packageExtensions":{"host":{"dependencies":{"leaf":"^1"}}},"peersSuffixMaxLength":4});
        let cfg =
            WorkspaceConfig::from_pnpm_version(&settings, &"12.29.0".parse().unwrap()).unwrap();
        let hash = digest("a@1.0.0", HashStyle::Sha256);
        let key = format!("host@1.0.0({hash})");
        let doc = json!({"overrides":settings["overrides"],"settings":{"peersSuffixMaxLength":4},
            "packages":{"host@1.0.0":{"resolution":{"integrity":integrity},"peerDependencies":{"a":"*","leaf":"*"}},"a@1.0.0":{"resolution":{}},"leaf@1.0.0":{"resolution":{}}},
            "snapshots":{(&key):{"dependencies":{"a":"1.0.0","leaf":"1.0.0"}},"a@1.0.0":{},"leaf@1.0.0":{}},
            "importers":{".":{"dependencies":{"host":{"specifier":"1","version":format!("1.0.0({hash})")},"a":{"specifier":"1","version":"1.0.0"}}}}});
        let mut registry = RegistryMetadata::default();
        registry.insert(&RegistryRequest::Manifest{name:"host".into(),version:"1.0.0".into()},json!({"name":"host","version":"1.0.0","dependencies":{"leaf":"^1"},"peerDependencies":{"a":"*","leaf":"*"},"dist":{"integrity":integrity,"tarball":"https://example.org/host.tgz"}}),"https://example.org/",false).unwrap();
        assert!(
            plan_converge(
                graph::RawGraph::new(&doc, DocumentKind::Project),
                &cfg,
                Some(&doc),
                (&doc, &cfg),
                None,
                Some(&registry)
            )
            .unwrap()
            .is_empty()
        );
        let next_hash = digest("a@2.0.0", HashStyle::Sha256);
        let next_key = format!("host@1.0.0({next_hash})");
        let mut next = doc.clone();
        let mut previous = next["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove(&key)
            .unwrap();
        previous["dependencies"]["a"] = "2.0.0".into();
        next["snapshots"][&next_key] = previous;
        next["packages"]["a@2.0.0"] = json!({"resolution":{}});
        next["snapshots"]["a@2.0.0"] = json!({});
        next["importers"]["."]["dependencies"]["host"]["version"] =
            format!("1.0.0({next_hash})").into();
        next["importers"]["."]["dependencies"]["a"] = json!({"specifier":"2","version":"2.0.0"});
        assert!(
            plan_converge(
                graph::RawGraph::new(&next, DocumentKind::Project),
                &cfg,
                Some(&next),
                (&doc, &cfg),
                None,
                Some(&registry)
            )
            .unwrap()
            .is_empty()
        );
    }

    #[test]
    fn active_extension_tags_require_selected_release_and_orphans_require_no_publication() {
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSUFU=";
        let key = "host@1.0.0";
        let settings = json!({"overrides":{"host>leaf:prod":"npm:replacement@latest"},
            "packageExtensions":{"host":{"dependencies":{"leaf":"^1"}}}});
        let cfg =
            WorkspaceConfig::from_pnpm_version(&settings, &"12.29.0".parse().unwrap()).unwrap();
        let mut doc = json!({"importers":{".":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"}}}},
            "overrides":settings["overrides"],"packages":{key:{"resolution":{"integrity":integrity}},
                "replacement@2.0.0":{"resolution":{"integrity":integrity}}},
            "snapshots":{key:{"dependencies":{"leaf":"replacement@2.0.0"}},"replacement@2.0.0":{}}});
        let mut registry = RegistryMetadata::default();
        registry.skip_manifest("host", "1.0.0");
        // A successful later lookup replaces the earlier unavailability.
        registry.insert(&RegistryRequest::Manifest{name:"host".into(),version:"1.0.0".into()},
            json!({"name":"host","version":"1.0.0","dist":{"integrity":integrity,"tarball":"https://example.org/host.tgz"}}),
            "https://example.org/",false).unwrap();
        registry.skip_manifest("host", "1.0.0");
        let plan_for = |doc: &Value, registry: &RegistryMetadata| {
            plan(
                graph::RawGraph::new(doc, DocumentKind::Project),
                &cfg,
                Some(doc),
                Some(registry),
            )
        };
        assert!(
            matches!(plan_for(&doc,&registry),Err(LockfileError::ResolutionRequired{request:Some(request),..})
            if matches!(request.as_ref(),RegistryRequest::Version{name,selector} if name=="replacement" && selector=="latest"))
        );
        registry.insert(&RegistryRequest::Version{name:"replacement".into(),selector:"latest".into()},
            json!({"name":"replacement","version":"2.0.0","dist":{"integrity":integrity,"tarball":"https://example.org/replacement.tgz"}}),
            "https://example.org/",false).unwrap();
        assert!(plan_for(&doc, &registry).unwrap().is_empty());
        // The same registry tag can advance after a healthy install. The
        // repair policy retains that installed release without a fresh lookup.
        let scope = graph::RawGraph::new(&doc, DocumentKind::Project)
            .check_scope(&BTreeSet::from([".".to_owned()]), None)
            .unwrap();
        assert!(plan_scoped(&scope, &cfg, None).unwrap().is_empty());
        registry.insert(&RegistryRequest::Version{name:"replacement".into(),selector:"latest".into()},
            json!({"name":"replacement","version":"3.0.0","dist":{"integrity":integrity,"tarball":"https://example.org/replacement-3.tgz"}}),
            "https://example.org/",false).unwrap();
        assert!(
            plan_scoped(&scope, &cfg, Some(&registry))
                .unwrap()
                .is_empty()
        );
        assert!(
            plan_converge(
                graph::RawGraph::new(&doc, DocumentKind::Project),
                &cfg,
                Some(&doc),
                (&doc, &cfg),
                None,
                Some(&registry)
            )
            .unwrap()
            .is_empty()
        );
        let mut changed_base = doc.clone();
        changed_base["snapshots"][key]["dependencies"]["leaf"] = "replacement@1.0.0".into();
        assert!(
            plan_converge(
                graph::RawGraph::new(&doc, DocumentKind::Project),
                &cfg,
                Some(&doc),
                (&changed_base, &cfg),
                None,
                Some(&registry)
            )
            .is_err()
        );
        changed_base["snapshots"][key] = json!({});
        assert!(
            plan_converge(
                graph::RawGraph::new(&doc, DocumentKind::Project),
                &cfg,
                Some(&doc),
                (&changed_base, &cfg),
                None,
                Some(&registry)
            )
            .is_err()
        );
        doc["importers"] = json!({".":{}});
        assert!(
            plan_for(&doc, &RegistryMetadata::default())
                .unwrap()
                .is_empty()
        );
    }
}
