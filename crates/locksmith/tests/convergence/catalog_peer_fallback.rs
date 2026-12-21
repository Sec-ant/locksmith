use locksmith::{
    ConvergeOptions, Lockfile, RegistryMetadata, RegistryRequest, Value, WorkspaceConfig, converge,
};
use serde_json::json;
use sha2::{Digest, Sha256};

const INTEGRITY: &str = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";

fn source(version: &str, supplied: bool, nested: bool) -> (WorkspaceConfig, Value) {
    let alias = format!("npm:fork@{version}");
    let target = format!("fork@{version}");
    let reader = if nested {
        let digest = format!("{:x}", Sha256::digest(&target));
        format!("1.0.0({})", &digest[..32])
    } else if supplied {
        format!("1.0.0({target})")
    } else {
        "1.0.0".into()
    };
    let mut settings = json!({"autoInstallPeers":false,"catalog":{"engine":alias},"overrides":{"engine@*":"catalog:"},
            "peerDependencyRules":{"allowAny":["engine"]}});
    let mut doc = json!({"lockfileVersion":"9.0","settings":{"autoInstallPeers":false,"excludeLinksFromLockfile":false},
        "overrides":{"engine@*":alias},
        "importers":{".":{"devDependencies":{"reader":{"specifier":"1.0.0","version":reader}}}},
        "packages":{"reader@1.0.0":{"resolution":{"integrity":INTEGRITY}},(target.clone()):{"resolution":{"integrity":INTEGRITY}}},
        "snapshots":{(format!("reader@{reader}")):{"dependencies":{"engine":target}},(target.clone()):{}}});
    if supplied {
        doc["catalogs"] = json!({"default":{"engine":{"specifier":alias,"version":version}}});
        doc["importers"]["."]["devDependencies"]["engine"] =
            json!({"specifier":"catalog:","version":target});
        doc["packages"]["reader@1.0.0"]["peerDependencies"] = json!({"engine":"^5"});
        // The same reader is used directly and through a peer-forwarding parent.
        doc["importers"]["."]["devDependencies"]["bridge"] =
            json!({"specifier":"1.0.0","version":reader});
        doc["packages"]["bridge@1.0.0"] =
            json!({"resolution":{"integrity":INTEGRITY},"peerDependencies":{"engine":"^5"}});
        doc["snapshots"][format!("bridge@{reader}")] =
            json!({"dependencies":{"reader":reader,"engine":target}});
    }
    if nested {
        settings["peersSuffixMaxLength"] = 4.into();
        settings["resolvePeersFromWorkspaceRoot"] = true.into();
        doc["settings"]["peersSuffixMaxLength"] = 4.into();
        let mut consumer = doc["importers"]["."].take();
        let provider = consumer["devDependencies"]
            .as_object_mut()
            .unwrap()
            .remove("engine")
            .unwrap();
        doc["importers"]["."] = json!({"devDependencies":{"engine":provider}});
        consumer["devDependencies"]["ordinary-parent"] =
            json!({"specifier":"1.0.0","version":"1.0.0"});
        doc["importers"]["app"] = consumer;
        // Both aliases refer to the same published reader and receive one projected identity.
        doc["snapshots"][format!("bridge@{reader}")]["dependencies"]["reader-copy"] =
            format!("reader@{reader}").into();
        doc["packages"]["ordinary-parent@1.0.0"] = json!({"resolution":{"integrity":INTEGRITY}});
        doc["snapshots"]["ordinary-parent@1.0.0"] =
            json!({"dependencies":{"engine":target,"reader":reader}});
    }
    (
        WorkspaceConfig::from_pnpm_version(&settings, &"12.10.1".parse().unwrap()).unwrap(),
        doc,
    )
}

fn resolve(
    supplied: bool,
    change: impl FnOnce(&mut Value),
) -> Result<Lockfile, locksmith::LockfileError> {
    resolve_with(supplied, false, change)
}

fn resolve_with(
    supplied: bool,
    nested: bool,
    change: impl FnOnce(&mut Value),
) -> Result<Lockfile, locksmith::LockfileError> {
    let mut registry = RegistryMetadata::default();
    registry
        .insert(
            &RegistryRequest::Manifest {
                name: "reader".into(),
                version: "1.0.0".into(),
            },
            json!({"name":"reader","version":"1.0.0","peerDependencies":{"engine":"^5"},
               "dist":{"integrity":INTEGRITY,"tarball":"https://example.org/reader.tgz"}}),
            "https://example.org/",
            false,
        )
        .unwrap();
    registry.insert(
        &RegistryRequest::Manifest{name:"bridge".into(),version:"1.0.0".into()},
        json!({"name":"bridge","version":"1.0.0","dependencies":{"reader":"1.0.0"},"peerDependencies":{"engine":"^5"},
            "dist":{"integrity":INTEGRITY,"tarball":"https://example.org/bridge.tgz"}}),
        "https://example.org/",false,
    ).unwrap();
    if nested {
        registry.insert(&RegistryRequest::Manifest{name:"ordinary-parent".into(),version:"1.0.0".into()},
            json!({"name":"ordinary-parent","version":"1.0.0","dependencies":{"engine":"npm:fork@^1","reader":"1.0.0"},
                   "dist":{"integrity":INTEGRITY,"tarball":"https://example.org/ordinary-parent.tgz"}}),"https://example.org/",false).unwrap();
    }
    let (before, b) = source("1.1.0", supplied, nested);
    let (after, mut c) = source("1.3.0", supplied, nested);
    change(&mut c);
    converge(
        &Lockfile::parse(&b.to_string())?,
        &Lockfile::parse(&c.to_string())?,
        &[],
        ConvergeOptions {
            baseline_configuration: Some(&before),
            configuration: Some(&after),
            registry: Some(&registry),
            ..Default::default()
        },
    )
}

#[test]
fn a_native_promoted_alias_keeps_its_authored_peer_only_when_supplied() {
    for supplied in [true, false] {
        let lock = resolve(supplied, |_| {}).unwrap();
        let doc = lock.project().unwrap();
        let reader = if supplied {
            "reader@1.0.0(fork@1.3.0)"
        } else {
            "reader@1.0.0"
        };
        assert_eq!(
            doc["snapshots"][reader]["dependencies"]["engine"],
            "fork@1.3.0"
        );
        if supplied {
            assert_eq!(
                doc["importers"]["."]["devDependencies"]["reader"]["version"],
                "1.0.0(fork@1.3.0)"
            );
            assert_eq!(
                doc["snapshots"]["bridge@1.0.0(fork@1.3.0)"]["dependencies"]["reader"],
                "1.0.0(fork@1.3.0)"
            );
        }
        assert_eq!(
            doc["packages"]["reader@1.0.0"]["peerDependencies"]
                .get("engine")
                .and_then(Value::as_str),
            supplied.then_some("^5")
        );
    }
}

#[test]
fn a_promoted_peer_requires_its_real_range_artifact_binding_and_supplier() {
    let edits: [fn(&mut Value); 7] = [
        |doc| doc["packages"]["reader@1.0.0"]["peerDependencies"]["engine"] = json!("*"),
        |doc| {
            doc["packages"]["reader@1.0.0"]["peerDependenciesMeta"] =
                json!({"engine":{"optional":true}})
        },
        |doc| {
            doc["packages"]["reader@1.0.0"]["resolution"]["integrity"] =
                json!("sha256-ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=")
        },
        |doc| {
            doc["importers"]["."]["devDependencies"]
                .as_object_mut()
                .unwrap()
                .remove("engine");
        },
        |doc| {
            doc["packages"]["fork@1.2.0"] = json!({"resolution":{"integrity":INTEGRITY}});
            doc["snapshots"]["fork@1.2.0"] = json!({});
            doc["snapshots"]["reader@1.0.0(fork@1.3.0)"]["dependencies"]["engine"] =
                json!("fork@1.2.0");
        },
        |doc| {
            doc["packages"]["fork@1.2.0"] = json!({"resolution":{"integrity":INTEGRITY}});
            doc["snapshots"]["fork@1.2.0"] = json!({});
            doc["snapshots"]["bridge@1.0.0(fork@1.3.0)"]["dependencies"]["engine"] =
                json!("fork@1.2.0");
        },
        |doc| {
            doc["snapshots"]["reader@1.0.0(fork@1.3.0)"]["dependencies"]
                .as_object_mut()
                .unwrap()
                .remove("engine");
        },
    ];
    for edit in edits {
        assert!(resolve(true, edit).is_err());
    }
    assert!(
        resolve(
            false,
            |doc| doc["packages"]["reader@1.0.0"]["peerDependencies"] = json!({"engine":"^5"})
        )
        .is_err()
    );
}

#[test]
fn inherited_and_ordinary_suppliers_agree_for_an_opaque_reader() {
    let result = resolve_with(true, true, |_| {}).unwrap();
    let doc = result.project().unwrap();
    let chosen = doc["importers"]["app"]["devDependencies"]["reader"]["version"]
        .as_str()
        .unwrap();
    let digest = format!("{:x}", Sha256::digest("fork@1.3.0"));
    assert_eq!(chosen, format!("1.0.0({})", &digest[..32]));
    assert_eq!(
        doc["snapshots"][format!("reader@{chosen}")]["dependencies"]["engine"],
        "fork@1.3.0"
    );
    assert_eq!(
        doc["snapshots"][format!("bridge@{chosen}")]["dependencies"]["reader-copy"],
        format!("reader@{chosen}")
    );
}
