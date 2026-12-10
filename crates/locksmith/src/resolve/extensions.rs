//! Repair ordinary dependencies declared by a package extension when the final
//! workspace overrides their version independently of the published range.
use std::collections::{BTreeSet, HashMap};

use crate::{
    LockfileError, Value, WorkspaceConfig, model::catalog, model::config, model::graph,
    model::manifest, model::patch, model::pin, peer,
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

    /// Returns whether the plan added records whose own constraints need checking.
    pub(crate) fn apply(self, doc: &mut Value) -> bool {
        let added = !self.records.is_empty();
        for (section, key, value) in self.records {
            doc[section][key] = value;
        }
        for (key, group, name, pin) in self.edges {
            doc["snapshots"][key][group][name] = pin.into();
        }
        added
    }
}

/// Find exact, consumer-specific corrections. An installed lock can also
/// witness records discarded when convergence selected a baseline subtree.
pub(crate) fn plan(
    graph: graph::RawGraph<'_>,
    cfg: &WorkspaceConfig,
    installed: Option<&Value>,
    registry: Option<&crate::RegistryMetadata>,
) -> Result<Plan, LockfileError> {
    plan_inner(graph.document(), cfg, installed, None, registry)
}

/// Repair may preserve unrelated stale records. Its verified reachable scope
/// binds the closure to the exact document used for extension planning.
pub(crate) fn plan_scoped(
    graph: &graph::ScopedGraph<'_>,
    cfg: &WorkspaceConfig,
    registry: Option<&crate::RegistryMetadata>,
) -> Result<Plan, LockfileError> {
    plan_inner(graph.document(), cfg, None, Some(graph.closure()), registry)
}

fn plan_inner(
    doc: &Value,
    cfg: &WorkspaceConfig,
    installed: Option<&Value>,
    reachable: Option<&graph::DependencyClosure>,
    registry: Option<&crate::RegistryMetadata>,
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

    let mut rules: HashMap<_, Vec<_>> = HashMap::new();
    for (selector, body) in extensions {
        let (_, name, _) = crate::model::schema::override_selector(selector);
        rules
            .entry(name)
            .or_default()
            .push((selector.as_str(), body));
    }
    let overrides = manifest::Overrides::new(doc, cfg);
    let mut constraints = HashMap::new();
    for (release, pkg) in graph::section(doc, "packages").into_iter().flatten() {
        if reachable.is_some_and(|c| !c.packages.contains(release)) {
            continue;
        }
        let Some((parent, version)) = release.rsplit_once('@') else {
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
        for (name, value) in &fields[0] {
            if fields[1].contains_key(name)
                || fields[2].contains_key(name)
                || pkg["peerDependencies"].get(*name).is_some()
            {
                continue;
            }
            let relevant = overrides.relevant(name, parent, version);
            let spec = if relevant.iter().any(|rule| rule.requires_authored_group()) {
                // A real publication can shadow an extension or promote a
                // peer. A snapshot group cannot establish the authored role.
                super::published::effective_ordinary_declaration(
                    registry,
                    cfg,
                    &overrides,
                    pkg,
                    release,
                    name,
                    "original declaration is needed to repair a group-qualified extension",
                )?
                .filter(|role| role.group == "dependencies" && role.overridden)
                .map(|role| std::borrow::Cow::Owned(role.specifier))
            } else if manifest::OverrideTarget::all_unconditional(&relevant) {
                let Some(declaration) = value.as_str() else {
                    continue;
                };
                overrides.apply(&identity, ".", name, declaration, Some("dependencies"))?
            } else {
                continue;
            };
            if let Some(spec) = spec
                && pin::alias(&spec)
                    .map_or(spec.as_ref(), |(_, v)| v)
                    .parse::<node_semver::Version>()
                    .is_ok()
            {
                constraints
                    .entry(release.as_str())
                    .or_insert_with(Vec::new)
                    .push((*name, spec));
            }
        }
    }
    if constraints.is_empty() {
        return Ok(plan);
    }
    let peers = peer::Merger::new([Some(doc), installed, None]);
    let mut needed = BTreeSet::new();
    for (key, body) in graph::section(doc, "snapshots").into_iter().flatten() {
        if reachable.is_some_and(|c| !c.snapshots.contains(key)) {
            continue;
        }
        let Some(targets) = constraints.get(pin::package_key(key)) else {
            continue;
        };
        if patch::hash_in_key(key).is_some() {
            continue;
        }
        let mut changes = Vec::new();
        for (name, spec) in targets {
            let edge = graph::dependency(body, name);
            if edge.is_some_and(|(_, pin)| catalog::accepts_pin(name, spec, pin, doc, cfg)) {
                continue;
            }
            let pin = peers
                .exact_override([key], cfg, name, spec)
                .or_else(|| {
                    let donor = installed?;
                    let (_, selected) = graph::dependency(donor["snapshots"].get(key)?, name)?;
                    let pin = peers.exact_override([key, key], cfg, name, spec)?;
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
            changes.push((edge.map_or("dependencies", |(g, _)| g), *name, pin));
        }
        for (_, name, pin) in &changes {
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
            for group in ["dependencies", "optionalDependencies"] {
                for (sibling, value) in graph::section(body, group).into_iter().flatten() {
                    if sibling == name || changes.iter().any(|(_, edited, _)| edited == sibling) {
                        continue;
                    }
                    if let Some(reference) = value.as_str() {
                        verify_provider(
                            [doc, installed.unwrap_or(doc)],
                            key,
                            sibling,
                            reference,
                            name,
                            pin,
                        )?;
                    }
                }
            }
            for (_, sibling, reference) in &changes {
                if sibling != name {
                    verify_provider(
                        [doc, installed.unwrap_or(doc)],
                        key,
                        sibling,
                        reference,
                        name,
                        pin,
                    )?;
                }
            }
        }
        plan.edges.extend(
            changes
                .into_iter()
                .map(|(group, name, pin)| (key.clone(), group, name.to_owned(), pin)),
        );
    }
    if !needed.is_empty() {
        let donor = installed.expect("missing targets came from the installed lock");
        let closure = graph::closure_from_edges(donor, &serde_json::json!({}), None, &needed)?;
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
    fn group_qualified_extension_repair_uses_published_role() {
        let settings = json!({"overrides":{"host>leaf:prod":"2.0.0"},
            "packageExtensions":{"host":{"dependencies":{"leaf":"^1"}}}});
        let cfg =
            WorkspaceConfig::from_pnpm_version(&settings, &"12.25.1".parse().unwrap()).unwrap();
        let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSUFU=";
        let mut doc = json!({"overrides":settings["overrides"],"packages":{
            "host@1.0.0":{"resolution":{"integrity":integrity}},
            "leaf@1.0.0":{"resolution":{"integrity":integrity}},"leaf@2.0.0":{"resolution":{"integrity":integrity}}
        },"snapshots":{"host@1.0.0":{"dependencies":{"leaf":"1.0.0"}},"leaf@1.0.0":{},"leaf@2.0.0":{}}});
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
