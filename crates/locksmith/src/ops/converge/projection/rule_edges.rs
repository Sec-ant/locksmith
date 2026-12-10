//! Apply changed package extensions and overrides to one snapshot's dependency edges.
use std::collections::BTreeSet;

use super::{
    Projector, SnapshotEdit,
    bindings::{Binding, Interface},
    rules::{PublicationRole, checkable_registry_selector},
};
use crate::{
    LockfileError, Value,
    model::{
        catalog, config,
        error::missing,
        graph::{self, dependency},
        manifest, patch, pin, workspace_links,
    },
    resolve,
};

impl Projector<'_> {
    pub(super) fn apply_rules(
        &mut self,
        old: &str,
        next: &str,
        edit: &mut SnapshotEdit,
    ) -> Result<(), LockfileError> {
        let [base, donor] = self.docs;
        let pkg = pin::package_key(old);
        let ext = !self.policy.unchanged(old);
        let overridden = self.override_edits.get(pkg).cloned().unwrap_or_default();
        let rules = if ext {
            self.policy.effective_extensions(old).ok_or_else(|| {
                missing(&["packageExtensions", pkg], "invalid extension declaration")
            })?
        } else {
            Default::default()
        };
        let old_pkg = &base["packages"][pkg];
        let new_pkg = &donor["packages"][pkg];
        let mut changed = overridden.clone();
        for (before, after) in rules[0][..2].iter().zip(&rules[1][..2]) {
            changed.extend(
                before
                    .keys()
                    .chain(after.keys())
                    .copied()
                    .filter(|n| before.get(n) != after.get(n)),
            );
        }
        let mut peer_names =
            Self::changed_peer_declarations(pkg, [old_pkg, new_pkg], &rules, &overridden)?;
        // A changed ordinary dependency or override can supply an existing peer
        // without changing the peer range published in the package record.
        for &name in &changed {
            if (old_pkg["peerDependencies"].get(name).is_some()
                || new_pkg["peerDependencies"].get(name).is_some())
                && dependency(&base["snapshots"][old], name)
                    != dependency(&donor["snapshots"][next], name)
            {
                peer_names.insert(name);
            }
        }
        if !peer_names.is_empty() {
            let package = self
                .packages
                .entry(pkg.into())
                .or_insert_with(|| old_pkg.clone());
            for field in ["peerDependencies", "peerDependenciesMeta"] {
                if let Some(v) = new_pkg.get(field) {
                    package[field] = v.clone();
                } else {
                    package.as_object_mut().unwrap().remove(field);
                }
            }
            let mut original = self.interface(0, old)?;
            let mut installed = self.interface(1, next)?;
            for &name in &peer_names {
                let before = original.remove(name).unwrap_or_default();
                let after = installed.remove(name).unwrap_or_default();
                if before != after {
                    edit.declared.insert(name.to_owned(), (before, after));
                }
            }
            changed.extend(peer_names.iter().copied());
        }
        self.apply_rule_edges([old, next], &rules, &overridden, &peer_names, changed, edit)
    }

    fn changed_peer_declarations<'a>(
        pkg: &str,
        [old_pkg, new_pkg]: [&'a Value; 2],
        rules: &[config::ExtensionFields<'_>; 2],
        overridden: &BTreeSet<&str>,
    ) -> Result<BTreeSet<&'a str>, LockfileError> {
        let mut peer_names = BTreeSet::new();
        for (index, field) in ["peerDependencies", "peerDependenciesMeta"]
            .into_iter()
            .enumerate()
        {
            let before = &rules[0][index + 2];
            let after = &rules[1][index + 2];
            let allowed = |n: &str| before.get(n) != after.get(n) || overridden.contains(n);
            for n in [old_pkg, new_pkg]
                .into_iter()
                .filter_map(|p| graph::section(p, field))
                .flat_map(|m| m.keys())
            {
                if old_pkg[field].get(n) != new_pkg[field].get(n) {
                    if !allowed(n) {
                        return Err(missing(
                            &["packages", pkg, field, n],
                            "peer declaration changed outside the edited workspace rules",
                        ));
                    }
                    peer_names.insert(n.as_str());
                }
            }
            for (&name, &declaration) in after {
                if before.get(name) != Some(&declaration)
                    && old_pkg[field].get(name).is_none()
                    && !overridden.contains(name)
                    && new_pkg[field].get(name) != Some(declaration)
                {
                    return Err(missing(
                        &["packages", pkg, field, name],
                        "installed package is missing the declared peer extension",
                    ));
                }
            }
        }
        Ok(peer_names)
    }

    fn apply_rule_edges(
        &mut self,
        [old, next]: [&str; 2],
        [previous_rules, rules]: &[config::ExtensionFields<'_>; 2],
        overridden: &BTreeSet<&str>,
        peer_names: &BTreeSet<&str>,
        changed: BTreeSet<&str>,
        edit: &mut SnapshotEdit,
    ) -> Result<(), LockfileError> {
        if changed.is_empty() {
            return Ok(());
        }
        let [base, donor] = self.docs;
        let pkg = pin::package_key(old);
        let new_pkg = &donor["packages"][pkg];
        let previous = &base["snapshots"][old];
        let installed = &donor["snapshots"][next];
        let (parent_name, version) = pkg
            .rsplit_once('@')
            .ok_or_else(|| missing(&["packages", pkg], "expected a package identity"))?;
        let parent = serde_json::json!({"name":parent_name,"version":version});
        let unpatched = patch::hash_in_key(old).is_none();
        let registry = self.registry.filter(|r| {
            unpatched
                && (r.hook_processed
                    || !self.config.resolution.has_pnpmfile()
                        && base.get("pnpmfileChecksum").is_none())
        });
        let has_publication = registry.is_some_and(|r| r.releases.contains_key(pkg));
        for name in changed {
            let declaration = config::ordinary_extension(rules, name)
                .map(|(group, value)| {
                    value.as_str().map(|spec| (group, spec)).ok_or_else(|| {
                        missing(
                            &["packageExtensions", pkg, name],
                            "expected a dependency specifier",
                        )
                    })
                })
                .transpose()?;
            let old_edge = dependency(previous, name);
            let installed_edge = dependency(installed, name);
            let coverage = override_coverage(self.overrides.relevant(name, parent_name, version));
            // A pin records the selected release, not the authored selector.
            // Equal installed edges witness no change for noncompeting rules
            // if that parent has no publication; unrelated cached manifests
            // must not force a lookup. Check actual publication evidence and
            // competing outcomes even when the two pins agree.
            let group_changed = self.overrides.changed_group_rule(
                &self.baseline_overrides,
                name,
                parent_name,
                version,
            );
            let needs_declaration = group_changed
                || (declaration.is_none()
                    && coverage != OverrideCoverage::Fixed
                    && old_edge.is_some()
                    && (coverage == OverrideCoverage::Competing
                        || (overridden.contains(name)
                            && (has_publication
                                || (old_edge != installed_edge
                                    && registry.is_some_and(|r| {
                                        !r.unavailable_manifests.contains(pkg)
                                    }))))));
            let ordinary = !peer_names.contains(name);
            let published = if needs_declaration && !ordinary {
                let group = installed_edge
                    .or(old_edge)
                    .map_or("peerDependencies", |edge| edge.0);
                resolve::published::declaration(
                    self.registry,
                    self.config,
                    new_pkg,
                    pkg,
                    group,
                    name,
                    "original dependency declaration is needed to retain the baseline pin",
                )?
                .map(|spec| (group, spec))
            } else {
                None
            };
            let known = declaration
                .map(|(group, spec)| (spec, Some(group)))
                .or(published
                    .as_ref()
                    .map(|(group, spec)| (spec.as_str(), Some(*group))))
                .or((coverage == OverrideCoverage::Fixed).then_some(("*", None)));
            let (mut constraint, mut published_role) = if needs_declaration && ordinary {
                let role = resolve::published::effective_ordinary_declaration(
                    self.registry,
                    self.config,
                    &self.overrides,
                    new_pkg,
                    pkg,
                    name,
                    "original dependency declaration is needed to retain the baseline pin",
                )?;
                PublicationRole::constraint(role)
            } else {
                (
                    match known {
                        Some((spec, group)) => {
                            self.overrides.apply(&parent, ".", name, spec, group)?
                        }
                        None => None,
                    },
                    PublicationRole::NotChecked,
                )
            };
            let fits = |spec: &str, pin: &str, doc: &Value, config| {
                if spec.starts_with("link:") {
                    same_link_target(spec, pin)
                } else {
                    catalog::accepts_pin(name, spec, pin, doc, config)
                }
            };
            let can_retain = |spec: &str| {
                !peer_names.contains(name)
                    && old_edge.is_some_and(|(_, old_pin)| fits(spec, old_pin, base, self.config))
            };
            let checkable = |spec: &str| {
                spec.starts_with("link:")
                    || ordinary && checkable_registry_selector(self.config, spec)
            };
            let mut check_pin = old_edge.is_none()
                || coverage == OverrideCoverage::Fixed
                || published.is_some()
                || published_role != PublicationRole::NotChecked;
            let before = &self.baseline_overrides;
            let previous_replacements = || before.relevant(name, parent_name, version);
            let fixed_before = || {
                if override_coverage(previous_replacements()) == OverrideCoverage::Fixed {
                    before.apply(&parent, ".", name, "*", None)
                } else {
                    Ok(None)
                }
            };
            let previously_admitted = |old_pin: &str| -> Result<bool, LockfileError> {
                let admitted = |spec: &str| {
                    fits(spec, old_pin, base, before.configuration())
                        || pin::recorded_tag_alias(name, spec, old_pin)
                };
                if let Some((group, spec)) = config::ordinary_extension(previous_rules, name)
                    .and_then(|(group, value)| value.as_str().map(|spec| (group, spec)))
                    && before
                        .apply(&parent, ".", name, spec, Some(group))?
                        .as_deref()
                        .is_some_and(admitted)
                {
                    return Ok(true);
                }
                if overridden.contains(name) {
                    if let Some(spec) = fixed_before()? {
                        return Ok(admitted(&spec));
                    }
                    // A removed override can explain the pin even without an old extension.
                    // For a qualified selector the original declaration decides whether it applied.
                    for rule in previous_replacements() {
                        if let Some(spec) = rule.value.as_str()
                            && before
                                .resolve(".", name, spec)?
                                .as_deref()
                                .is_some_and(admitted)
                        {
                            return Ok(true);
                        }
                    }
                }
                Ok(false)
            };
            // An unchanged pin outside the old rules can witness a shadowing
            // published declaration. Changed or formerly admitted pins need the manifest.
            let needs_publication = match (old_edge, installed_edge, constraint.as_deref()) {
                (Some((_, old_pin)), Some((_, pin)), Some(spec))
                    if !check_pin
                        && declaration.is_some()
                        && checkable(spec)
                        && !fits(spec, pin, donor, self.config)
                        && !can_retain(spec) =>
                {
                    old_pin != pin || previously_admitted(old_pin)?
                }
                // A declaration supplied by an extension may be shadowed
                // by the publication. A surviving installed edge therefore
                // requires publication evidence even if the extension is removed.
                (_, Some(_), None)
                    if declaration.is_some() && coverage != OverrideCoverage::Fixed =>
                {
                    true
                }
                _ => false,
            };
            let verify_group = if declaration.is_some()
                && coverage != OverrideCoverage::Fixed
                && (has_publication || needs_publication || coverage == OverrideCoverage::Competing)
            {
                installed_edge.or(old_edge).map(|(group, _)| group)
            } else {
                None
            };
            let reason =
                "package declaration is needed to verify a pin outside the extension constraint";
            if verify_group.is_some() && !unpatched {
                return Err(missing(&["snapshots", next, name], reason));
            }
            if ordinary && verify_group.is_some() {
                let role = resolve::published::effective_ordinary_declaration(
                    self.registry,
                    self.config,
                    &self.overrides,
                    new_pkg,
                    pkg,
                    name,
                    reason,
                )?;
                if let Some(role) = &role {
                    check_pin = role.overridden || !can_retain(&role.specifier);
                }
                (constraint, published_role) = PublicationRole::constraint(role);
            }
            let verified;
            if !ordinary && let Some(group) = verify_group {
                verified = resolve::published::declaration(
                    self.registry,
                    self.config,
                    new_pkg,
                    pkg,
                    group,
                    name,
                    reason,
                )?;
                constraint = if let Some(spec) = verified.as_deref() {
                    if let Some(replacement) =
                        self.overrides.select(&parent, name, spec, Some(group))?
                    {
                        check_pin = true;
                        self.overrides.resolve(".", name, replacement)?
                    } else {
                        check_pin = !can_retain(spec);
                        Some(spec.into())
                    }
                } else {
                    None
                };
            }
            if let Some(expected) = published_role.group()
                && installed_edge.is_some_and(|(actual, _)| actual != expected)
            {
                return Err(missing(
                    &["snapshots", next, name],
                    "installed dependency group differs from its effective published declaration",
                ));
            }
            // Snapshot edges carry the selected version, not the distribution tag.
            if check_pin
                && !peer_names.contains(name)
                && let (Some(spec), Some((group, installed_pin))) =
                    (constraint.as_deref(), installed_edge)
                && let Some((target, selector)) = pin::alias(spec)
                && pin::is_dist_tag(selector)
                && !self.config.valid_range(selector)
                && !self.config.valid_version(selector)
            {
                if !pin::recorded_tag_alias(name, spec, installed_pin) {
                    return Err(missing(
                        &["snapshots", next, name],
                        format!(
                            "installed pin {installed_pin} does not identify a release of {target}"
                        ),
                    ));
                }
                // An unchanged declaration and its locked release witness the old tag selection.
                // A hook-processed manifest describes only the final configuration.
                if old_edge == installed_edge && fixed_before()?.as_deref() == Some(spec) {
                    continue;
                }
                if old_edge == installed_edge
                    && has_publication
                    && registry.is_some_and(|r| !r.hook_processed)
                {
                    let previous = resolve::published::effective_ordinary_declaration(
                        self.registry,
                        self.baseline_overrides.configuration(),
                        &self.baseline_overrides,
                        &base["packages"][pkg],
                        pkg,
                        name,
                        "original declaration is needed to verify a retained tag",
                    )?;
                    if previous
                        .as_ref()
                        .is_some_and(|role| role.group == group && role.specifier == spec)
                    {
                        continue;
                    }
                }
                let selected = self
                    .registry
                    .and_then(|r| r.selected(target, selector))
                    .ok_or_else(|| {
                        resolve::published::need_version(
                            &["snapshots", next, name],
                            name,
                            spec,
                            self.config,
                            self.registry,
                            format!("registry selection is needed to verify {spec}"),
                        )
                    })?;
                constraint = Some(format!("npm:{selected}").into());
            }
            if (known.is_some() || published_role != PublicationRole::NotChecked)
                && constraint.is_none()
                && installed_edge.is_some()
            {
                return Err(missing(
                    &["snapshots", next, name],
                    "installed snapshot contains a dependency removed by an override",
                ));
            }
            let mut installed_edge = installed_edge;
            let recovered;
            if let Some(spec) = constraint.as_deref() {
                let required_missing = installed_edge.is_none()
                    && !published_role.permits_omission(|| {
                        !rules[0].contains_key(name) || rules[1].contains_key(name)
                    });
                let wrong_pin = check_pin
                    && checkable(spec)
                    && installed_edge.is_some_and(|(_, pin)| !fits(spec, pin, donor, self.config));
                if required_missing || wrong_pin {
                    if old_edge.is_none()
                        && unpatched
                        && declaration.is_some_and(|(_, d)| d != spec)
                        && rules[0].contains_key(name)
                        && !rules[1].contains_key(name)
                        && new_pkg["peerDependencies"].get(name).is_none()
                        && let Some(pin) =
                            self.peers
                                .exact_override([old, next], self.config, name, spec)
                        && (!self.config.resolution.has_pnpmfile()
                            || resolve::published::hook_requires_dependency(
                                self.registry,
                                self.config,
                                &self.overrides,
                                donor,
                                pkg,
                                name,
                                spec,
                            )?)
                    {
                        recovered = pin;
                        installed_edge = Some(("dependencies", recovered.as_str()));
                    } else {
                        let reason = match installed_edge {
                            Some((_, pin)) => format!(
                                "installed pin {pin} does not satisfy the effective workspace rule {spec}"
                            ),
                            None => format!(
                                "installed snapshot is missing the required extension dependency {spec}"
                            ),
                        };
                        return Err(missing(&["snapshots", next, name], reason));
                    }
                }
            }
            // A range edit permits the original version even if pnpm updated
            // the same dependency elsewhere. Keep its complete peer instance.
            let new_edge = match (old_edge, installed_edge, constraint.as_deref()) {
                (Some((_, old_pin)), Some((group, _)), Some(spec)) if can_retain(spec) => {
                    Some((group, old_pin))
                }
                _ => installed_edge,
            };
            if old_edge == new_edge {
                continue;
            }
            self.replace_edge(edit, pkg, name, old_edge, new_edge)?;
        }
        Ok(())
    }

    fn replace_edge(
        &mut self,
        edit: &mut SnapshotEdit,
        parent_package: &str,
        name: &str,
        old_edge: Option<(&str, &str)>,
        new_edge: Option<(&str, &str)>,
    ) -> Result<(), LockfileError> {
        let body = &mut edit.body;
        if let Some((g, _)) = old_edge {
            graph::remove_from_section(body, g, name);
        }
        if let Some((g, pin)) = new_edge {
            body[g][name] = pin.into();
        }
        if old_edge.map(|e| e.1) != new_edge.map(|e| e.1) {
            edit.touched.insert(name.to_owned());
            let mut interfaces = [Interface::new(), Interface::new()];
            for (side, edge) in [old_edge, new_edge].into_iter().enumerate() {
                if let Some((_, pin)) = edge
                    && !pin.starts_with("link:")
                {
                    let key = graph::snapshot_key(
                        name,
                        pin,
                        graph::section(self.docs[side], "snapshots"),
                    );
                    if self.docs[side]["snapshots"].get(&key).is_none() {
                        return Err(missing(
                            &["snapshots", &key],
                            "missing locked extension dependency",
                        ));
                    }
                    if self.docs[side]["packages"][parent_package]["peerDependencies"]
                        .get(name)
                        .is_none()
                    {
                        interfaces[side] = self.interface(side, &key)?;
                    }
                    if side == 1 {
                        self.new_children.insert(key);
                    }
                }
            }
            for n in interfaces[0].keys().chain(interfaces[1].keys()) {
                edit.peer_change(
                    name,
                    n,
                    interfaces[0].get(n).unwrap_or(&Binding::Absent),
                    interfaces[1].get(n).unwrap_or(&Binding::Absent),
                );
            }
        }
        Ok(())
    }
}

// An extension declaration can retain the author's relative path spelling.
fn same_link_target(spec: &str, pin: &str) -> bool {
    if workspace_links::same_link_pin(spec, pin) {
        return true;
    }
    let (Some(left), Some(right)) = (spec.strip_prefix("link:"), pin.strip_prefix("link:")) else {
        return false;
    };
    let relative = |path: &str| {
        !path.starts_with('/') && path.as_bytes().get(1) != Some(&b':') && !path.starts_with('\\')
    };
    relative(left)
        && relative(right)
        && graph::linked_importer(".", left) == graph::linked_importer(".", right)
}

#[derive(PartialEq, Eq)]
enum OverrideCoverage {
    Conditional,
    Fixed,
    Competing,
}

// A matching parent-specific fallback always wins over generic selectors.
// A ranged rule only makes the result depend on the declaration if it can
// choose a different replacement.
fn override_coverage(mut relevant: Vec<&manifest::OverrideTarget>) -> OverrideCoverage {
    let requires_group = relevant.iter().any(|rule| rule.requires_authored_group());
    let parent_fallback = relevant.iter().any(|rule| {
        !rule.is_conditional() && manifest::override_selector(rule.selector).0.is_some()
    });
    if parent_fallback {
        relevant.retain(|rule| manifest::override_selector(rule.selector).0.is_some());
    }
    let has_fallback = relevant.iter().any(|rule| !rule.is_conditional());
    if !has_fallback {
        return OverrideCoverage::Conditional;
    }
    let competing = requires_group
        || relevant.iter().any(|rule| rule.is_conditional())
            && relevant.windows(2).any(|pair| {
                let (left, right) = (pair[0].value, pair[1].value);
                left != right
                    && !left
                        .as_str()
                        .zip(right.as_str())
                        .is_some_and(|(a, b)| same_link_target(a, b))
            });
    if competing {
        OverrideCoverage::Competing
    } else {
        OverrideCoverage::Fixed
    }
}

/// Competing effective replacements require the authored declaration even
/// when both installs happen to select exactly the same pin.
pub(super) fn competing_override(
    rules: &manifest::Overrides<'_>,
    name: &str,
    parent: &str,
    version: &str,
) -> bool {
    override_coverage(rules.relevant(name, parent, version)) == OverrideCoverage::Competing
}

#[cfg(test)]
mod coverage_contracts {
    use super::*;
    use crate::WorkspaceConfig;
    use serde_json::json;

    #[test]
    fn override_coverage_distinguishes_fixed_and_declaration_dependent_choices() {
        let config = WorkspaceConfig::default();
        for (rules, expected) in [
            (json!({}), OverrideCoverage::Conditional),
            (
                json!({"leaf@^1":"1.0.0","leaf@^2":"2.0.0"}),
                OverrideCoverage::Conditional,
            ),
            (json!({"leaf":"2.0.0"}), OverrideCoverage::Fixed),
            (json!({"leaf:prod":"2.0.0"}), OverrideCoverage::Conditional),
            (
                json!({"leaf":"2.0.0","leaf:prod":"2.0.0"}),
                OverrideCoverage::Competing,
            ),
            (
                json!({"consumer>leaf":"2.0.0","leaf:peer":"2.0.0"}),
                OverrideCoverage::Fixed,
            ),
            (
                json!({"leaf":"2.0.0","leaf@^1":"2.0.0"}),
                OverrideCoverage::Fixed,
            ),
            (
                json!({"leaf":"2.0.0","leaf@^1":"3.0.0"}),
                OverrideCoverage::Competing,
            ),
            (
                json!({"consumer>leaf":"2.0.0","consumer@^1>leaf":"3.0.0"}),
                OverrideCoverage::Fixed,
            ),
            (
                json!({"consumer>leaf":"2.0.0","leaf@^1":"3.0.0"}),
                OverrideCoverage::Fixed,
            ),
            (
                json!({"leaf":"link:./lib","leaf@^1":"link:lib"}),
                OverrideCoverage::Fixed,
            ),
            (
                json!({"leaf":"link:./lib","leaf@^1":"link:./other"}),
                OverrideCoverage::Competing,
            ),
        ] {
            let doc = json!({"overrides":rules});
            let overrides = manifest::Overrides::new(&doc, &config);
            assert!(
                override_coverage(overrides.relevant("leaf", "consumer", "1.2.0")) == expected,
                "{doc}"
            );
        }
    }
}
