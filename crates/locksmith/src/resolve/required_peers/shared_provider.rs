//! Compare two ordinary instances in the assembled graph. A native peer assignment
//! can fix one consumer while another release still reports an unmet peer.
use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::{
    DocumentKind, Lockfile, PeerVersionMatching, Value, WorkspaceConfig,
    model::{graph, patch, pin, schema},
    peer,
    resolve::{
        WorkspaceProjects, locked_subtree::resolved, ordinary::shared::same_artifact,
        published::verified_peer_binding,
    },
};

type Pair<'a> = [&'a str; 2];
type Movement<'a> = (&'a str, &'a str, &'a str);

#[derive(Default)]
struct Evidence<'a> {
    reporters: BTreeMap<Movement<'a>, BTreeSet<(&'a str, Pair<'a>)>>,
    improved: BTreeSet<Movement<'a>>,
    still_unmet: BTreeSet<Movement<'a>>,
    first_bindings: HashSet<(Option<&'a str>, &'a str, &'a str)>,
    changed: BTreeSet<&'a str>,
}

pub(crate) fn improves_shared_provider(
    assembled: &Lockfile,
    installed: &Lockfile,
    alias: &str,
    [old_raw, new_raw]: [&str; 2],
    config: &WorkspaceConfig,
    projects: &WorkspaceProjects<'_>,
    external: impl Fn(&str, &str) -> bool,
) -> Option<Vec<(String, String, String)>> {
    let doc = assembled.project()?;
    let native = installed.project()?;
    let mut scratch = String::new();
    let old = resolved(doc, alias, old_raw, &mut scratch)?;
    let new = resolved(doc, alias, new_raw, &mut scratch)?;
    if !same_artifact([doc, native], old, new)
        || resolved(native, alias, new_raw, &mut scratch) != Some(new)
    {
        return None;
    }
    let docs = [doc, native];
    let mode = PeerVersionMatching::for_pnpm(config.pnpm_version.as_ref());
    let mut merger = peer::Merger::from_locks(
        DocumentKind::Project,
        [Some(assembled), Some(installed), None],
    );
    let mut evidence = Evidence::default();
    let mut seen = HashSet::new();
    let mut added = Vec::new();
    let mut pending = vec![[old, new]];
    while let Some(pair @ [a, b]) = pending.pop() {
        if a == b || !seen.insert(pair) {
            continue;
        }
        let bodies = pair.map(|k| &doc["snapshots"][k]);
        let releases = pair.map(pin::package_key);
        let [pa, pb] = releases.map(|k| &doc["packages"][k]);
        let (owner, _) = pin::package_parts(releases[0])?;
        if pin::package_parts(releases[1])?.0 != owner
            || patch::hash_in_key(a) != patch::hash_in_key(b)
            || !pa["resolution"]["integrity"].is_string()
            || !same_artifact(docs, b, b)
            || !assembled.same_project_peers(installed, b)
        {
            return None;
        }
        let native_body = native["snapshots"].get(b)?;
        let wire = assembled.peer_selections(DocumentKind::Project);
        if let Some(table) = wire {
            let below = |key: &str| {
                table
                    .get(key)
                    .into_iter()
                    .flatten()
                    .filter_map(|(name, b)| b.below().map(|raw| (name, raw)))
                    .collect::<BTreeMap<_, _>>()
            };
            if below(a) != below(b) {
                return None;
            }
        }
        for name in graph::direct_peer_names(doc, pa, bodies[0])
            .chain(graph::direct_peer_names(doc, pb, bodies[1]))
            .collect::<BTreeSet<_>>()
        {
            let pins = bodies.map(|body| graph::dependency(body, name));
            let ranges = [pa, pb].map(|p| p["peerDependencies"][name].as_str());
            let optional = [pa, pb].map(|p| p["peerDependenciesMeta"][name]["optional"] == true);
            let roles = [0, 1].map(|i| match pins[i] {
                Some((_, raw)) if graph::declares_peer(doc, [pa, pb][i], name) => {
                    direct(&mut merger, docs, 0, pair[i], name, raw)
                }
                _ => Some(false),
            });
            let [Some(was_peer), Some(is_peer)] = roles else {
                return None;
            };
            if was_peer == is_peer
                && pins[0] == pins[1]
                && ranges[0] == ranges[1]
                && optional[0] == optional[1]
            {
                continue;
            }
            if !was_peer && !is_peer {
                // A newly required missing peer is a regression. Optional
                // declarations without a binding make no claim on a provider.
                if pins[1].is_none()
                    && ranges[1].is_some()
                    && !optional[1]
                    && (ranges[0].is_none() || optional[0] || pins[0].is_some())
                {
                    return None;
                }
                continue;
            }
            let now = pins[1]?;
            if graph::dependency(native_body, name) != Some(now)
                || is_peer && direct(&mut merger, docs, 1, b, name, now.1) != Some(true)
            {
                return None;
            }
            let chosen = resolved(doc, name, now.1, &mut scratch)?;
            if resolved(native, name, now.1, &mut scratch) != Some(chosen)
                || !same_artifact(docs, chosen, chosen)
            {
                return None;
            }
            if !is_peer {
                // An updated package can ship its former peer as a dependency.
                // Its recorded ordinary edge must still load the same instance.
                if releases[0] == releases[1]
                    || ranges[1].is_some()
                    || resolved(doc, name, pins[0]?.1, &mut scratch) != Some(chosen)
                {
                    return None;
                }
                continue;
            }
            let good = accepts(doc, projects, mode, name, chosen, ranges[1]?)?;
            if !was_peer {
                if !good {
                    return None;
                }
                evidence.first_bindings.insert((Some(a), b, name));
                evidence.changed.insert(name);
                continue;
            }
            let prior = resolved(doc, name, pins[0]?.1, &mut scratch)?;
            let was_good = accepts(doc, projects, mode, name, prior, ranges[0]?)?;
            if was_good && !good {
                return None;
            }
            if !was_good && !good && (releases[0] == releases[1] || prior == chosen) {
                return None;
            }
            if prior != chosen {
                let m = (name, prior, chosen);
                evidence
                    .reporters
                    .entry(m)
                    .or_default()
                    .insert((owner, pair));
                if !was_good && good && releases[0] == releases[1] {
                    evidence.improved.insert(m);
                }
                if !was_good && !good {
                    evidence.still_unmet.insert(m);
                }
            }
        }
        for (side, body) in bodies.into_iter().enumerate() {
            for (group, name, raw) in graph::dep_edges(body) {
                let other = bodies[1 - side][group].get(name);
                let raw = raw.as_str()?;
                if other.and_then(Value::as_str) == Some(raw) {
                    continue;
                }
                evidence.changed.insert(name);
                evidence
                    .changed
                    .insert(peer::canonical_binding(name, raw).0);
                if let Some(other) = other {
                    if side == 0 {
                        pending.push([
                            resolved(doc, name, raw, &mut scratch)?,
                            resolved(doc, name, other.as_str()?, &mut scratch)?,
                        ]);
                    }
                } else {
                    if releases[0] == releases[1]
                        || native_body[group].get(name) != bodies[1][group].get(name)
                    {
                        return None;
                    }
                    if side == 1 {
                        added.push(resolved(doc, name, raw, &mut scratch)?);
                    }
                }
            }
        }
    }
    if evidence.improved.is_empty()
        || !evidence.still_unmet.is_subset(&evidence.improved)
        || !crate::resolve::platform::accepts_with((doc, old), (doc, new), |required| {
            let mut owners = graph::SourceOwnership::with_selections(
                doc,
                assembled.peer_selections(DocumentKind::Project),
            );
            projects.admits(&mut owners, old, required)
        })
        || evidence.improved.iter().any(|m| {
            let witnesses = &evidence.reporters[m];
            witnesses.first().map(|w| w.0) == witnesses.last().map(|w| w.0)
        })
    {
        return None;
    }
    // A new ordinary edge has no old path on which to inherit a peer warning.
    // Verify its actual descendants against their own declarations.
    let mut checked = HashSet::new();
    while let Some(key) = added.pop() {
        if !checked.insert(key) {
            continue;
        }
        let package = &doc["packages"][pin::package_key(key)];
        let body = &doc["snapshots"][key];
        let observed = native["snapshots"].get(key)?;
        if !same_artifact(docs, key, key) || !assembled.same_project_peers(installed, key) {
            return None;
        }
        for name in graph::direct_peer_names(doc, package, body) {
            let mut bindings = [None, None];
            for (side, record) in [body, observed].into_iter().enumerate() {
                if let Some((group, raw)) = graph::dependency(record, name) {
                    bindings[side] =
                        Some((group, raw, direct(&mut merger, docs, side, key, name, raw)?));
                }
            }
            if bindings[0] != bindings[1] {
                return None;
            }
            match bindings[0] {
                None if package["peerDependenciesMeta"][name]["optional"] == true => {}
                None => return None,
                Some((_, raw, true)) => {
                    evidence.first_bindings.insert((None, key, name));
                    evidence.changed.insert(name);
                    let target = resolved(doc, name, raw, &mut scratch)?;
                    if !accepts(
                        doc,
                        projects,
                        mode,
                        name,
                        target,
                        package["peerDependencies"][name].as_str()?,
                    )? {
                        return None;
                    }
                }
                Some((_, _, false)) => {}
            }
        }
        for (_, name, value) in graph::dep_edges(body) {
            added.push(resolved(doc, name, value.as_str()?, &mut scratch)?);
        }
        if let Some(wire) = assembled
            .peer_selections(DocumentKind::Project)
            .and_then(|t| t.get(key))
        {
            for (name, binding) in wire {
                if let Some(raw) = binding.below() {
                    added.push(resolved(doc, name, raw, &mut scratch)?);
                }
            }
        }
    }
    // A native record elsewhere in the lock does not witness this child path.
    let mut required = evidence
        .reporters
        .values()
        .flatten()
        .map(|(_, [_, new])| *new)
        .collect::<HashSet<_>>();
    let mut visited = HashSet::new();
    let mut paths = vec![new];
    while !required.is_empty() {
        let key = paths.pop()?;
        if visited.insert(key) {
            required.remove(key);
            crate::resolve::locked_subtree::matching_children(
                native,
                doc,
                key,
                &mut scratch,
                |k| paths.push(k),
            );
        }
    }
    let mut exposed = BTreeSet::new();
    for name in evidence.changed.iter().copied() {
        if !preserves_sharing(
            assembled,
            [old, new],
            name,
            &evidence,
            &mut exposed,
            &external,
        ) {
            return None;
        }
    }
    Some(
        exposed
            .into_iter()
            .map(|(n, a, b)| (n.into(), a.into(), b.into()))
            .collect(),
    )
}

// A declaration can also name an ordinary edge. Use the explicit wire role
// or the concrete v9 peer token before crediting a consumer.
fn direct(
    merger: &mut peer::Merger<'_>,
    docs: [&Value; 2],
    side: usize,
    key: &str,
    name: &str,
    raw: &str,
) -> Option<bool> {
    if schema::is_v13(docs[side]) {
        return merger.selected_peers(side, key)?.direct(name);
    }
    verified_peer_binding(key, name, Some(raw), || {
        merger.recorded_bindings(side, key).map(|b| (*b).clone())
    })
    .ok()
}

fn accepts(
    doc: &Value,
    projects: &WorkspaceProjects<'_>,
    mode: PeerVersionMatching,
    name: &str,
    provider: &str,
    range: &str,
) -> Option<bool> {
    let source = super::linked::Instance::Snapshot(provider);
    let identity = super::provider_identity(&source, name, doc, projects);
    let expected = pin::alias(range).map_or(name, |(target, _)| target);
    if identity.name != expected {
        return None;
    }
    super::accepts(identity, range, mode)
}

/// Check the nearest internal supplier along each pair of corresponding paths.
/// Different copies reached under distinct parents can legitimately select
/// different providers. Consumers of the improving instance must move together.
fn preserves_sharing<'a>(
    lock: &'a Lockfile,
    root: Pair<'a>,
    name: &'a str,
    evidence: &Evidence<'a>,
    exposed: &mut BTreeSet<Movement<'a>>,
    external: &impl Fn(&str, &str) -> bool,
) -> bool {
    let doc = lock.project().expect("assembled project");
    let wire = lock.peer_selections(DocumentKind::Project);
    let mut pending = vec![(root, [None, None], false)];
    let mut seen = HashSet::new();
    let mut scratch = String::new();
    let improving = evidence.improved.iter().any(|m| m.0 == name);
    while let Some((pair @ [a, b], inherited, added)) = pending.pop() {
        if !added && !improving && a == b && inherited[0] == inherited[1] {
            continue;
        }
        if !seen.insert((pair, inherited, added)) {
            continue;
        }
        let bodies = pair.map(|k| &doc["snapshots"][k]);
        let selected = pair.map(|k| {
            let body = &doc["snapshots"][k];
            graph::dependency(body, name).and_then(|(_, r)| resolved(doc, name, r, &mut scratch))
        });
        // A newly bound peer has no earlier provider on this path. Its
        // actual supplier must independently select the native instance.
        if evidence
            .first_bindings
            .contains(&((!added).then_some(a), b, name))
        {
            let wanted = selected[1].expect("previously verified direct peer");
            let supplied = match inherited[1] {
                Some(local) => local == wanted,
                None => external(name, wanted),
            };
            if !supplied {
                return false;
            }
        }
        if !added
            && graph::declares_peer(doc, &doc["packages"][pin::package_key(a)], name)
            && let Some(previous) = selected[0]
            && (inherited[0] == Some(previous) && inherited[1] != selected[1]
                || evidence.improved.iter().any(|&(peer, old, new)| {
                    peer == name && old == previous && Some(new) != selected[1]
                }))
        {
            return false;
        }
        if !added
            && inherited[0].is_none()
            && let [Some(old), Some(new)] = selected
            && let Some((owner, _)) = pin::package_parts(pin::package_key(a))
            && evidence
                .reporters
                .get(&(name, old, new))
                .is_some_and(|r| r.contains(&(owner, pair)))
        {
            exposed.insert((name, old, new));
        }
        let mut next = inherited;
        for i in 0..2 {
            let mut supplier = selected[i];
            if supplier.is_none() {
                for (_, alias, raw) in graph::dep_edges(bodies[i]) {
                    let raw = raw.as_str().expect("validated dependency reference");
                    if peer::canonical_binding(alias, raw).0 == name {
                        let Some(k) = resolved(doc, alias, raw, &mut scratch) else {
                            return false;
                        };
                        if supplier.replace(k).is_some_and(|other| other != k) {
                            return false;
                        }
                    }
                }
            }
            next[i] = supplier
                .or_else(|| {
                    pin::package_parts(pin::package_key(pair[i]))
                        .is_some_and(|(n, _)| n == name)
                        .then_some(pair[i])
                })
                .or(inherited[i]);
        }
        for (group, alias, raw) in graph::dep_edges(bodies[1]) {
            let Some(right) = raw
                .as_str()
                .and_then(|r| resolved(doc, alias, r, &mut scratch))
            else {
                continue;
            };
            let left = bodies[0][group][alias]
                .as_str()
                .and_then(|l| resolved(doc, alias, l, &mut scratch));
            pending.push((
                [left.unwrap_or(right), right],
                next,
                added || left.is_none(),
            ));
        }
        // Below references are paths in their own right in a v13 document.
        // The first pass established equal below bindings at changed records.
        if let Some(roles) = wire.and_then(|t| t.get(a)) {
            for (alias, binding) in roles {
                if let Some(raw) = binding.below()
                    && let Some(k) = resolved(doc, alias, raw, &mut scratch)
                {
                    pending.push(([k, k], next, added));
                }
            }
        }
    }
    true
}
