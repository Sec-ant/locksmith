//! Compare reader subtrees up to a separately selected provider and its ordinary children.
use crate::{
    PeerVersionMatching, Value,
    model::{graph, pin, schema},
    peer::range::PeerRange,
};
use std::collections::{HashMap, HashSet};

pub(crate) type Pair<'d> = [&'d str; 2];

pub(crate) fn targets<'d>(
    docs: [&'d Value; 2],
    name: &str,
    raw: [&str; 2],
    scratch: &mut String,
) -> Option<Pair<'d>> {
    let [Some(a), Some(b)] = [0, 1].map(|i| {
        schema::resolve_snapshot_record(
            name,
            pin::SnapshotLocator::from_raw(raw[i])?,
            graph::section(docs[i], "snapshots"),
            scratch,
        )
        .map(|(key, _)| key.into_str())
    }) else {
        return None;
    };
    Some([a, b])
}

pub(crate) fn named_publications(docs: [&Value; 2], name: &str, pair: Pair<'_>) -> bool {
    [0, 1].into_iter().all(|i| {
        let release = pin::package_key(pair[i]);
        pin::package_parts(release).is_some_and(|(n, _)| n == name)
            && crate::RegistryRequest::manifest(release).is_some()
            && docs[i]["packages"][release]["resolution"]["integrity"].is_string()
            && crate::model::patch::hash_in_key(pair[i]).is_none()
    })
}

pub(crate) fn requires_upgrade(
    config: &crate::WorkspaceConfig,
    name: &str,
    specifier: &str,
    edge: Pair<'_>,
) -> bool {
    let (target, range) = config.registry_request(name, specifier);
    let [old, new] = edge.map(|k| {
        pin::package_parts(pin::package_key(k))
            .expect("named registry release")
            .1
    });
    target == name
        && config.valid_version(old)
        && !config.version_matches(range, Some(old))
        && config.version_matches(range, Some(new))
}

#[derive(Default)]
pub(crate) struct Suppliers<'d> {
    pub(crate) roots: HashSet<Pair<'d>>,
    pub(crate) children: HashMap<&'d str, HashSet<&'d str>>,
}

impl Suppliers<'_> {
    pub(crate) fn matches<'d>(
        &self,
        peers: &mut crate::peer::Merger<'_>,
        docs: [&'d Value; 2],
        keys: Pair<'d>,
        mode: PeerVersionMatching,
        mut visited: impl FnMut(Pair<'d>),
        mut matched: impl FnMut(Pair<'d>, Pair<'d>),
    ) -> bool {
        let mut scratch = String::new();
        let mut pending = vec![keys];
        let mut seen = HashSet::new();
        let mut supplied_peer = false;
        while let Some(pair) = pending.pop() {
            if !seen.insert(pair) {
                continue;
            }
            visited(pair);
            let [old, new] = pair;
            let release = pin::package_key(old);
            let package = &docs[0]["packages"][release];
            if release != pin::package_key(new)
                || crate::model::patch::hash_in_key(old) != crate::model::patch::hash_in_key(new)
                || !package["resolution"]["integrity"].is_string()
                || !graph::same_package(package, &docs[1]["packages"][release])
            {
                return false;
            }
            let wire = [0, 1].map(|i| peers.selected_peers(i, pair[i]));
            if wire[0].map(|p| p.bindings) != wire[1].map(|p| p.bindings) {
                return false;
            }
            let records = [0, 1].map(|i| &docs[i]["snapshots"][pair[i]]);
            if !graph::matching_snapshot_edges(records[0], records[1], |_, alias, a, b| {
                let Some(edge) = targets(docs, alias, [a, b], &mut scratch) else {
                    return false;
                };
                let [l, r] = edge;
                let range = package["peerDependencies"]
                    .get(alias)
                    .and_then(Value::as_str);
                if l != r
                    && let Some(range) = range
                {
                    let Some((target, version)) = pin::package_parts(pin::package_key(r)) else {
                        return false;
                    };
                    if target != alias
                        || !version
                            .parse()
                            .is_ok_and(|v| PeerRange::new(range, mode).accepts(&v))
                    {
                        return false;
                    }
                }
                if self.roots.contains(&edge) {
                    return true;
                }
                if range.is_some()
                    && pin::package_key(l) != pin::package_key(r)
                    && self
                        .children
                        .get(l)
                        .is_some_and(|pairs| pairs.len() == 1 && pairs.contains(r))
                    && [0, 1].into_iter().all(|i| {
                        if let Some(wire) = wire[i] {
                            wire.direct(alias) == Some(true)
                        } else {
                            let key = pair[i];
                            crate::resolve::published::verified_peer_binding(
                                key,
                                alias,
                                Some([a, b][i]),
                                || {
                                    peers
                                        .recorded_bindings(i, key)
                                        .map(|values| (*values).clone())
                                },
                            )
                            .is_ok_and(|direct| direct)
                        }
                    })
                {
                    matched(pair, edge);
                    supplied_peer = true;
                    return true;
                }
                pending.push(edge);
                true
            }) {
                return false;
            }
        }
        supplied_peer
    }
}
