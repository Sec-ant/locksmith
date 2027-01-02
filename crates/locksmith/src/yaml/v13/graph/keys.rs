//! Derive peer-qualified snapshot keys in provider order. A provider inside
//! a peer cycle contributes only its package version, never a recursive key.
use super::{Instances, Targets};
use crate::{
    Value,
    model::{patch, pin},
    yaml::v13::{PEERS, Result, entries, invalid, version},
};
use std::collections::HashMap;

impl Instances {
    pub(in crate::yaml::v13) fn keys(
        &self,
        document: &Value,
        providers: &Targets,
    ) -> Result<Vec<String>> {
        let settings = &document["settings"];
        let flat = settings["dedupePeers"] == true;
        let limit = settings["peersSuffixMaxLength"].as_u64().unwrap_or(1000);
        let cyclic = if flat {
            HashMap::new()
        } else {
            pin::peer_cycles(self.nodes[..self.roots].iter().flat_map(|(key, record)| {
                let package = pin::package_parts(key).expect("package key").0;
                entries(record, PEERS).map(move |(name, _)| (package, name.as_str()))
            }))
        };
        let patches = patch::index_with_policy(document, self.patch_policy);
        // The hash threshold belongs to the file. Limit expansion separately:
        // repeated references can double the length at every layer of a DAG.
        let mut remaining = crate::yaml::v13::EXPANSION_LIMIT;
        let mut keys = vec![String::new(); self.roots];
        let (order, component) = super::components(providers);
        for i in order {
            let (package, record) = &self.nodes[i];
            let mut key = package.clone();
            if let Some(hash) =
                patch::desired_hash_with_index(package, document, [document; 4], &patches)
                    .map_err(|_| invalid(format!("competing patches for {package}")))?
            {
                key.push_str(&format!("(patch_hash={hash})"));
            }
            let mut peers = pin::V13Peers::default();
            for (name, peer) in entries(record, PEERS) {
                let raw = version(peer).expect("resolved peer");
                if let Some(&j) = providers[i].get(name) {
                    let provider = if flat
                        || cyclic.contains_key(name.as_str())
                        || component[i] == component[j]
                    {
                        &self.nodes[j].0
                    } else {
                        &keys[j]
                    };
                    remaining = remaining
                        .checked_sub(provider.len() + 2)
                        .ok_or_else(|| invalid("peer key expansion exceeds 64 MiB"))?;
                    peers.push(provider.as_str());
                } else if let Some(path) = raw.strip_prefix("link:") {
                    peers.link(name, path);
                } else if self.repairing && !flat && peer.get("with").is_some() {
                    peers.push(selector_key(name, peer, limit));
                } else if pin::package_parts(raw).is_some() {
                    peers.push(raw);
                } else {
                    peers.push(format!("{name}@{raw}"));
                }
            }
            peers.append_to(&mut key, limit);
            keys[i] = key;
        }
        Ok(keys)
    }
}

// Only the selected fields are known before the parents are supplied.
// Use them to distinguish consumers, never to look up a missing record.
// The wire edge stays unresolved. Repair verifies the complete binding
// against its witnesses and rekeys the graph with actual provider keys.
fn selector_key(name: &str, peer: &Value, limit: u64) -> String {
    let raw = version(peer).expect("validated peer selector");
    let mut key = if pin::package_parts(raw).is_some() {
        raw.to_owned()
    } else {
        format!("{name}@{raw}")
    };
    let mut peers = pin::V13Peers::default();
    for (alias, binding) in entries(peer, "with") {
        peers.push(selector_key(alias, binding, limit));
    }
    peers.append_to(&mut key, limit);
    key
}
