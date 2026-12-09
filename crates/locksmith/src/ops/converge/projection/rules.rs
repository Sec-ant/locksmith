//! Validate the configuration represented by each lock and select the final
//! catalog pins and importer edges required by the edited rules.
use std::collections::{BTreeMap, BTreeSet};

use crate::model::error::missing;
use crate::ops::converge::importer_dependency;
use crate::{
    LockfileError, Value, WorkspaceConfig, model::catalog, model::graph, model::manifest,
    model::pin, model::schema, resolve,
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
    spec: &str,
    pin: &str,
    entry: Option<&Value>,
    config: &WorkspaceConfig,
) -> bool {
    if let Some(path) = pin.strip_prefix("link:") {
        links.contains_target(importer, path)
            && entry.is_none_or(|entry| catalog::link_entry_fits(spec, entry, Some(config)))
            && catalog_link_destination(spec, importer, config).is_none_or(|(from, declared)| {
                graph::linked_importer(importer, path) == graph::linked_importer(from, declared)
            })
    } else {
        catalog::consumer_fits(document, name, spec, pin, entry, Some(config))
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

pub(super) fn catalogs(
    output: &mut Value,
    docs: [&Value; 2],
    configs: [&WorkspaceConfig; 2],
    affected: &BTreeSet<String>,
) -> Result<RootChoices, LockfileError> {
    let mut choices = RootChoices::new();
    let links = docs.map(|doc| graph::LinkedProjects::new(doc.get("importers")));
    let consumers = docs.map(catalog::consumers);
    let [old, new] = configs.map(|c| &c.catalogs);
    let names: BTreeSet<_> = old.keys().chain(new.keys()).collect();
    for catalog in names {
        let slots = [old.get(catalog), new.get(catalog)];
        let names: BTreeSet<_> = slots.iter().flatten().flat_map(|m| m.keys()).collect();
        for name in names {
            let [before, after] = slots.map(|m| m.and_then(|v| v.get(name)));
            let [base, installed] = docs.map(|d| d.get("catalogs")?.get(catalog)?.get(name));
            if before == after && base == installed {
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
            let mut effective = [None; 2];
            for (side, (entry, spec)) in
                [(base, before), (installed, after)].into_iter().enumerate()
            {
                if let Some(spec) = spec {
                    let interpreted = catalog::CatalogSpecifier::from_pins(
                        spec,
                        users[side]
                            .iter()
                            .filter_map(|(_, _, dep)| dep["version"].as_str()),
                        configs[side],
                    )
                    .ok_or_else(error)?;
                    effective[side] = Some(interpreted);
                    if let Some(v) = entry
                        && !interpreted.link_entry_fits(v)
                    {
                        return Err(error());
                    }
                } else if entry.is_some() {
                    return Err(error());
                }
            }
            if let (Some(spec), Some(installed)) = (after, installed) {
                let mut entry = installed.clone();
                let users = users[1].iter().copied();
                for (id, group, dep) in users.clone() {
                    if !dep["version"].as_str().is_some_and(|pin| {
                        catalog_pin_fits(
                            (docs[1], &links[1]),
                            id,
                            name,
                            spec,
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
                // pnpm may omit the catalog record for an existing exact
                // release. A new consumer can use that same locked release.
                let final_spec = effective[1].expect("configured catalog");
                let (target, range) = final_spec.target_range(name);
                if before == after
                    && base.is_none()
                    && range.parse::<node_semver::Version>().is_ok()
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
                                    spec,
                                    p,
                                    Some(installed),
                                    configs[1],
                                )
                            })
                    };
                    if users
                        .clone()
                        .all(|(id, _, dep)| fits(dep) || portable || retains_own_pin(id))
                    {
                        entry["version"] = pin.into();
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
) -> Result<RootChoices, LockfileError> {
    if configs[0].catalogs == configs[1].catalogs
        && overrides.is_empty()
        && docs[0].get("catalogs") == docs[1].get("catalogs")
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
                });
            if !(changed_catalog || overrides.contains(name.as_str()) && old != new) {
                continue;
            }
            let choice = match (entries[0], entries[1], new) {
                (Some(left), Some(right), Some(spec)) => {
                    let catalog = catalog_name(spec);
                    let entry = catalog.and_then(|c| output["catalogs"][c].get(name));
                    let effective = if let Some(c) = catalog {
                        configs[1]
                            .catalogs
                            .get(c)
                            .and_then(|m| m.get(name))
                            .ok_or_else(|| {
                                missing(
                                    &["catalogs", c, name],
                                    "referenced catalog declaration is missing",
                                )
                            })?
                            .as_str()
                    } else {
                        spec
                    };
                    let accepts = |dep: &Value, doc: &Value, links: &graph::LinkedProjects<'_>| {
                        dep["version"].as_str().is_some_and(|pin| {
                            if catalog.is_some() && pin.starts_with("link:") {
                                return catalog_pin_fits(
                                    (doc, links),
                                    id,
                                    name,
                                    effective,
                                    pin,
                                    entry,
                                    configs[1],
                                );
                            }
                            catalog::accepts_pin(name, effective, pin, doc, Some(configs[1]))
                                || (effective.parse::<node_semver::Range>().is_err()
                                    && pin::alias(effective).is_none()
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
                        || left["version"].as_str().is_some_and(|p| {
                            catalog_pin_fits(
                                (docs[0], &base_links),
                                id,
                                name,
                                effective,
                                p,
                                entry,
                                configs[1],
                            )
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
pub(in crate::ops::converge) fn check_installed_rules(
    [base, donor]: [&Value; 2],
    [before, after]: [&WorkspaceConfig; 2],
    policy: &crate::model::config::ResolutionCompatibility<'_>,
    changed: &BTreeSet<&str>,
    registry: Option<&crate::RegistryMetadata>,
) -> Result<(), LockfileError> {
    let previous = manifest::Overrides::new(base, before);
    let current = manifest::Overrides::new(donor, after);
    let mut samples = std::collections::HashMap::new();
    for (key, body) in graph::section(base, "snapshots").into_iter().flatten() {
        samples.entry(pin::package_key(key)).or_insert(body);
    }
    for (key, body) in graph::section(donor, "snapshots").into_iter().flatten() {
        let pkg = pin::package_key(key);
        let Some((parent, version)) = pkg.rsplit_once('@') else {
            continue;
        };
        let old = base["snapshots"]
            .get(key)
            .or_else(|| samples.get(pkg).copied());
        let new_pkg = &donor["packages"][pkg];
        let expected = if !policy.unchanged(pkg) {
            policy.effective_extensions(pkg).ok_or_else(|| {
                missing(&["packageExtensions", pkg], "invalid extension declaration")
            })?
        } else {
            Default::default()
        };
        for (index, field) in ["peerDependencies", "peerDependenciesMeta"]
            .into_iter()
            .enumerate()
        {
            for (&name, &val) in &expected[1][index + 2] {
                if expected[0][index + 2].get(name) != Some(&val)
                    && base["packages"][pkg][field].get(name).is_none()
                    && new_pkg[field].get(name) != Some(val)
                    && current.relevant(name, parent, version).is_empty()
                {
                    return Err(missing(
                        &["packages", pkg, field, name],
                        "installed package is missing the declared peer extension",
                    ));
                }
            }
        }
        let changed_edges = super::edges(body)
            .map(|(_, n, _)| n.as_str())
            .chain(
                old.into_iter()
                    .flat_map(super::edges)
                    .map(|(_, n, _)| n.as_str()),
            )
            .filter(|n| changed.contains(*n))
            .chain(expected[1][0].keys().chain(expected[1][1].keys()).copied())
            .collect::<BTreeSet<_>>();
        for name in changed_edges {
            if new_pkg["peerDependencies"].get(name).is_some() {
                continue;
            }
            let required = expected[1][0].get(name);
            let ext = expected[1][1]
                .get(name)
                .or(required)
                .and_then(|v| v.as_str());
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
            let publication = if competing {
                let group = pin.or(previous_edge).expect("retained dependency").0;
                resolve::published::declaration(
                    registry,
                    after,
                    new_pkg,
                    pkg,
                    group,
                    name,
                    "original dependency declaration is needed to verify the installed competing override",
                )?
            } else {
                None
            };
            let published_required = publication.is_some()
                && pin
                    .or(previous_edge)
                    .is_some_and(|(group, _)| group == "dependencies");
            let Some(spec) = publication.as_deref().or(ext).or(overridden.then_some("*")) else {
                continue;
            };
            let parent = serde_json::json!({"name":parent,"version":version});
            let spec = current.apply(&parent, ".", name, spec)?;
            let valid = match (spec.as_deref(), pin) {
                (None, p) => p.is_none(),
                (Some(_), None) => {
                    !published_required && (required.is_none() || expected[1][1].contains_key(name))
                }
                (Some(s), Some((_, p))) if competing || overridden || previous_edge.is_none() => {
                    s.parse::<node_semver::Range>().is_err() && pin::alias(s).is_none()
                        || catalog::accepts_pin(name, s, p, donor, Some(after))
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
mod override_transition_contracts {
    use super::*;
    use serde_json::json;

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
        for (selector, valid) in [("^1", true), ("^2", false)] {
            let mut registry = RegistryMetadata::default();
            registry.insert(&RegistryRequest::Manifest{name:"host".into(),version:"1.0.0".into()},
                json!({"name":"host","version":"1.0.0","dependencies":{"leaf":selector},
                    "dist":{"integrity":integrity,"tarball":"https://example.org/host/-/host-1.0.0.tgz"}}),"https://example.org/",false).unwrap();
            assert_eq!(check(&donor, Some(&registry)).is_ok(), valid);
            if valid {
                let mut missing = donor.clone();
                missing["snapshots"]["host@1.0.0"] = json!({});
                assert!(
                    matches!(check(&missing,Some(&registry)),Err(LockfileError::ResolutionRequired{path,..})
                    if path==["snapshots","host@1.0.0","leaf"])
                );
            }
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
