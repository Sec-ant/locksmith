//! Choose the concrete providers hidden by shared, flattened peer identities.
use std::collections::{BTreeMap, BTreeSet};

use crate::{
    LockfileError, Value,
    model::{error::missing, graph, pin},
};

type Edge = (String, &'static str, String);
type WorkspaceScopes = [BTreeMap<String, String>; 3];

struct Dispute<'a> {
    key: &'a str,
    group: &'static str,
    name: &'a str,
    refs: [&'a str; 2],
}

impl Dispute<'_> {
    fn resolve(
        &self,
        docs: [&Value; 3],
        owners: &[BTreeSet<&str>; 3],
        workspaces: &BTreeMap<&str, WorkspaceScopes>,
    ) -> Result<Option<String>, LockfileError> {
        let Self {
            key,
            group,
            name,
            refs,
        } = *self;
        let output = docs[2];
        let path = ["snapshots", key, group, name];
        let provider = graph::snapshot_key(name, refs[0], graph::section(docs[0], "snapshots"));
        let mut names = super::peer_names(output, key);
        names.extend(super::peer_names(docs[0], &provider));
        let mut common: Option<Vec<&str>> = None;
        for &id in &owners[2] {
            let scopes = &workspaces[id];
            if !names
                .iter()
                .any(|n| scopes.iter().any(|scope| scope.contains_key(n)))
            {
                // This importer only retains the shared key; it supplies no
                // provider to the consumer or its peer.
                continue;
            }
            let selected_provider = scopes[2].get(name).map(String::as_str);
            let mut choices = Vec::new();
            let mut uses_importer = false;
            for side in 0..2 {
                if !owners[side].contains(id) {
                    continue;
                }
                let same_owners = owners[side] == owners[2];
                let source_provider = scopes[side].get(name).map(String::as_str);
                if same_owners
                    && names
                        .iter()
                        .all(|n| scopes[side].get(n) == scopes[2].get(n))
                {
                    // The same consumers observe the same provider scopes.
                    // A native edge can return to a local sibling or the importer.
                    choices.push(refs[side]);
                } else if source_provider == Some(refs[side])
                    && (same_owners || selected_provider == source_provider)
                {
                    // This layout witnesses a peer supplied by the importer.
                    // Compose that role with the independently selected provider.
                    uses_importer = true;
                }
            }
            if choices.is_empty() && uses_importer {
                choices.extend(selected_provider);
            }
            if choices.is_empty() {
                continue;
            }
            if let Some(allowed) = &mut common {
                allowed.retain(|pin| choices.contains(pin));
                if allowed.is_empty() {
                    return Err(missing(
                        &path,
                        "workspaces require different concrete providers for a shared peer instance",
                    ));
                }
            } else {
                common = Some(choices);
            }
        }
        // Complete installs are in caller preference order. A consumer may
        // accept both concrete layouts, while another requires just one.
        let Some(chosen) = common
            .and_then(|pins| pins.into_iter().next())
            .filter(|pin| output["snapshots"][key][group][name] != **pin)
        else {
            return Ok(None);
        };
        let same_artifact = |locator: &str| {
            docs[..2].iter().all(|doc| {
                graph::same_package(&doc["packages"][locator], &output["packages"][locator])
            })
        };
        let provider_matches =
            graph::matching_child_instances([docs[0], output], name, refs[0], chosen)
                .is_some_and(|(provider, _)| same_artifact(pin::package_key(&provider)));
        if !same_artifact(pin::package_key(key)) || !provider_matches {
            return Err(missing(
                &path,
                "selected concrete provider is not witnessed for the same release, patch and artifacts",
            ));
        }
        Ok(Some(chosen.into()))
    }
}

/// A key such as plugin@1(partner@1) can point at partner@1(host@1) in one
/// install and partner@1(host@2) in another. Compare its consuming workspaces
/// before choosing a concrete peer from either graph. The first input wins
/// when all final consumers accept both concrete layouts.
pub(crate) fn workspace_peer_edges(
    output: &Value,
    inputs: [&Value; 2],
    inherit_root: [bool; 3],
) -> Result<BTreeMap<Edge, String>, LockfileError> {
    let mut disputes = Vec::new();
    let mut owners = BTreeMap::<&str, [BTreeSet<&str>; 3]>::new();
    for (key, body) in graph::section(output, "snapshots").into_iter().flatten() {
        let [Some(a), Some(b)] = inputs.map(|d| d["snapshots"].get(key)) else {
            continue;
        };
        if a == b {
            continue;
        }
        let metadata = &output["packages"][pin::package_key(key)];
        for (group, name, value) in graph::dep_edges(body) {
            if metadata["peerDependencies"].get(name).is_none() {
                continue;
            }
            let Some((left, right)) = a[group][name].as_str().zip(b[group][name].as_str()) else {
                continue;
            };
            if left != right
                && value
                    .as_str()
                    .is_some_and(|pin| [left, right].contains(&pin))
                && graph::matching_child_instances(inputs, name, left, right).is_some()
            {
                owners.entry(key).or_default();
                disputes.push(Dispute {
                    key,
                    group,
                    name,
                    refs: [left, right],
                });
            }
        }
    }
    let mut edits = BTreeMap::new();
    if disputes.is_empty() {
        return Ok(edits);
    }
    let docs = [inputs[0], inputs[1], output];
    for (side, doc) in docs.into_iter().enumerate() {
        for (id, record) in graph::section(doc, "importers").into_iter().flatten() {
            for key in graph::reachable_snapshots_from(doc, [(id, record)]) {
                if let Some(owners) = owners.get_mut(key) {
                    owners[side].insert(id);
                }
            }
        }
    }
    let mut workspaces = BTreeMap::new();
    for id in owners.values().flat_map(|graphs| &graphs[2]) {
        workspaces.entry(*id).or_insert_with(|| {
            std::array::from_fn(|i| {
                crate::peer::importer_providers(&docs[i]["importers"], id, inherit_root[i])
            })
        });
    }
    for edge in disputes {
        if let Some(pin) = edge.resolve(docs, &owners[edge.key], &workspaces)? {
            edits.insert((edge.key.into(), edge.group, edge.name.into()), pin);
        }
    }
    Ok(edits)
}
