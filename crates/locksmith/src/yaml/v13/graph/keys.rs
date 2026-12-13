//! Derive peer-qualified snapshot keys in provider order. A provider inside
//! a peer cycle contributes only its package version, never a recursive key.
use super::{Instances, Targets};
use crate::{
    Value,
    model::{patch, pin},
    yaml::v13::{PEERS, Result, entries, invalid, version},
};
use std::collections::HashSet;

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
            HashSet::new()
        } else {
            pin::cyclic_peer_names(self.nodes[..self.roots].iter().flat_map(|(key, record)| {
                let package = pin::package_parts(key).expect("package key").0;
                entries(record, PEERS).map(move |(name, _)| (package, name.as_str()))
            }))
        };
        let patches = patch::index(document);
        let mut keys = vec![String::new(); self.roots];
        let (order, component) = super::components(providers);
        for i in order {
            let (package, record) = &self.nodes[i];
            let mut key = package.clone();
            if let Some(hash) =
                patch::desired_hash_with_index(package, document, [document; 4], Some(&patches))
                    .map_err(|_| invalid(format!("competing patches for {package}")))?
            {
                key.push_str(&format!("(patch_hash={hash})"));
            }
            let mut peers = Vec::new();
            for (name, peer) in entries(record, PEERS) {
                let raw = version(peer).expect("resolved peer");
                let provider = if let Some(&j) = providers[i].get(name) {
                    if flat || cyclic.contains(name.as_str()) || component[i] == component[j] {
                        self.nodes[j].0.clone()
                    } else {
                        keys[j].clone()
                    }
                } else if let Some(path) = raw.strip_prefix("link:") {
                    format!("{name}@{}", pin::link_path_peer_id(path))
                } else if pin::package_parts(raw).is_some() {
                    raw.to_owned()
                } else {
                    format!("{name}@{raw}")
                };
                peers.push(provider);
            }
            pin::append_v13_suffix(&mut key, peers, limit);
            keys[i] = key;
        }
        Ok(keys)
    }
}
