use super::{BTreeMap, Lockfile, LockfileError, RepairContext, WorkspaceConfig, json, repair};

#[test]
fn v13_missing_injected_alias_needs_a_matching_parent_directory() {
    let mut doc = json!({
        "lockfileVersion":"13.0",
        "projects":{".":{}, "lib":{}, "app":{"dependencies":{
            "choice":{"specifier":"workspace:lib@^1","injected":true}
        }}},
        "packages":{"lib@file:lib":{}}
    });
    let parent = Lockfile::parse(&doc.to_string()).unwrap();
    doc["packages"] = json!({"lib@file:elsewhere":{}});
    let wrong = Lockfile::parse(&doc.to_string()).unwrap();
    doc["packages"] = json!({});
    let damaged = doc.to_string();
    assert!(Lockfile::parse(&damaged).is_err());

    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"}}),
        &"12.31.0".parse().unwrap(),
    )
    .unwrap();
    let manifests = BTreeMap::from([
        (".".into(), json!({})),
        ("lib".into(), json!({"name":"lib","version":"1.0.0"})),
        (
            "app".into(),
            json!({"dependencies":{"choice":"workspace:lib@^1"},
            "dependenciesMeta":{"choice":{"injected":true}}}),
        ),
    ]);
    let run = |parents: &[&Lockfile]| {
        repair(
            &damaged,
            &RepairContext {
                manifests: &manifests,
                configuration: &config,
                patches: &BTreeMap::new(),
                parents: &parents.iter().map(|&p| (p, &config)).collect::<Vec<_>>(),
                registry: None,
                no_orphans: false,
            },
        )
    };
    for parents in [
        vec![&parent],
        vec![&wrong, &parent],
        vec![&parent, &wrong, &parent],
    ] {
        assert!(run(&parents).unwrap().documents_equal(&parent));
    }
    for parents in [vec![], vec![&wrong]] {
        assert!(
            matches!(run(&parents), Err(LockfileError::ResolutionRequired {path, ..})
            if path == ["importers","app","dependencies","choice"])
        );
    }
}

#[test]
fn missing_injected_pins_require_agreement_after_matching_the_peer_selector() {
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"}}),
        &"12.31.0".parse().unwrap(),
    )
    .unwrap();
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"dependencies":{"lib":"workspace:*"},"dependenciesMeta":{"lib":{"injected":true}}}),
        ),
        ("lib".into(), json!({"name":"lib","version":"1.0.0"})),
    ]);
    let mut doc = json!({
        "lockfileVersion":"13.0", "projects":{
            ".":{"dependencies":{"lib":{"specifier":"workspace:*","injected":true}}},"lib":{}
        }
    });
    let parse = |doc: &serde_json::Value| Lockfile::parse(&doc.to_string()).unwrap();
    let with_host = |host: &str| {
        let mut witness = doc.clone();
        witness["packages"] = json!({
            "lib@file:lib":{"peerDependencies":{"host":{"specifier":"*","version":host}}},
            format!("host@{host}"):{"integrity":"sha512-host"}
        });
        parse(&witness)
    };
    let a = with_host("1.0.0");
    let b = with_host("2.0.0");
    let empty = parse(&json!({"lockfileVersion":"13.0","projects":{".":{}}}));
    let explicit = |pin: &str| {
        let mut source = doc.clone();
        source["projects"]["."]["dependencies"]["lib"]["version"] = pin.into();
        parse(&source)
    };
    let linked = explicit("link:lib");
    let dangling = explicit("file:lib");
    let run = |doc: &serde_json::Value, parents: &[&Lockfile]| {
        repair(
            &doc.to_string(),
            &RepairContext {
                manifests: &manifests,
                configuration: &config,
                patches: &BTreeMap::new(),
                parents: &parents.iter().map(|&p| (p, &config)).collect::<Vec<_>>(),
                registry: None,
                no_orphans: false,
            },
        )
    };
    for parents in [[&a, &b], [&b, &a]] {
        assert!(
            matches!(run(&doc,&parents),Err(LockfileError::ResolutionRequired{path,request:None,..})
            if path==["importers",".","dependencies","lib"])
        );
    }
    doc["projects"]["."]["dependencies"]["lib"]["with"] = json!({"host":"1.0.0"});
    let recovered = run(&doc, &[&empty, &linked, &dangling, &b, &a]).unwrap();
    assert!(recovered.documents_equal(&a));
    assert!(run(&doc, &[&b]).is_err());
}
