//! Accept an installed assignment at a parent shared by both selected graphs.
mod adopted_root;
mod concrete_peer;
mod coupled;
mod independent;
pub(crate) use coupled::installed_component;
mod installed_versions;
pub(crate) mod projected_reader;
pub(crate) mod reader_children;
mod root_cycle;
pub(crate) use adopted_root::adopt_shared_roots;
pub(crate) use concrete_peer::{direct_witness, keep_recorded_keys};
pub(crate) use independent::InstalledChildren;
pub(crate) use installed_versions::apply as apply_installed_versions;
pub(crate) use root_cycle::RootCycle;

use super::{Contexts, instance, local_peer_names, registry_instance};
use crate::{
    Lockfile, Value, WorkspaceConfig,
    model::{graph, manifest::Overrides, patch, pin},
    peer,
    resolve::platform,
};
use std::{
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet},
};

pub(in crate::resolve) fn same_artifact([a, b]: [&Value; 2], left: &str, right: &str) -> bool {
    let release = pin::package_key(left);
    release == pin::package_key(right)
        && patch::hash_in_key(left) == patch::hash_in_key(right)
        && a["packages"][release]["resolution"]["integrity"].is_string()
        && graph::same_package(&a["packages"][release], &b["packages"][release])
}

/// The assembled graph must retire the displaced peers and each owning
/// workspace must admit the chosen group's additional Node requirements.
pub(crate) struct InstalledAssignment<'a> {
    /// The displaced and chosen concrete instances under each declared alias.
    pub(crate) retired: BTreeMap<&'a str, (&'a str, &'a str)>,
    pub(crate) corrected: Vec<(&'a str, &'a str)>,
    pub(crate) node_ranges: BTreeSet<String>,
}

/// A retained group is a witness for adopted paths only when every owning
/// importer still pins the complete baseline group and the replaced peer
/// has no independent user in the assembled graph.
pub(crate) fn retained_scope(
    [base, result]: [&Lockfile; 2],
    parent: &str,
    bindings: &[(String, String, String)],
) -> bool {
    let [before, after] = [base, result].map(|lock| lock.project().expect("project lock"));
    if bindings
        .iter()
        .any(|(_, displaced, _)| after["snapshots"].get(displaced).is_some())
        || !crate::resolve::locked_subtree::immutable_subtree(
            base,
            result,
            parent,
            &mut Default::default(),
        )
    {
        return false;
    }
    let (name, _) = pin::package_parts(pin::package_key(parent)).expect("verified named parent");
    let mut pins = vec![(name, parent)];
    pins.extend(
        bindings
            .iter()
            .map(|(alias, _, chosen)| (alias.as_str(), chosen.as_str())),
    );
    let wire = result.peer_selections(crate::DocumentKind::Project);
    let owners = graph::ReverseOwners::with_selections(after, wire);
    let mut seen = BTreeSet::new();
    let mut pending = vec![parent];
    let mut witnessed = false;
    while let Some(key) = pending.pop() {
        if !seen.insert(key) {
            continue;
        }
        for id in owners.importers_of(key) {
            witnessed = true;
            if !pins.iter().all(|&(alias, pinned)| {
                crate::model::schema::DEPENDENCY_GROUPS
                    .into_iter()
                    .any(|group| {
                        let entry = &after["importers"][id][group][alias];
                        entry["version"].as_str().is_some_and(|raw| {
                            entry == &before["importers"][id][group][alias]
                                && instance(after, alias, raw) == Some(pinned)
                        })
                    })
            }) {
                return false;
            }
        }
        for ancestor in owners.parents_of(key) {
            let body = &after["snapshots"][ancestor];
            let edges = graph::dep_edges(body)
                .filter_map(|(_, alias, v)| Some((alias.as_str(), v.as_str()?)));
            let below = wire
                .and_then(|t| t.get(ancestor))
                .into_iter()
                .flatten()
                .filter_map(|(alias, binding)| binding.below().map(|raw| (alias.as_str(), raw)));
            for (alias, raw) in edges.chain(below) {
                if pins.iter().any(|&(name, pinned)| {
                    (alias == name || peer::canonical_binding(alias, raw).0 == name)
                        && instance(after, alias, raw) != Some(pinned)
                }) {
                    return false;
                }
            }
            pending.push(ancestor);
        }
    }
    witnessed
}

pub(crate) fn installed_assignment<'a>(
    locks: [&'a Lockfile; 2],
    parent: &str,
    chosen: &Value,
    mut independently_selected: impl FnMut(&str) -> bool,
    direct_witness: impl Fn(&str, &str) -> bool,
    config: &WorkspaceConfig,
    excluded: [&BTreeSet<String>; 2],
) -> Option<InstalledAssignment<'a>> {
    if excluded.iter().any(|s| s.contains(parent)) {
        return None;
    }
    let mut contexts = Contexts::new(locks);
    let [base, donor] = contexts.docs;
    let release = pin::package_key(parent);
    if !same_artifact([base, donor], parent, parent) {
        return None;
    }
    let old_body = &base["snapshots"][parent];
    let current = &donor["snapshots"][parent];
    let mut retired = BTreeMap::new();
    let mut locals = BTreeSet::new();
    for (group, name, raw) in graph::dep_edges(old_body) {
        if raw == &chosen[group][name] || contexts.ordinary_edge(0, parent, name) {
            continue;
        }
        let a = instance(base, name, raw.as_str()?)?;
        let b = instance(donor, name, chosen[group][name].as_str()?)?;
        if !independently_selected(b) || !same_artifact([base, donor], a, b) {
            return None;
        }
        locals.extend(changed_providers(&mut contexts, parent, a, b, config)?);
        retired.insert(name.as_str(), (a, b));
    }
    let mut corrected = Vec::new();
    let mut node_ranges = BTreeSet::new();
    let providers = OnceCell::new();
    let (parent_name, version) = pin::package_parts(release)?;
    let before = Overrides::new(base, config);
    let after = Overrides::new(donor, config);
    graph::matching_snapshot_edges(old_body, chosen, |group, name, old, installed| {
        let a = instance(base, name, old);
        if old == installed {
            // Edits back to the previous pin are already owned by the
            // baseline closure and may have no entry in the donor.
            return current[group][name] != installed || a == instance(donor, name, installed);
        }
        let Some((a, b)) = a.zip(instance(donor, name, installed)) else {
            return false;
        };
        if current[group][name] != installed
            || excluded[0].contains(a)
            || excluded[1].contains(b)
            || !before.same_applicable_rules(&after, name, parent_name, version)
            || !platform::accepts_with((base, a), (donor, b), |needed| {
                if retired.is_empty() {
                    return false;
                }
                node_ranges.extend(needed.iter().copied().map(str::to_owned));
                true
            })
        {
            return false;
        }
        if !contexts.ordinary_edge(0, parent, name) {
            return retired.get(name) == Some(&(a, b));
        }
        let Some(((an, _), (bn, _))) =
            registry_instance(base, a, config).zip(registry_instance(donor, b, config))
        else {
            return false;
        };
        if an != bn {
            return false;
        }
        if !retired.is_empty() {
            return (pin::package_key(a) == pin::package_key(b) || locals.contains(name))
                && contexts.compatible(0, a, b, config, Some(parent));
        }
        // With no external peer choice to reconcile, retain the installed
        // release only if the previous pin would narrow its platforms.
        let peers = providers.get_or_init(|| {
            let mut peers = local_peer_names(base, old_body);
            peers.extend(local_peer_names(donor, current));
            peers
        });
        !peers.contains(name)
            && !peers.contains(an)
            && ([(base, a), (donor, b)].into_iter().all(|(doc, key)| {
                key == pin::package_key(key)
                    && graph::peer_names(doc, &doc["packages"][key], &doc["snapshots"][key])
                        .is_empty()
            }) && !platform::accepts((donor, b), (base, a))
                || concrete_peer::corrected(locks, [a, b], config).is_some_and(|new_name| {
                    if !direct_witness(name, b) {
                        return false;
                    }
                    corrected.push((a, new_name));
                    true
                }))
    })
    .then_some(InstalledAssignment {
        retired,
        corrected,
        node_ranges,
    })
}

/// Verify each changed binding against the parent's ordinary provider in
/// both inputs and return the local names that must move together.
fn changed_providers(
    contexts: &mut Contexts<'_>,
    parent: &str,
    a: &str,
    b: &str,
    config: &WorkspaceConfig,
) -> Option<BTreeSet<String>> {
    let mut locals = BTreeSet::new();
    if contexts.compatible(0, a, b, config, Some(parent)) {
        let from = contexts.bindings(0, a)?;
        let to = contexts.bindings(1, b)?;
        locals.extend(
            from.iter()
                .filter(|(name, pin)| to.get(*name) != Some(*pin))
                .map(|(name, _)| name.clone()),
        );
    } else {
        // A readable key may shorten a cycle while recording the locally
        // changed provider in full. Verify both source scopes, including
        // each direct peer edge hidden by the shortened token.
        let [previous, installed] = [peer::explicit_bindings(a)?, peer::explicit_bindings(b)?];
        if previous.keys().ne(installed.keys()) {
            return None;
        }
        let mut scopes = [BTreeMap::new(), BTreeMap::new()];
        for (name, old_pin) in previous {
            let new_pin = installed[name];
            if old_pin == new_pin {
                continue;
            }
            for (side, token) in [old_pin, new_pin].into_iter().enumerate() {
                let doc = contexts.docs[side];
                let (_, raw) = graph::dependency(&doc["snapshots"][parent], name)?;
                if !contexts.ordinary_edge(side, parent, name)
                    || peer::canonical_binding(name, raw) != (name, token)
                {
                    return None;
                }
                scopes[side].insert(name.to_owned(), raw.to_owned());
            }
            locals.insert(name.to_owned());
        }
        if !contexts.merger.witnesses_scope(0, (1, b), a, &scopes[0])
            || !contexts.merger.witnesses_scope(1, (0, a), b, &scopes[1])
        {
            return None;
        }
    }
    Some(locals)
}

/// A direct peer may be supplied from outside the shared parent while its
/// ordinary children consume that same provider. In that case combining the
/// two assignments independently can be impossible. The checked installation
/// witnesses the complete scope when every changed ordinary child agrees with
/// the parent's concrete peer on both sides.
pub(crate) fn witnessed_installed_scope(
    locks: [&Lockfile; 2],
    key: &str,
    previous: &Value,
    chosen: &Value,
    configs: [&WorkspaceConfig; 2],
) -> bool {
    installed_scope(locks, key, previous, chosen, configs).is_some_and(|scope| scope.complete())
}

pub(crate) fn unbound_assignment(
    locks: [&Lockfile; 2],
    key: &str,
    previous: &Value,
    chosen: &Value,
    configs: [&WorkspaceConfig; 2],
) -> Option<super::unbound::Assignment> {
    if previous.get("transitivePeerDependencies").is_none()
        && chosen.get("transitivePeerDependencies").is_none()
    {
        return None;
    }
    installed_scope(locks, key, previous, chosen, configs).filter(|scope| scope.local())
}

fn installed_scope(
    locks: [&Lockfile; 2],
    key: &str,
    previous: &Value,
    chosen: &Value,
    [old_config, config]: [&WorkspaceConfig; 2],
) -> Option<super::unbound::Assignment> {
    let mut contexts = Contexts::new(locks);
    let [base, donor] = contexts.docs;
    let release = pin::package_key(key);
    let before = &base["snapshots"][key];
    let installed = &donor["snapshots"][key];
    if previous != before
        || !locks[0].same_project_peers(locks[1], key)
        || !same_artifact([base, donor], key, key)
        || !crate::model::config::ResolutionCompatibility::for_documents(
            old_config, config, base, donor,
        )
        .unchanged(release)
    {
        return None;
    }
    let (parent, version) = pin::package_parts(release)?;
    let old_rules = Overrides::new(base, old_config);
    let new_rules = Overrides::new(donor, config);
    let mut external = BTreeMap::new();
    for (group, name, raw) in graph::dep_edges(before) {
        let selected = &chosen[group][name];
        if selected == raw || contexts.ordinary_edge(0, key, name) {
            continue;
        }
        let (a, b) = raw
            .as_str()
            .zip(selected.as_str())
            .and_then(|(a, b)| instance(base, name, a).zip(instance(donor, name, b)))?;
        if installed[group][name] != *selected
            || contexts.ordinary_edge(1, key, name)
            || !same_artifact([base, donor], a, b)
            || !old_rules.same_applicable_rules(&new_rules, name, parent, version)
            || ![(0, a), (1, b)].into_iter().all(|(side, provider)| {
                has_direct_provider(&mut contexts, side, key, name, provider)
            })
        {
            return None;
        }
        external.insert(name.as_str(), [a, b]);
    }
    // Snapshot metadata propagates an unbound optional peer from a child.
    // Admit exactly the new declarations explained by the installed releases
    // below, while comparing all other fields and edge groups as usual.
    let old_names = graph::transitive(before).collect::<BTreeSet<_>>();
    let new_names = graph::transitive(chosen).collect::<BTreeSet<_>>();
    let added: BTreeSet<_> = new_names.difference(&old_names).copied().collect();
    if added.iter().any(|name| {
        graph::dependency(chosen, name).is_some()
            || graph::declares_peer(donor, &donor["packages"][release], name)
    }) {
        return None;
    }
    let compare =
        if before.get("transitivePeerDependencies") == chosen.get("transitivePeerDependencies") {
            std::borrow::Cow::Borrowed(before)
        } else if !added.is_empty() && old_names.is_subset(&new_names) {
            let mut body = before.clone();
            body["transitivePeerDependencies"] = chosen["transitivePeerDependencies"].clone();
            std::borrow::Cow::Owned(body)
        } else {
            return None;
        };
    let mut explained = BTreeSet::new();
    let mut versions = BTreeSet::new();
    let mut has_consumer = false;
    let mut changes = super::unbound::ReleaseChanges::default();
    let complete = graph::matching_snapshot_edges(&compare, chosen, |group, name, old, new| {
        if old == new {
            return installed[group][name] != new
                || instance(base, name, old) == instance(donor, name, new);
        }
        if external.contains_key(name) {
            return true;
        }

        let Some((a, b)) = instance(base, name, old).zip(instance(donor, name, new)) else {
            return false;
        };
        if installed[group][name] != new
            || !contexts.ordinary_edge(0, key, name)
            || !contexts.ordinary_edge(1, key, name)
            || !old_rules.same_applicable_rules(&new_rules, name, parent, version)
            || !registry_instance(base, a, config)
                .zip(registry_instance(donor, b, config))
                .is_some_and(|((a, _), (b, _))| a == b)
            || patch::hash_in_key(a) != patch::hash_in_key(b)
        {
            return false;
        }
        let old_metadata = &base["packages"][pin::package_key(a)];
        let installed_metadata = &donor["packages"][pin::package_key(b)];
        if !external.is_empty()
            && ["peerDependencies", "peerDependenciesMeta"]
                .into_iter()
                .all(|f| old_metadata.get(f) == installed_metadata.get(f))
            && external.iter().any(|(peer, providers)| {
                [(0, a), (1, b)]
                    .into_iter()
                    .zip(providers)
                    .all(|((side, child), provider)| {
                        has_direct_provider(&mut contexts, side, child, peer, provider)
                    })
            })
        {
            has_consumer = true;
            return true;
        }
        if external.is_empty()
            && installed_versions::witnessed(locks, key, name, a, b, [old_config, config])
        {
            versions.insert((a.to_owned(), b.to_owned()));
            has_consumer = true;
            return true;
        }
        let Some((unbound, improved)) = replacement_peers(&mut contexts, a, b, config) else {
            return false;
        };
        has_consumer = true;
        explained.extend(unbound);
        changes.record(key, group, name, a, b, improved);
        true
    });
    (complete && has_consumer && explained.iter().map(String::as_str).eq(added)).then_some(
        super::unbound::Assignment::new(explained, changes, external.is_empty(), versions),
    )
}

/// The previous release rejects a concrete provider already chosen in both
/// graphs. Its installed replacement accepts that very provider; any extra
/// peer names must be declared optional and absent from the installed edges.
fn replacement_peers(
    contexts: &mut Contexts<'_>,
    old: &str,
    new: &str,
    config: &WorkspaceConfig,
) -> Option<(BTreeSet<String>, bool)> {
    let [base, donor] = contexts.docs;
    let [before, after] =
        [(base, old), (donor, new)].map(|(doc, k)| &doc["packages"][pin::package_key(k)]);
    let [old_peers, new_peers] = [before, after].map(|p| graph::section(p, "peerDependencies"));
    let (old_peers, new_peers) = old_peers.zip(new_peers)?;
    let bindings = contexts.bindings(0, old)?;
    if bindings != contexts.bindings(1, new)? || !platform::accepts((base, old), (donor, new)) {
        return None;
    }
    if base["snapshots"][old].get("transitivePeerDependencies")
        != donor["snapshots"][new].get("transitivePeerDependencies")
    {
        return None;
    }
    let mode = peer::range::PeerVersionMatching::for_pnpm(config.pnpm_version.as_ref());
    let mut improved = false;
    let mut unresolved = false;
    for (name, declared) in old_peers {
        let installed = new_peers.get(name)?;
        if before["peerDependenciesMeta"].get(name) != after["peerDependenciesMeta"].get(name) {
            return None;
        }
        let Some(bound) = bindings.get(name) else {
            if declared == installed && before["peerDependenciesMeta"][name]["optional"] == true {
                continue;
            }
            return None;
        };
        let provider = instance(base, name, bound)?;
        if instance(donor, name, bound) != Some(provider)
            || !same_artifact([base, donor], provider, provider)
            || !graph::same_snapshot(&base["snapshots"][provider], &donor["snapshots"][provider])
            || contexts
                .merger
                .selected_peers(0, provider)
                .and_then(|p| p.bindings)
                != contexts
                    .merger
                    .selected_peers(1, provider)
                    .and_then(|p| p.bindings)
            || !has_direct_provider(contexts, 0, old, name, provider)
            || !has_direct_provider(contexts, 1, new, name, provider)
        {
            return None;
        }
        let version = pin::package_parts(pin::package_key(provider))?
            .1
            .parse()
            .ok()?;
        let previous = peer::range::PeerRange::new(declared.as_str()?, mode);
        let new_range = installed.as_str()?;
        let selected = peer::range::PeerRange::new(new_range, mode);
        if declared == installed {
            if !selected.accepts(&version) {
                return None;
            }
            continue;
        }
        let rejects = |range: &peer::range::PeerRange| {
            matches!(
                range.check(&version),
                Some((
                    peer::range::PeerStatus::OutOfRange,
                    peer::range::Disposition::Rejected,
                    None
                ))
            ) && !range.accepts(&version)
        };
        if !rejects(&previous) {
            return None;
        }
        if selected.accepts(&version) {
            improved = true;
        } else if rejects(&selected)
            && declared.as_str()?.split("||").all(|arm| {
                new_range
                    .split("||")
                    .any(|retained| retained.trim() == arm.trim())
            })
        {
            // A still-unmet context cannot authorize an update. The final
            // graph must also select this exact transition for an instance
            // whose existing provider actually became admissible.
            unresolved = true;
        } else {
            return None;
        }
    }
    if !improved && !unresolved {
        return None;
    }
    let mut added = BTreeSet::new();
    for name in new_peers.keys().filter(|n| !old_peers.contains_key(*n)) {
        if before["peerDependenciesMeta"].get(name).is_some()
            || after["peerDependenciesMeta"][name]["optional"] != true
            || bindings.contains_key(name)
            || graph::dependency(&donor["snapshots"][new], name).is_some()
        {
            return None;
        }
        added.insert(name.clone());
    }
    Some((added, improved && !unresolved))
}

fn has_direct_provider(
    contexts: &mut Contexts<'_>,
    side: usize,
    consumer: &str,
    name: &str,
    expected: &str,
) -> bool {
    if contexts.ordinary_edge(side, consumer, name) {
        return false;
    }
    let doc = contexts.docs[side];
    let Some((_, reference)) = graph::dependency(&doc["snapshots"][consumer], name) else {
        return false;
    };
    instance(doc, name, reference) == Some(expected)
        && contexts
            .merger
            .binding_context(side, consumer, &BTreeMap::new())
            .and_then(|bindings| bindings.get(name).and_then(|p| instance(doc, name, p)))
            == Some(expected)
}
