use super::super::{change, lock, parse};
use locksmith::converge;
use serde_json::json;
use sha2::{Digest, Sha256};

#[test]
fn a_retained_wrapper_shares_the_explicitly_upgraded_engine_in_its_new_peer_cycle() {
    const INTEGRITY: &str = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let project = |installed, independent| {
        let version = if installed { "2.0.0" } else { "1.0.0" };
        let wrapper = if installed {
            "1.0.0(suite@2.0.0)"
        } else {
            "1.0.0(suite@1.0.0(host@1.0.0))"
        };
        let suite = if installed {
            format!("{version}(host@1.0.0)(wrapper@{wrapper})")
        } else {
            format!("{version}(host@1.0.0)")
        };
        let engine = format!("{version}(suite@{suite})");
        let mut manifest = json!({"dependencies":{"suite":version,"engine":version,"wrapper":"1.0.0","host":"1.0.0"}});
        let mut doc = json!({
            "lockfileVersion":"9.0",
            "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "importers":{".":{"dependencies":{
                "suite":{"specifier":version,"version":suite},"engine":{"specifier":version,"version":engine},
                "wrapper":{"specifier":"1.0.0","version":wrapper},"host":{"specifier":"1.0.0","version":"1.0.0"}
            }}},
            "snapshots":{
                format!("wrapper@{wrapper}"):{"dependencies":{"engine":engine,"utility":"1.0.0"},"transitivePeerDependencies":["suite"]},
                format!("suite@{suite}"):{"dependencies":{"host":"1.0.0"}},
                format!("engine@{engine}"):{"dependencies":{"suite":suite}},
                "host@1.0.0":{},"utility@1.0.0":{}
            }
        });
        for release in [
            format!("engine@{version}"),
            format!("suite@{version}"),
            "wrapper@1.0.0".into(),
            "host@1.0.0".into(),
            "utility@1.0.0".into(),
        ] {
            doc["packages"][&release] = json!({"resolution":{"integrity":INTEGRITY}});
        }
        doc["packages"][format!("engine@{version}")]["peerDependencies"] = json!({"suite":"*"});
        doc["packages"][format!("suite@{version}")]["peerDependencies"] = json!({"host":"*"});
        if installed {
            doc["packages"][format!("suite@{version}")]["peerDependencies"]["wrapper"] = "*".into();
            doc["snapshots"][format!("suite@{suite}")]["dependencies"]["wrapper"] = wrapper.into();
        }
        if independent {
            manifest["dependencies"]["standalone"] = "*".into();
            doc["importers"]["."]["dependencies"]["standalone"] =
                json!({"specifier":"*","version":version});
            doc["packages"][format!("standalone@{version}")] =
                json!({"resolution":{"integrity":INTEGRITY}});
            doc["snapshots"][format!("standalone@{version}")] = json!({});
        }
        (doc, manifest)
    };
    let config =
        locksmith::WorkspaceConfig::from_pnpm_version(&json!({}), &"9.1.4".parse().unwrap())
            .unwrap();
    let options = locksmith::ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };
    for independent in [false, true] {
        let (original, before) = project(false, independent);
        let (candidate, after) = project(true, independent);
        let mut expected = candidate.clone();
        if independent {
            expected["importers"]["."]["dependencies"]["standalone"] =
                original["importers"]["."]["dependencies"]["standalone"].clone();
            for field in ["packages", "snapshots"] {
                expected[field]
                    .as_object_mut()
                    .unwrap()
                    .remove("standalone@2.0.0");
                expected[field]["standalone@1.0.0"] = original[field]["standalone@1.0.0"].clone();
            }
        }
        let changes = [change(".", &before, &after)];
        let base = parse(original);
        let native = parse(candidate.clone());
        let result = converge(&base, &native, &changes, options).unwrap();
        assert!(result.documents_equal(&parse(expected)));
        assert!(
            converge(&base, &result, &changes, options)
                .unwrap()
                .documents_equal(&result)
        );

        let mut repacked = candidate;
        repacked["packages"]["utility@1.0.0"]["resolution"]["integrity"] =
            "sha256-LPJNul+wow4m6DsqxbninhsWHlwfp0JecwQzYpOLmCQ=".into();
        assert!(converge(&base, &parse(repacked), &changes, options).is_err());
    }
}

#[test]
fn moving_the_host_of_a_recursively_spelled_peer_pair_requires_a_stable_assignment() {
    let project = |host: &str, release: &str| {
        let alpha = format!("{release}(bravo@{release}(alpha@{release}))(host@{host})");
        let bravo = format!("{release}(alpha@{release}(bravo@{release})(host@{host}))");
        let manifest = json!({"dependencies":{"alpha":"^1","bravo":"^1","host":host}});
        let importers = json!({".":{"dependencies":{
            "alpha":{"specifier":"^1","version":alpha},
            "bravo":{"specifier":"^1","version":bravo},
            "host":{"specifier":host,"version":host}
        }}});
        let snapshots = json!({
            format!("alpha@{alpha}"):{"dependencies":{"bravo":bravo,"host":host}},
            format!("bravo@{bravo}"):{"dependencies":{"alpha":alpha}},
            format!("host@{host}"):{}
        });
        let mut doc = lock(importers, snapshots).project().unwrap().clone();
        doc["packages"][format!("alpha@{release}")]["peerDependencies"] =
            json!({"bravo":"^1","host":"*"});
        doc["packages"][format!("bravo@{release}")]["peerDependencies"] = json!({"alpha":"^1"});
        let lock = parse(doc);
        lock.validate(Default::default()).unwrap();
        (lock, manifest)
    };
    let (base, before) = project("1.0.0", "1.0.0");
    let (installed, after) = project("2.0.0", "1.1.0");
    // Keeping both 1.0.0 releases would require rewriting their peer suffixes
    // around each other. Neither input records that pair under the new host.
    assert!(matches!(
        converge(&base, &installed, &[change(".", &before, &after)], Default::default()),
        Err(locksmith::LockfileError::ResolutionRequired { path, .. })
            if path == ["importers", "."]
    ));
}

#[test]
fn adding_a_reciprocal_peer_cycle_keeps_both_peer_edges_and_their_common_host() {
    for hashed in [false, true] {
        // pnpm shortens each member of a peer cycle to its release in the
        // other's identity. Its snapshot still refers to the concrete member.
        let pin = |peers: &str| {
            if hashed {
                format!("1.0.0({})", &format!("{:x}", Sha256::digest(peers))[..32])
            } else {
                format!("1.0.0({peers})")
            }
        };
        let make = |added| {
            let anchor = pin("host@1.0.0");
            let mut projects = json!({"stable":{"dependencies":{"anchor":{"specifier":"1.0.0","version":anchor}}},"feature":{}});
            let mut records = json!({"host@1.0.0":{},format!("anchor@{anchor}"):{"dependencies":{"host":"1.0.0"}}});
            if added {
                let suite = pin("host@2.0.0");
                let alpha = pin("bravo@1.0.0)(host@2.0.0");
                let bravo = pin("alpha@1.0.0)(host@2.0.0");
                projects["feature"]["dependencies"] =
                    json!({"suite":{"specifier":"1.0.0","version":suite}});
                records["host@2.0.0"] = json!({});
                records[format!("suite@{suite}")] = json!({"dependencies":{"alpha":alpha,"bravo":bravo},"transitivePeerDependencies":["host"]});
                records[format!("alpha@{alpha}")] =
                    json!({"dependencies":{"bravo":bravo,"host":"2.0.0"}});
                records[format!("bravo@{bravo}")] =
                    json!({"dependencies":{"alpha":alpha,"host":"2.0.0"}});
            }
            let mut doc = lock(projects, records).project().unwrap().clone();
            doc["packages"]["anchor@1.0.0"]["peerDependencies"] = json!({"host":"^1"});
            if hashed {
                doc["settings"] = json!({"autoInstallPeers":true,"excludeLinksFromLockfile":false,"peersSuffixMaxLength":4});
            }
            if added {
                for (consumer, peer) in [("alpha", "bravo"), ("bravo", "alpha")] {
                    doc["packages"][format!("{consumer}@1.0.0")]["peerDependencies"] =
                        json!({peer:"*","host":"*"});
                }
            }
            parse(doc)
        };
        let target = make(false);
        let installed = make(true);
        let before = json!({});
        let after = json!({"dependencies":{"suite":"1.0.0"}});
        let changes = [change("feature", &before, &after)];
        let result = converge(&target, &installed, &changes, Default::default()).unwrap();
        result.validate(Default::default()).unwrap();
        let doc = result.project().unwrap();
        let suite = doc["importers"]["feature"]["dependencies"]["suite"]["version"]
            .as_str()
            .unwrap();
        let children = &doc["snapshots"][format!("suite@{suite}")]["dependencies"];
        let alpha = children["alpha"].as_str().unwrap();
        let bravo = children["bravo"].as_str().unwrap();
        let from_alpha = &doc["snapshots"][format!("alpha@{alpha}")]["dependencies"];
        let from_bravo = &doc["snapshots"][format!("bravo@{bravo}")]["dependencies"];
        assert_eq!(from_alpha["bravo"], bravo);
        assert_eq!(from_bravo["alpha"], alpha);
        assert_eq!(from_alpha["host"].as_str().unwrap(), from_bravo["host"]);
        assert!(
            converge(&target, &result, &changes, Default::default())
                .unwrap()
                .documents_equal(&result)
        );
    }
}
