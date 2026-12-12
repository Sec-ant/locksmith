use super::{Merger, explicit_bindings};
use crate::model::patch::hash_in_key;
use crate::{
    Value, WorkspaceConfig,
    model::graph::{self, dependency, transitive},
    model::pin,
};

impl Merger<'_> {
    /// An exact override can repair an ordinary edge when all consumer scopes
    /// witness every concrete peer of one already locked artifact.
    pub(crate) fn exact_override(
        &self,
        parents: &[&str],
        config: &WorkspaceConfig,
        name: &str,
        spec: &str,
    ) -> Option<String> {
        let (target, version) = pin::alias(spec).unwrap_or((name, spec));
        let version = version.parse::<node_semver::Version>().ok()?.to_string();
        let release = format!("{target}@{version}");
        let release_key = pin::PackageKey::from_record(&release);
        let donor_side = parents.len().checked_sub(1)?;
        let donor = self.documents[donor_side]?;
        let artifact = donor["packages"].get(&release)?.get("resolution")?;
        if !artifact["integrity"].is_string()
            || self.documents[..donor_side].iter().flatten().any(|doc| {
                doc["packages"]
                    .get(&release)
                    .is_some_and(|v| v.get("resolution") != Some(artifact))
            })
            || config.patches.iter().flatten().any(|(selector, _)| {
                crate::model::manifest::parent_matches(selector, target, &version)
            })
        {
            return None;
        }
        let mut scopes = self.documents.map(|_| None);
        for (scope, &parent) in scopes.iter_mut().zip(parents) {
            *scope = explicit_bindings(parent);
        }
        let mut chosen = None;
        for key in self.locked_instances_typed(donor_side, release_key) {
            let body = &donor["snapshots"][key.as_str()];
            let bindings = explicit_bindings(key.as_str())?;
            if hash_in_key(key.as_str()).is_some() || transitive(body).next().is_some() {
                return None;
            }
            let declared = graph::section(&donor["packages"][&release], "peerDependencies");
            if declared.map_or(0, |d| d.len()) != bindings.len() {
                return None;
            }
            let witnessed = bindings.iter().all(|(&peer_name, &token)| {
                let Some((_, pin)) = dependency(body, peer_name) else {
                    return false;
                };
                let fits = declared
                    .and_then(|d| d.get(peer_name))
                    .and_then(Value::as_str)
                    .zip(pin::package_key(pin).parse::<node_semver::Version>().ok())
                    .is_some_and(|(range, v)| {
                        super::range::PeerRange::new(
                            range,
                            super::range::PeerVersionMatching::for_pnpm(
                                config.pnpm_version.as_ref(),
                            ),
                        )
                        .accepts(&v)
                    });
                if !fits || !same_binding(token, pin, config.resolution.lock.dedupe_peers) {
                    return false;
                }
                let provider = format!("{peer_name}@{pin}");
                parents.iter().enumerate().all(|(side, parent)| {
                    let Some(doc) = self.documents[side] else {
                        return false;
                    };
                    if doc["snapshots"].get(&provider).is_none() {
                        return false;
                    }
                    if let Some((_, local)) = dependency(&doc["snapshots"][*parent], peer_name) {
                        return local == pin;
                    }
                    let Some(exposed) = scopes[side].as_ref().and_then(|b| b.get(peer_name)) else {
                        return false;
                    };
                    *exposed == pin
                        || same_binding(exposed, pin, config.resolution.lock.dedupe_peers)
                            && self
                                .locked_instances_typed(
                                    side,
                                    pin::SnapshotKey::from_record(&provider).package(),
                                )
                                .all(|k| k.as_str() == provider)
                })
            });
            if witnessed {
                if chosen.is_some_and(|k| k != key) {
                    return None;
                }
                chosen = Some(key);
            }
        }
        chosen.map(|k| pin::reference(name, k.as_str()))
    }
}

pub(crate) fn same_binding(a: &str, b: &str, flat: bool) -> bool {
    a == b
        || flat
            && pin::package_key(a) == pin::package_key(b)
            && (!a.contains('(') || !b.contains('('))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_flattened_parent_binding_requires_a_unique_concrete_provider_instance() {
        let parent = "consumer@1.0.0(provider@1.0.0)";
        let candidate = "target@2.0.0(provider@1.0.0)";
        let provider = "provider@1.0.0(host@1.0.0)";
        let document = json!({
            "packages":{
                "target@2.0.0":{"resolution":{"integrity":"sha512-test"},"peerDependencies":{"provider":"^1"}},
                "provider@1.0.0":{"peerDependencies":{"host":"^1"}},
                "consumer@1.0.0":{}
            },
            "snapshots":{
                (parent):{},
                (candidate):{"dependencies":{"provider":"1.0.0(host@1.0.0)"}},
                (provider):{"dependencies":{"host":"1.0.0"}},
                "host@1.0.0":{},
                "host@2.0.0":{}
            }
        });
        let config = WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
        let parents = [parent; 3];
        let exact = |docs: [Option<&Value>; 3]| {
            Merger::new(docs).exact_override(&parents, &config, "target", "2.0.0")
        };
        assert_eq!(
            exact([Some(&document); 3]).as_deref(),
            Some("2.0.0(provider@1.0.0)")
        );
        let mut ambiguous = document.clone();
        ambiguous["snapshots"]["provider@1.0.0(host@2.0.0)"] =
            json!({"dependencies":{"host":"2.0.0"}});
        assert_eq!(
            exact([Some(&document), Some(&ambiguous), Some(&document)]),
            None
        );
    }
}
