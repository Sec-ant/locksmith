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
        manifest, pin, workspace_links,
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
            self.changed_peer_declarations(pkg, [old_pkg, new_pkg], &rules, &overridden)?;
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
        &self,
        pkg: &str,
        [old_pkg, new_pkg]: [&'a Value; 2],
        rules: &[config::ExtensionFields<'_>; 2],
        overridden: &BTreeSet<&str>,
    ) -> Result<BTreeSet<&'a str>, LockfileError> {
        // pnpm can add an optional @types peer as part of the same rule
        // change. Only accept the generated declaration, in either direction.
        let packages = [old_pkg, new_pkg];
        let mut generated = BTreeSet::new();
        for (side, package) in packages.into_iter().enumerate() {
            if self.docs[side]["settings"]["addMissingPeerTypes"] != true {
                continue;
            }
            let other = packages[1 - side];
            for &name in rules[side][2].keys() {
                if other["peerDependencies"].get(name).is_none()
                    && package["peerDependencies"].get(name).is_some()
                    && let Some(types) = manifest::types_peer_name(name)
                    && other["peerDependencies"].get(&types).is_none()
                    && other["peerDependenciesMeta"].get(&types).is_none()
                    && package["peerDependencies"][&types] == "*"
                    && package["peerDependenciesMeta"][&types]
                        == serde_json::json!({"optional":true})
                {
                    generated.insert(types);
                }
            }
        }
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
                    if !allowed(n) && !generated.contains(n) {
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
        let (parent_name, version) = pin::manifest_identity(pkg, new_pkg)
            .ok_or_else(|| missing(&["packages", pkg], "expected a package identity"))?;
        let parent = serde_json::json!({"name":parent_name,"version":version});
        let verified_manifest = self.publications[1].publication_key(next).is_some();
        let registry = self.registry.filter(|r| {
            verified_manifest
                && (r.hook_processed
                    || !self.config.resolution.has_pnpmfile()
                        && base.get("pnpmfileChecksum").is_none())
        });
        let has_publication = registry.is_some_and(|r| r.releases.contains_key(pkg));
        for name in changed {
            let extension = self.config.ordinary_extension(rules, name);
            let required = extension.is_some_and(|field| !field.optional);
            let declaration = extension
                .map(|field| {
                    field
                        .value
                        .as_str()
                        .map(|spec| (field.authored_group, spec))
                        .ok_or_else(|| {
                            missing(
                                &["packageExtensions", pkg, name],
                                "expected a dependency specifier",
                            )
                        })
                })
                .transpose()?;
            let old_edge = dependency(previous, name);
            let installed_edge = dependency(installed, name);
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
            let relevant = self.overrides.relevant(name, parent_name, version);
            let may_retain_link = group_changed
                && has_publication
                && old == next
                && relevant
                    .iter()
                    .any(|rule| rule.value.as_str().is_some_and(|v| v.starts_with("link:")));
            let coverage = override_coverage(relevant);
            if group_changed
                && declaration.is_none()
                && !has_publication
                && resolve::published::retains_omission(
                    [base, donor],
                    [&self.baseline_overrides, &self.overrides],
                    [old, next],
                    (parent_name, version),
                    name,
                )
            {
                continue;
            }
            if may_retain_link
                && let Some(("dependencies", reference)) = old_edge
                && self.retains_registry_peer_over_link(next, name, reference)
            {
                continue;
            }
            let needs_declaration = group_changed
                || (declaration.is_none()
                    && coverage != OverrideCoverage::Fixed
                    && old_edge.is_some()
                    && (coverage == OverrideCoverage::Competing
                        || (overridden.contains(name)
                            && (has_publication
                                || (old_edge != installed_edge
                                    && registry.is_some_and(|r| !r.manifest_unavailable(pkg)))))));
            let ordinary = !peer_names.contains(name);
            let known = declaration
                .map(|(group, spec)| (spec, Some(group)))
                .or((coverage == OverrideCoverage::Fixed).then_some(("*", None)));
            let (mut constraint, mut published_role) = if needs_declaration {
                PublicationRole::verified_for_instance(
                    &mut self.publications[1],
                    (self.registry, self.config, &self.overrides),
                    (base["packages"].get(pkg), new_pkg),
                    [
                        next,
                        name,
                        "original dependency declaration is needed to verify the override",
                    ],
                    installed_edge.map(|(_, reference)| reference),
                    &mut self.peers,
                )
                .map(|(spec, role, _)| (spec, role))?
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
                catalog::snapshot_selector_matches(doc, config, name, spec, pin, self.file_roots)
            };
            let can_retain = |spec: &str| {
                !peer_names.contains(name)
                    && old_edge.is_some_and(|(_, old_pin)| fits(spec, old_pin, base, self.config))
            };
            let checkable = |spec: &str, role: PublicationRole| {
                spec.starts_with("link:")
                    || role.ordinary(ordinary)
                        && (spec.starts_with("file:")
                            || catalog::is_tarball_url(spec)
                            || checkable_registry_selector(self.config, spec))
            };
            let mut check_pin = old_edge.is_none()
                || coverage == OverrideCoverage::Fixed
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
                        || pin::recorded_alias(name, spec, old_pin, before.configuration())
                };
                if let Some((group, spec)) = before
                    .configuration()
                    .ordinary_extension(previous_rules, name)
                    .and_then(|field| {
                        field
                            .value
                            .as_str()
                            .map(|spec| (field.authored_group, spec))
                    })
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
                        && checkable(spec, published_role)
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
            let verify_publication = !needs_declaration
                && declaration.is_some()
                && coverage != OverrideCoverage::Fixed
                && (has_publication
                    || needs_publication
                    || coverage == OverrideCoverage::Competing);
            let reason =
                "package declaration is needed to verify a pin outside the extension constraint";
            if verify_publication {
                let (verified_constraint, verified_role, overridden) =
                    PublicationRole::verified_for_instance(
                        &mut self.publications[1],
                        (self.registry, self.config, &self.overrides),
                        (base["packages"].get(pkg), new_pkg),
                        [next, name, reason],
                        installed_edge.map(|(_, reference)| reference),
                        &mut self.peers,
                    )?;
                (constraint, published_role) = (verified_constraint, verified_role);
                if let Some(spec) = constraint.as_deref() {
                    check_pin = overridden || !can_retain(spec);
                }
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
                && published_role.ordinary(ordinary)
                && let (Some(spec), Some((group, installed_pin))) =
                    (constraint.as_deref(), installed_edge)
                && let Some((target, _)) = resolve::published::registry_tag(self.config, name, spec)
            {
                if !pin::version_from_pin(name, target, pin::package_key(installed_pin))
                    .is_some_and(|v| self.config.valid_version(v))
                {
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
                if has_publication
                    && self.publications[0].retains_tag(
                        (
                            self.registry,
                            self.baseline_overrides.configuration(),
                            &self.baseline_overrides,
                        ),
                        self.config,
                        (&base["packages"][pkg], new_pkg),
                        resolve::published::TagHistory {
                            path: [old, name, group, spec],
                            edges: [old_edge, installed_edge],
                        },
                        || {
                            self.peers
                                .binding_context(0, old, &std::collections::BTreeMap::new())
                        },
                    )
                {
                    continue;
                }
                constraint = resolve::published::selected_tag(
                    self.registry,
                    self.config,
                    &["snapshots", next, name],
                    name,
                    spec,
                )?
                .map(Into::into);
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
                let required_missing =
                    installed_edge.is_none() && !published_role.permits_omission(|| !required);
                let wrong_pin = check_pin
                    && checkable(spec, published_role)
                    && installed_edge.is_some_and(|(_, pin)| !fits(spec, pin, donor, self.config));
                if required_missing || wrong_pin {
                    if old_edge.is_none()
                        && verified_manifest
                        && declaration.is_some_and(|(_, d)| d != spec)
                        && required
                        && new_pkg["peerDependencies"].get(name).is_none()
                        && let Some(pin) =
                            self.peers
                                .exact_override(&[old, next], self.config, name, spec)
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
                        let group = published_role.group().unwrap_or("dependencies");
                        installed_edge = Some((group, recovered.as_str()));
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
            // An npm alias is stored under the declaration name in the edge and
            // under its provider's package name in the peer-qualified snapshot.
            if published_role == PublicationRole::ExternalPeer
                && new_edge == installed_edge
                && let (Some((_, prior)), Some((_, installed))) = (old_edge, new_edge)
            {
                let (provider, _) = crate::peer::canonical_binding(name, installed);
                if provider != name
                    && crate::peer::canonical_binding(name, prior).0 == provider
                    && let Some(before @ Binding::Bound(_)) =
                        self.interface(0, old)?.remove(provider)
                    && let Some(after @ Binding::Bound(_)) =
                        self.interface(1, next)?.remove(provider)
                    && before != after
                {
                    edit.declared.insert(provider.into(), (before, after));
                }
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

    // A registry peer can replace its ordinary local fallback. Retain it when
    // both sources verify the same link and peer. Each direct importer must
    // supply that release or leave the peer available for automatic installation.
    fn retains_registry_peer_over_link(&mut self, key: &str, name: &str, reference: &str) -> bool {
        use resolve::published::{ExposedDependency, KnownDependencyRole};
        let [base, donor] = self.docs;
        let rules = [&self.baseline_overrides, &self.overrides];
        let parent = pin::package_key(key);
        if !self.config.valid_version(reference)
            || self.registry.is_none_or(|registry| registry.hook_processed)
            || base["settings"]["autoInstallPeers"] != donor["settings"]["autoInstallPeers"]
            || base["packages"][parent] != donor["packages"][parent]
            || base["snapshots"][key] != donor["snapshots"][key]
            || self.docs.into_iter().zip(rules).any(|(doc, rules)| {
                let config = rules.configuration();
                doc["settings"]["autoInstallPeers"] != config.resolution.lock.auto_install_peers
                    || config.resolution.has_pnpmfile()
                    || doc.get("pnpmfileChecksum").is_some()
            })
        {
            return false;
        }
        // A plain registry release has its own snapshot and distribution
        // integrity. A similarly named file or tarball cannot witness it.
        let child = format!("{name}@{reference}");
        let resolution = &donor["packages"][&child]["resolution"];
        if base["snapshots"].get(&child).is_none()
            || base["snapshots"][&child] != donor["snapshots"][&child]
            || base["packages"][&child] != donor["packages"][&child]
            || !resolution
                .as_object()
                .is_some_and(|fields| fields.len() == 1)
            || !catalog::content_digest(resolution)
        {
            return false;
        }
        let [old, next] = [0, 1].map(|side| {
            let rules = rules[side];
            let doc = self.docs[side];
            let config = rules.configuration();
            let automatic = config.resolution.lock.auto_install_peers;
            let declaration = self.publications[side]
                .dependency(
                    (self.registry, config, rules),
                    &doc["packages"][parent],
                    key,
                    name,
                    "publication is needed to retain the installed peer over its local fallback",
                )
                .ok()?;
            declaration
                .check_peer_metadata(None, &doc["packages"][parent], key, name)
                .ok()?;
            let KnownDependencyRole::Present(ExposedDependency::Ordinary {
                group: "dependencies",
                specifier,
                peer_metadata: Some((range, false)),
            }) = declaration.role
            else {
                return None;
            };
            (declaration.peer_metadata_authoritative
                && specifier.starts_with("link:")
                && config.version_matches(&range, Some(reference))
                && resolve::published::verified_peer_binding(key, name, Some(reference), || {
                    self.peers.publication_bindings(
                        side,
                        key,
                        name,
                        config.resolution.workspace_root_peers,
                    )
                })
                .is_ok_and(|bound| bound)
                && self.peers.importers_admit_registry_peer(
                    side,
                    key,
                    name,
                    reference,
                    automatic,
                    config.resolution.workspace_root_peers,
                ))
            .then_some(specifier)
        });
        old.zip(next)
            .is_some_and(|(a, b)| workspace_links::same_link_target(&a, &b))
    }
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
                        .is_some_and(|(a, b)| workspace_links::same_link_target(a, b))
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
