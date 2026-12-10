//! A registry where a workspace supplies host to adapter, directly and through consumer.
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug)]
pub struct PeerEdit {
    pub workspaces: u8,
    pub before: u8,
    pub after: u8,
    pub optional: bool,
    pub direct: bool,
    pub catalog: bool,
}

pub fn version(minor: u8) -> String {
    format!("1.{minor}.0")
}

impl PeerEdit {
    pub fn manifests(&self) -> BTreeMap<String, Value> {
        (0..self.workspaces)
            .map(|i| {
                let path = if i == 0 { ".".into() } else { format!("apps/w{i}") };
                let consumer = if self.catalog { "catalog:" } else { "1.0.0" };
                (path, json!({"name":format!("workspace-{i}"), "version":"1.0.0",
                    "dependencies":{"host":"*", "leaf":"^1.0.0", "consumer":consumer, "adapter":"1.0.0"}}))
            })
            .collect()
    }

    pub fn configuration(&self, host: u8) -> Value {
        let mut config = json!({"overrides":{"host":version(host)}});
        if self.catalog {
            config["catalog"] = json!({"consumer":"1.0.0"});
        }
        config
    }

    pub fn registry(&self) -> Vec<Value> {
        let mut adapter =
            json!({"name":"adapter","version":"1.0.0","peerDependencies":{"host":"*"}});
        if self.optional {
            adapter["peerDependenciesMeta"] = json!({"host":{"optional":true}});
        }
        let mut consumer = json!({"name":"consumer","version":"1.0.0"});
        if self.direct {
            consumer["peerDependencies"] = json!({"adapter":"1.0.0"});
        } else {
            consumer["dependencies"] = json!({"adapter":"1.0.0"});
        }
        let mut packages = vec![adapter, consumer];
        for name in ["host", "leaf"] {
            for minor in 0..=2 {
                packages.push(json!({"name":name,"version":version(minor)}));
            }
        }
        packages
    }

    /// The independent leaf can retain an older release without changing any
    /// consumer's peer context. Use the installed evidence for its full identity.
    pub fn assert_peer_instances(&self, installed: &Value, output: &Value) {
        for path in self.manifests().keys() {
            for package in ["consumer", "adapter", "host"] {
                let expected = &installed["importers"][path]["dependencies"][package]["version"];
                assert_eq!(
                    &output["importers"][path]["dependencies"][package]["version"], expected,
                    "{path}: {package} differs from its installed peer context"
                );
            }
        }
    }

    /// Walk actual references. A peer suffix can differ across pnpm versions,
    /// while the provider reachable from the consumer must still match the override.
    pub fn assert_bindings(&self, doc: &Value, host: u8, leaf_pin: &str) {
        let expected_host = version(host);
        assert_eq!(doc["overrides"]["host"], expected_host);
        for path in self.manifests().keys() {
            self.assert_workspace(doc, path, &expected_host, leaf_pin);
        }
    }

    pub fn assert_workspace(&self, doc: &Value, path: &str, expected_host: &str, leaf_pin: &str) {
        fn child<'a>(doc: &'a Value, name: &str, reference: &str, dependency: &str) -> &'a str {
            let record = &doc["snapshots"][format!("{name}@{reference}")];
            let mut groups = ["dependencies", "optionalDependencies", "devDependencies"]
                .into_iter()
                .filter_map(|group| record[group].get(dependency).map(|edge| (group, edge)));
            let (group, edge) = groups
                .next()
                .unwrap_or_else(|| panic!("missing {dependency} in {name}@{reference}"));
            assert!(
                groups.next().is_none(),
                "duplicate {dependency} in {name}@{reference}"
            );
            assert_ne!(
                group, "devDependencies",
                "invalid transitive dependency group"
            );
            edge.as_str().expect("concrete dependency reference")
        }
        let deps = &doc["importers"][path]["dependencies"];
        assert_eq!(deps["leaf"]["version"], leaf_pin, "{path}: unrelated pin");
        assert_eq!(
            deps["host"]["version"], expected_host,
            "{path}: workspace provider"
        );
        let consumer = deps["consumer"]["version"].as_str().unwrap();
        let adapter = deps["adapter"]["version"].as_str().unwrap();
        // A peer can appear in either snapshot group, but the ordinary
        // dependency declared by the registry must remain in dependencies.
        let nested = child(doc, "consumer", consumer, "adapter");
        if self.direct {
            assert_eq!(
                nested, adapter,
                "{path}: peer must use the workspace adapter"
            );
        } else {
            assert_eq!(
                doc["snapshots"][format!("consumer@{consumer}")]["dependencies"]["adapter"],
                nested,
                "{path}: ordinary consumer -> adapter dependency"
            );
        }
        for reference in [adapter, nested] {
            assert_eq!(
                child(doc, "adapter", reference, "host"),
                expected_host,
                "{path}: stale host in adapter@{reference}"
            );
        }
    }
}
