//! Registry manifests and observations shared by the synthetic and installed workspace tests.
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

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

    /// Compare the complete ordinary edge sets of each reached instance
    /// against the generated registry manifests. Merely observing expected
    /// paths misses an added, otherwise valid dependency. Peer-only edges can
    /// have runner-specific placement; their bindings and optional absence
    /// are checked by the scope observations.
    pub fn assert_declaration_groups(
        &self,
        doc: &Value,
        observations: &[(String, Vec<String>, Option<String>)],
    ) {
        let registry = self.registry();
        let declarations: BTreeMap<_, _> = registry
            .iter()
            .map(|manifest| (manifest["name"].as_str().unwrap(), manifest))
            .collect();
        let mut reached = BTreeSet::new();
        for (id, path, _) in observations {
            let trace = trace_path(doc, id, path);
            for (name, edge) in path.iter().zip(trace) {
                if let Some((_, reference)) = edge {
                    let key = format!("{name}@{reference}");
                    if reached.insert(key.clone()) {
                        assert_snapshot_declarations(
                            &doc["snapshots"][&key],
                            declarations[name.as_str()],
                            &key,
                        );
                    }
                }
            }
        }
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
                // Both cycle members declare the same tool, host and optional
                // accent. Exercise their full observations symmetrically from
                // the ordinary sibling, across each peer edge and on re-entry.
                let starts: &[&str] = if self.cycle {
                    &["plugin", "partner"]
                } else {
                    &["plugin"]
                };
                for &start in starts {
                    let mut consumer = chain.clone();
                    let mut member = start;
                    let hops = if self.cycle { 3 } else { 1 };
                    for _ in 0..hops {
                        consumer.push(member.into());
                        observe(&consumer, "tool", Some(self.tool_version()));
                        observe(&consumer, "host", Some(version(host)));
                        observe(&consumer, "accent", scope.accent.map(version));
                        member = if member == "plugin" {
                            "partner"
                        } else {
                            "plugin"
                        };
                    }
                }
            }
        }
        checks
    }
}

fn assert_snapshot_declarations(snapshot: &Value, declaration: &Value, key: &str) {
    let groups = ["dependencies", "optionalDependencies"];
    // An ordinary declaration of the same name takes precedence over its
    // peer metadata; only names that are exclusively peers can move groups.
    let ordinary: BTreeSet<_> = groups
        .into_iter()
        .flat_map(|group| {
            declaration[group]
                .as_object()
                .into_iter()
                .flat_map(|entries| entries.keys())
        })
        .map(String::as_str)
        .collect();
    let mut seen = BTreeSet::new();
    for group in groups {
        let expected: BTreeSet<_> = declaration[group]
            .as_object()
            .into_iter()
            .flat_map(|entries| entries.keys())
            .map(String::as_str)
            .collect();
        let mut actual = BTreeSet::new();
        for name in snapshot
            .get(group)
            .map(|value| value.as_object().expect("snapshot dependency group"))
            .into_iter()
            .flat_map(|entries| entries.keys())
            .map(String::as_str)
        {
            assert!(seen.insert(name), "{key}: duplicate edge {name}");
            if ordinary.contains(name) || declaration["peerDependencies"].get(name).is_none() {
                actual.insert(name);
            }
        }
        assert_eq!(actual, expected, "{key}: complete ordinary {group}");
    }
    assert!(
        snapshot
            .get("devDependencies")
            .is_none_or(|v| v.as_object().is_some_and(serde_json::Map::is_empty)),
        "{key}: invalid snapshot devDependencies"
    );
    for peer in declaration["peerDependencies"]
        .as_object()
        .into_iter()
        .flat_map(|entries| entries.keys())
    {
        if declaration["peerDependenciesMeta"][peer]["optional"] != true {
            assert!(
                seen.contains(peer.as_str()),
                "{key}: required peer {peer} is missing"
            );
        }
    }
}

/// v9 importer edges are mappings, while snapshot edges are scalar references.
pub fn edge_reference(edge: &Value, importer: bool) -> Option<&str> {
    if importer {
        edge.get("version")?.as_str()
    } else {
        edge.as_str()
    }
}

/// A path through the v9 fixtures carries both the snapshot edge group and
/// its complete reference, including peer suffixes. No production graph
/// traversal or suffix parser is needed to compare known installed witnesses.
pub fn trace_path<'a>(
    doc: &'a Value,
    id: &str,
    path: &[String],
) -> Vec<Option<(&'static str, &'a str)>> {
    let mut node = &doc["importers"][id];
    let mut trace = Vec::new();
    for (i, name) in path.iter().enumerate() {
        let mut edges = ["dependencies", "optionalDependencies", "devDependencies"]
            .into_iter()
            .filter_map(|group| node[group].get(name).map(|edge| (group, edge)));
        let edge = edges.next();
        assert!(edges.next().is_none(), "ambiguous edge: {id} -> {path:?}");
        let observed = edge.map(|(group, edge)| {
            let reference = edge_reference(edge, i == 0)
                .unwrap_or_else(|| panic!("invalid v9 edge shape at {id} -> {path:?}[{i}]"));
            (group, reference)
        });
        trace.push(observed);
        if let Some((group, reference)) = observed {
            // Generated importer manifests declare ordinary dependencies.
            // Other edges can represent optional peers; registry declaration
            // groups and witnessed identities are checked separately.
            if i == 0 {
                assert_eq!(group, "dependencies", "{id} -> {path:?}");
            } else {
                assert_ne!(group, "devDependencies", "{id} -> {path:?}");
            }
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
    trace
}

pub fn assert_observations(doc: &Value, observations: Vec<(String, Vec<String>, Option<String>)>) {
    for (id, path, expected) in observations {
        let trace = trace_path(doc, &id, &path);
        assert_eq!(
            trace
                .last()
                .expect("nonempty path")
                .map(|(_, r)| r.split('(').next().unwrap()),
            expected.as_deref(),
            "{id} -> {path:?}"
        );
    }
}

#[test]
fn v9_references_require_the_documented_edge_shape() {
    let importer = json!({"specifier":"^1","version":"1.0.0"});
    let snapshot = json!("1.0.0");
    assert_eq!(edge_reference(&importer, true), Some("1.0.0"));
    assert_eq!(edge_reference(&snapshot, false), Some("1.0.0"));
    assert_eq!(edge_reference(&importer, false), None);
    assert_eq!(edge_reference(&snapshot, true), None);
}

#[test]
fn trace_distinguishes_equal_terminal_releases_from_distinct_peer_instances() {
    let doc = json!({
        "importers": {
            "one": {"dependencies": {"plugin": {"version": "1.0.0(host@1.0.0)"}}},
            "two": {"dependencies": {"plugin": {"version": "1.0.0(host@1.0.0)(accent@1.0.0)"}}}
        },
        "snapshots": {
            "plugin@1.0.0(host@1.0.0)": {"dependencies": {"host": "1.0.0"}},
            "plugin@1.0.0(host@1.0.0)(accent@1.0.0)": {
                "dependencies": {"host": "1.0.0"},
                "optionalDependencies": {"accent": "1.0.0"}
            },
            "host@1.0.0": {},
            "accent@1.0.0": {}
        }
    });
    let path = ["plugin", "host"].map(str::to_owned).to_vec();
    assert_observations(
        &doc,
        ["one", "two"]
            .map(|id| (id.into(), path.clone(), Some("1.0.0".into())))
            .into(),
    );
    assert_ne!(
        trace_path(&doc, "one", &path),
        trace_path(&doc, "two", &path)
    );
}
