//! Registry manifests and observations shared by the synthetic and installed workspace tests.
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scope {
    pub host: u8,
    pub accent: Option<u8>,
}

#[derive(Clone, Debug)]
pub struct ScopedGraph {
    /// An ordinary host dependency at a layer shadows the provider inherited from its parent.
    pub shadow: Vec<Option<u8>>,
    pub cycle: bool,
    pub auto_install: bool,
    pub reverse_overrides: bool,
    pub last_override_wins: bool,
}

fn version(minor: u8) -> String {
    format!("1.{minor}.0")
}

impl ScopedGraph {
    pub fn configuration(&self) -> Value {
        let mut overrides = json!({});
        let rules = [("tool@1", "1.0.0"), ("tool@^1", "1.1.0")];
        for i in if self.reverse_overrides {
            [1, 0]
        } else {
            [0, 1]
        } {
            overrides[rules[i].0] = rules[i].1.into();
        }
        json!({"autoInstallPeers":self.auto_install,"dedupePeerDependents":false,
            "resolvePeersFromWorkspaceRoot":false,"overrides":overrides})
    }

    pub fn tool_version(&self) -> String {
        version(u8::from(self.last_override_wins != self.reverse_overrides))
    }

    pub fn manifests(&self, scopes: &[Scope]) -> BTreeMap<String, Value> {
        let mut manifests = BTreeMap::from([(
            ".".into(),
            json!({"name":"root","version":"1.0.0","private":true}),
        )]);
        for (i, scope) in scopes.iter().enumerate() {
            let mut deps = json!({"layer-0":"1.0.0","plugin":"1.0.0","host":version(scope.host),"leaf":"^1.0.0"});
            if let Some(accent) = scope.accent {
                deps["accent"] = version(accent).into();
            }
            if self.cycle {
                deps["partner"] = "1.0.0".into();
            }
            manifests.insert(
                format!("apps/w{i}"),
                json!({"name":format!("w{i}"),"version":"1.0.0","dependencies":deps}),
            );
        }
        manifests
    }

    pub fn registry(&self) -> Vec<Value> {
        let mut packages = Vec::new();
        for name in ["host", "accent", "tool", "leaf"] {
            packages.extend((0..3).map(|v| json!({"name":name, "version":version(v)})));
        }
        for i in 0..self.shadow.len() {
            let mut deps = if i + 1 == self.shadow.len() {
                let mut children = json!({"plugin":"1.0.0"});
                if self.cycle {
                    children["partner"] = "1.0.0".into();
                }
                children
            } else {
                json!({format!("layer-{}", i+1):"1.0.0"})
            };
            if let Some(host) = self.shadow[i] {
                deps["host"] = version(host).into();
            }
            packages
                .push(json!({"name":format!("layer-{i}"),"version":"1.0.0","dependencies":deps}));
        }
        let mut plugin = json!({"name":"plugin", "version":"1.0.0", "dependencies":{"tool":"^1.0.0"},
            "peerDependencies":{"host":"^1", "accent":"^1"}, "peerDependenciesMeta":{"accent":{"optional":true}}});
        if self.cycle {
            plugin["peerDependencies"]["partner"] = "1.0.0".into();
            let mut partner = plugin.clone();
            partner["name"] = "partner".into();
            partner["peerDependencies"]
                .as_object_mut()
                .unwrap()
                .remove("partner");
            partner["peerDependencies"]["plugin"] = "1.0.0".into();
            packages.push(partner);
        }
        packages.push(plugin);
        packages
    }

    /// Derive expected terminal releases from lexical provider scope and manifest edits.
    /// The same paths can be followed in a lockfile or in Node's installed module tree.
    pub fn observations(
        &self,
        scopes: &[Scope],
        leaf: &str,
    ) -> Vec<(String, Vec<String>, Option<String>)> {
        let mut checks = Vec::new();
        for (i, scope) in scopes.iter().enumerate() {
            let importer = format!("apps/w{i}");
            let mut observe = |path: &[String], dep: &str, v: Option<String>| {
                let mut path = path.to_vec();
                path.push(dep.into());
                checks.push((importer.clone(), path, v));
            };
            observe(&[], "leaf", Some(leaf.into()));
            observe(&[], "host", Some(version(scope.host)));
            let mut chain = Vec::new();
            let mut host = scope.host;
            for depth in 0..=self.shadow.len() {
                if depth != 0 {
                    let layer = depth - 1;
                    chain.push(format!("layer-{layer}"));
                    if let Some(local) = self.shadow[layer] {
                        host = local;
                        observe(&chain, "host", Some(version(local)));
                    }
                }
                if depth != 0 && depth != self.shadow.len() {
                    continue;
                }
                let mut plugin = chain.clone();
                plugin.push("plugin".into());
                observe(&plugin, "tool", Some(self.tool_version()));
                observe(&plugin, "host", Some(version(host)));
                observe(&plugin, "accent", scope.accent.map(version));
                if self.cycle {
                    plugin.push("partner".into());
                    observe(&plugin, "host", Some(version(host)));
                    plugin.push("plugin".into());
                    observe(&plugin, "host", Some(version(host)));
                    observe(&plugin, "accent", scope.accent.map(version));
                }
            }
        }
        checks
    }
}

pub fn assert_observations(doc: &Value, observations: Vec<(String, Vec<String>, Option<String>)>) {
    for (id, path, expected) in observations {
        let mut node = &doc["importers"][&id];
        for (i, name) in path.iter().enumerate() {
            let edge = ["dependencies", "optionalDependencies"]
                .iter()
                .find_map(|group| node[*group].get(name));
            let reference =
                edge.and_then(|edge| edge.as_str().or_else(|| edge["version"].as_str()));
            if i + 1 == path.len() {
                assert_eq!(
                    reference.map(|r| r.split('(').next().unwrap()),
                    expected.as_deref(),
                    "{id} -> {path:?}"
                );
            }
            if let Some(reference) = reference {
                node = doc["snapshots"]
                    .get(format!("{name}@{reference}"))
                    .unwrap_or_else(|| panic!("missing {name}@{reference} on {id} -> {path:?}"));
            } else {
                assert_eq!(
                    i + 1,
                    path.len(),
                    "missing intermediate edge {id} -> {path:?}"
                );
            }
        }
    }
}
