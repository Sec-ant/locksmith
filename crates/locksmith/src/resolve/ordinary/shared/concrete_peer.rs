//! An installed ordinary child can correct the concrete provider named by the
//! old instance without changing the independent siblings of the shared parent.
use super::{instance, same_artifact};
use crate::{
    Lockfile, Value, WorkspaceConfig,
    model::{config::ResolutionCompatibility, graph, manifest::Overrides, patch, pin, schema},
    peer::{
        self,
        range::{PeerRange, PeerVersionMatching},
    },
    resolve::{locked_subtree, platform},
};
use std::collections::{BTreeMap, HashSet};

pub(super) fn corrected<'a>(
    locks: [&'a Lockfile; 2],
    [old, new]: [&str; 2],
    config: &WorkspaceConfig,
) -> Option<&'a str> {
    let docs = locks.map(|l| l.project().expect("checked project"));
    // v13 records roles in the wire table. An expanded key alone cannot
    // contradict the source in that format.
    if schema::is_v13(docs[1])
        || pin::package_key(old) == pin::package_key(new)
        || patch::hash_in_key(old) != patch::hash_in_key(new)
    {
        return None;
    }
    let expected = peer::explicit_bindings(old)?;
    if expected.is_empty() || peer::explicit_bindings(new).as_ref() != Some(&expected) {
        return None;
    }
    let [before, after] = [old, new].map(pin::package_key);
    let packages = [&docs[0]["packages"][before], &docs[1]["packages"][after]];
    if packages[0]["peerDependencies"] != packages[1]["peerDependencies"]
        || packages[0]["peerDependenciesMeta"] != packages[1]["peerDependenciesMeta"]
    {
        return None;
    }
    let bodies = [&docs[0]["snapshots"][old], &docs[1]["snapshots"][new]];
    let mut actual = BTreeMap::new();
    let mode = PeerVersionMatching::for_pnpm(config.pnpm_version.as_ref());
    for (&name, &token) in &expected {
        let range = packages[1]["peerDependencies"][name].as_str()?;
        let [Some((a_group, a)), Some((b_group, b))] =
            bodies.map(|body| graph::dependency(body, name))
        else {
            return None;
        };
        if a_group != b_group || peer::canonical_binding(name, b) != (name, token) {
            return None;
        }
        let [Some(left), Some(right)] =
            [(docs[0], a), (docs[1], b)].map(|(doc, raw)| instance(doc, name, raw))
        else {
            return None;
        };
        let (provider, version) = pin::package_parts(pin::package_key(right))?;
        if provider != name
            || !same_artifact(docs, left, right)
            || !version
                .parse()
                .is_ok_and(|v| PeerRange::new(range, mode).accepts(&v))
        {
            return None;
        }
        let old_ref = peer::canonical_binding(name, a).1;
        actual.insert(name, old_ref);
        if old_ref != token
            && (packages[0]["peerDependenciesMeta"][name]["optional"] != true
                || peer::token_matches(name, a, name, token)
                || !local_providers(docs, [old, new], [left, right], mode))
        {
            return None;
        }
    }
    if actual == expected {
        return None;
    }
    if graph::direct_peer_names(docs[1], packages[1], bodies[1]).any(|name| {
        !expected.contains_key(name)
            && (packages[1]["peerDependenciesMeta"][name]["optional"] != true
                || bodies
                    .iter()
                    .any(|body| graph::dependency(body, name).is_some()))
    }) {
        return None;
    }
    // Both the installed release and the old release's corrected identity
    // must exist independently of the misleading historical spelling.
    let mut stable = HashSet::new();
    if !locked_subtree::immutable_subtree(locks[1], locks[0], new, &mut stable) {
        return None;
    }
    let donor = graph::section(docs[1], "snapshots").expect("installed snapshots");
    if donor.contains_key(old) {
        return None;
    }
    let mut candidates = donor.iter().filter(|(k, body)| {
        pin::package_key(k) == before
            && peer::explicit_bindings(k).as_ref() == Some(&actual)
            && same_artifact(docs, old, k)
            && graph::same_snapshot(bodies[0], body)
    });
    let (corrected, _) = candidates.next()?;
    if candidates.next().is_some() {
        return None;
    }
    let mut checked = HashSet::new();
    let complete = graph::dep_edges(bodies[0]).all(|(_, alias, v)| {
        v.as_str()
            .and_then(|raw| {
                instance(docs[0], alias, raw).filter(|&k| instance(docs[1], alias, raw) == Some(k))
            })
            .is_some_and(|k| locked_subtree::immutable_subtree(locks[0], locks[1], k, &mut checked))
    });
    complete.then_some(corrected.as_str())
}

// The nested peer follows a required local dependency of the ordinary child
// in each source. A different outer supplier cannot stand in for that edge.
fn local_providers(
    docs: [&Value; 2],
    children: [&str; 2],
    providers: [&str; 2],
    mode: PeerVersionMatching,
) -> bool {
    let [Some(a), Some(b)] = providers.map(peer::explicit_bindings) else {
        return false;
    };
    if a.is_empty() || a.keys().ne(b.keys()) {
        return false;
    }
    let mut changed = false;
    for (name, old) in a {
        let new = b[name];
        if old == new {
            continue;
        }
        let terminal = |side: usize, token: &str| {
            let doc = docs[side];
            let pkg = &doc["packages"][pin::package_key(providers[side])];
            let child = &doc["snapshots"][children[side]];
            let raw = child["dependencies"][name].as_str()?;
            let body = &doc["snapshots"][providers[side]];
            let declaration = pkg["peerDependencies"][name].as_str()?;
            if graph::declares_peer(
                doc,
                &doc["packages"][pin::package_key(children[side])],
                name,
            ) || graph::dependency(body, name).map(|(_, r)| r) != Some(raw)
                || peer::canonical_binding(name, raw) != (name, token)
                || !pin::package_key(token)
                    .parse()
                    .is_ok_and(|v| PeerRange::new(declaration, mode).accepts(&v))
            {
                return None;
            }
            instance(doc, name, raw)
        };
        let (Some(x), Some(y)) = (terminal(0, old), terminal(1, new)) else {
            return false;
        };
        if !platform::accepts((docs[0], x), (docs[1], y)) {
            return false;
        }
        changed = true;
    }
    changed && platform::accepts((docs[0], providers[0]), (docs[1], providers[1]))
}

pub(crate) fn direct_witness(
    [base, native]: [&Value; 2],
    parent: &str,
    (name, child): (&str, &str),
    final_importers: &serde_json::Map<String, Value>,
    removed: &HashSet<String>,
    [before, after]: [&WorkspaceConfig; 2],
) -> bool {
    let release = pin::package_key(parent);
    let (owner, version) = pin::package_parts(release).expect("verified assignment parent");
    if !ResolutionCompatibility::for_documents(before, after, base, native).unchanged(release)
        || !Overrides::new(base, before).same_applicable_rules(
            &Overrides::new(native, after),
            name,
            owner,
            version,
        )
    {
        return false;
    }
    let mut selected = false;
    let mut explicit = false;
    for (id, final_root) in final_importers.iter().chain(
        graph::section(base, "importers")
            .into_iter()
            .flatten()
            .filter(|(id, _)| !final_importers.contains_key(*id)),
    ) {
        if removed.contains(id) {
            continue;
        }
        let old = &base["importers"][id];
        let source = &native["importers"][id];
        for group in schema::DEPENDENCY_GROUPS {
            for (alias, entry) in graph::section(final_root, group).into_iter().flatten() {
                let raw = entry["version"].as_str().expect("selected importer pin");
                let target = instance(native, alias, raw);
                if target == Some(child)
                    && old[group].get(alias) == Some(entry)
                    && source[group].get(alias) == Some(entry)
                    && instance(base, alias, raw) == Some(child)
                {
                    explicit = true;
                }
                if target == Some(parent) {
                    if source[group].get(alias) != Some(entry) {
                        return false;
                    }
                    selected = true;
                }
            }
        }
    }
    explicit && selected
}

/// Keep the verified spelling of the old body's peer role for every user
/// of that old instance. Moving an ordinary pin to the matching source
/// record does not repoint it to the newer release.
pub(crate) fn keep_recorded_keys(
    output: &mut Value,
    native: &Value,
    corrections: &BTreeMap<String, String>,
    shared: &[crate::Conflict],
) -> bool {
    let parents: HashSet<_> = shared.iter().map(|c| c.path[1].as_str()).collect();
    if shared.iter().any(|c| {
        !graph::same_snapshot(
            &output["snapshots"][&c.path[1]],
            c.theirs.as_ref().expect("chosen snapshot"),
        )
    }) {
        return false;
    }
    let mut updates = Vec::new();
    for (old, corrected) in corrections {
        let target = &native["snapshots"][corrected];
        if !graph::same_snapshot(&output["snapshots"][old], target)
            || output["snapshots"]
                .get(corrected)
                .is_some_and(|b| !graph::same_snapshot(b, target))
        {
            return false;
        }
    }
    let mut witnessed = HashSet::new();
    for section in ["snapshots", "importers"] {
        for (owner, body) in graph::section(output, section).into_iter().flatten() {
            for group in schema::DEPENDENCY_GROUPS {
                for (alias, entry) in graph::section(body, group).into_iter().flatten() {
                    let is_root = section == "importers";
                    let raw = if is_root { &entry["version"] } else { entry };
                    let Some(old) = raw.as_str().and_then(|r| instance(output, alias, r)) else {
                        continue;
                    };
                    if !is_root && parents.contains(old) {
                        return false;
                    }
                    let Some(new) = corrections.get(old) else {
                        continue;
                    };
                    let installed = &native[section][owner][group][alias];
                    let expected = if is_root {
                        &installed["version"]
                    } else {
                        installed
                    };
                    let Some(pin) = expected
                        .as_str()
                        .filter(|r| instance(native, alias, r) == Some(new.as_str()))
                    else {
                        return false;
                    };
                    if is_root {
                        if installed.get("specifier") != entry.get("specifier") {
                            return false;
                        }
                    } else {
                        let package = &output["packages"][pin::package_key(owner)];
                        let names = graph::peer_names(output, package, body);
                        let actual = pin::package_parts(pin::package_key(old))
                            .expect("verified registry child")
                            .0;
                        if !same_artifact([output, native], owner, owner)
                            || names.contains(alias.as_str())
                            || names.contains(actual)
                            || owner.contains(old)
                        {
                            return false;
                        }
                    }
                    updates.push((section, owner.clone(), group, alias.clone(), pin.to_owned()));
                    witnessed.insert(old.to_owned());
                }
            }
        }
    }
    if corrections
        .iter()
        .any(|(old, new)| !witnessed.contains(old) && output["snapshots"].get(new).is_none())
    {
        return false;
    }
    for (section, owner, group, alias, pin) in updates {
        let entry = &mut output[section][&owner][group][&alias];
        if section == "importers" {
            entry["version"] = pin.into();
        } else {
            *entry = pin.into();
        }
    }
    let snapshots = output["snapshots"]
        .as_object_mut()
        .expect("checked snapshots");
    for (old, corrected) in corrections {
        let old_body = snapshots
            .shift_remove(old)
            .expect("verified baseline snapshot");
        if let Some(body) = snapshots.get_mut(corrected) {
            if old_body.get("optional").is_none_or(|v| v != true) {
                body.as_object_mut()
                    .expect("checked snapshot")
                    .shift_remove("optional");
            }
        } else {
            snapshots.insert(corrected.clone(), old_body);
        }
    }
    true
}
