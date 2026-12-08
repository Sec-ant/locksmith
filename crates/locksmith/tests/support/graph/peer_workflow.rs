use super::peers::{PeerEdit, version};
use locksmith::{ConvergeOptions, Lockfile, WorkspaceConfig, converge};
use serde_json::json;

impl PeerEdit {
    /// Each importer supplies its own host. The generated workspaces either
    /// share a global override or apply the given patch to all host versions.
    pub fn lock(&self, hosts: &[u8], leaf_minor: u8, patch: Option<&str>) -> Lockfile {
        let leaf = version(leaf_minor);
        let mut doc = json!({
            "lockfileVersion":"9.0", "importers":{}, "packages":{},
            "snapshots":{format!("leaf@{leaf}"): {}},
        });
        if let Some(hash) = patch {
            doc["patchedDependencies"] = json!({"host":{"path":"host.patch","hash":hash}});
        } else {
            doc["overrides"] = json!({"host":version(hosts[0])});
        }
        if self.catalog {
            doc["catalogs"] =
                json!({"default":{"consumer":{"specifier":"1.0.0","version":"1.0.0"}}});
        }
        for package in self.registry() {
            let name = package["name"].as_str().unwrap();
            let release = package["version"].as_str().unwrap();
            if (name == "host" && !hosts.iter().any(|&i| version(i) == release))
                || (name == "leaf" && release != leaf)
            {
                continue;
            }
            let key = format!("{name}@{release}");
            let mut record = json!({"resolution":{"integrity":format!("sha512-{name}-{release}")}});
            for field in ["peerDependencies", "peerDependenciesMeta"] {
                if let Some(value) = package.get(field) {
                    record[field] = value.clone();
                }
            }
            doc["packages"][key] = record;
        }
        assert_eq!(hosts.len(), usize::from(self.workspaces));
        for ((path, manifest), &minor) in self.manifests().into_iter().zip(hosts) {
            let release = version(minor);
            let host = patch.map_or_else(
                || release.clone(),
                |hash| format!("{release}(patch_hash={hash})"),
            );
            let adapter = format!("1.0.0(host@{host})");
            let consumer = if self.direct {
                format!("1.0.0(adapter@{adapter})")
            } else {
                format!("1.0.0(host@{host})")
            };
            doc["snapshots"][format!("host@{host}")] = json!({});
            doc["snapshots"][format!("adapter@{adapter}")] = json!({"dependencies":{"host":host}});
            let mut body = json!({"dependencies":{"adapter":adapter}});
            if !self.direct {
                body["transitivePeerDependencies"] = json!(["host"]);
            }
            doc["snapshots"][format!("consumer@{consumer}")] = body;
            let deps = &manifest["dependencies"];
            let specifier = if patch.is_some() { "*" } else { &release };
            doc["importers"][path] = json!({"dependencies":{
                "host":{"specifier":specifier,"version":host},
                "leaf":{"specifier":deps["leaf"],"version":leaf},
                "adapter":{"specifier":deps["adapter"],"version":adapter},
                "consumer":{"specifier":deps["consumer"],"version":consumer}
            }});
        }
        Lockfile::parse(&doc.to_string()).unwrap()
    }
}

pub fn check_peer_edit(case: &PeerEdit) {
    let n = usize::from(case.workspaces);
    let baseline = case.lock(&vec![case.before; n], 0, None);
    let candidate = case.lock(&vec![case.after; n], 2, None);
    let before = WorkspaceConfig::from_pnpm(&case.configuration(case.before)).unwrap();
    let after = WorkspaceConfig::from_pnpm(&case.configuration(case.after)).unwrap();
    let options = ConvergeOptions {
        baseline_configuration: Some(&before),
        configuration: Some(&after),
        ..Default::default()
    };
    let out = converge(&baseline, &candidate, &[], options).unwrap();
    out.validate_workspace(
        &case.manifests(),
        &Default::default(),
        &after,
        &Default::default(),
        Default::default(),
        |_| Ok(None),
    )
    .unwrap();
    case.assert_peer_instances(candidate.project().unwrap(), out.project().unwrap());
    case.assert_bindings(out.project().unwrap(), case.after, "1.0.0");
    let again = converge(&baseline, &out, &[], options).unwrap();
    assert_eq!(again.project(), out.project());
    let unchanged_config = ConvergeOptions {
        baseline_configuration: Some(&after),
        ..options
    };
    let again = converge(&out, &candidate, &[], unchanged_config).unwrap();
    assert_eq!(again.project(), out.project());
}
