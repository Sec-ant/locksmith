mod completion;
mod native_group;
mod ordinary_suppliers;

use super::{BTreeMap, Lockfile, Value, change, converge, json, parse};

#[derive(Clone, Copy)]
enum Scope {
    Parent,
    Forwarded,
    Shadowed,
}

fn workspace(suite: &str, root_engine: bool, scope: Scope) -> (Lockfile, Value) {
    let host = |engine: &str| format!("1.0.0(engine@{engine})");
    let reader = "1.0.0(host@1.0.0)";
    let publication = json!({"resolution":{"integrity":"sha512-package"}});
    let mut doc = json!({
        "lockfileVersion":"9.0", "settings":{"dedupePeers":true},
        "importers":{
            ".":{"dependencies":{"suite":{"specifier":suite,"version":suite}}},
            "other":{"dependencies":{
                "host":{"specifier":"1.0.0","version":host("1.0.0")},
                "engine":{"specifier":"1.0.0","version":"1.0.0"}
            }}
        },
        "packages":{
            format!("suite@{suite}"):publication,
            "reader@1.0.0":{"resolution":publication["resolution"],"peerDependencies":{"host":"^1"}},
            "host@1.0.0":{"resolution":publication["resolution"],"peerDependencies":{"engine":"*"}},
            "engine@1.0.0":publication,format!("engine@{suite}"):publication
        },
        "snapshots":{
            format!("suite@{suite}"):{"dependencies":{"reader":reader,"host":host(suite),"engine":suite}},
            format!("reader@{reader}"):{"dependencies":{"host":host(suite)}},
            format!("host@{}",host("1.0.0")):{"dependencies":{"engine":"1.0.0"}},
            format!("host@{}",host(suite)):{"dependencies":{"engine":suite}},
            "engine@1.0.0":{},format!("engine@{suite}"):{}
        }
    });
    let mut manifest = json!({"dependencies":{"suite":suite}});
    let wrapper = match scope {
        Scope::Parent => None,
        Scope::Forwarded => Some((
            "1.0.0(host@1.0.0)",
            json!({"dependencies":{"reader":reader},"transitivePeerDependencies":["host"]}),
        )),
        Scope::Shadowed => {
            doc["snapshots"][format!("reader@{reader}")]["dependencies"]["host"] =
                host("1.0.0").into();
            Some((
                "1.0.0",
                json!({"dependencies":{"reader":reader,"host":host("1.0.0"),"engine":"1.0.0"}}),
            ))
        }
    };
    if let Some((pin, body)) = wrapper {
        let deps = &mut doc["snapshots"][format!("suite@{suite}")]["dependencies"];
        deps.as_object_mut().unwrap().remove("reader");
        deps["wrapper"] = pin.into();
        doc["packages"]["wrapper@1.0.0"] = publication.clone();
        doc["snapshots"][format!("wrapper@{pin}")] = body;
    }
    if root_engine {
        manifest["dependencies"]["engine"] = "3.0.0".into();
        doc["importers"]["."]["dependencies"]["engine"] =
            json!({"specifier":"3.0.0","version":"3.0.0"});
        doc["packages"]["engine@3.0.0"] = publication;
        doc["snapshots"]["engine@3.0.0"] = json!({});
    }
    (parse(doc), manifest)
}

#[test]
fn a_flat_peer_keeps_the_concrete_host_supplied_by_its_parent() {
    for (root_engine, scope) in [
        (false, Scope::Parent),
        (true, Scope::Parent),
        (true, Scope::Forwarded),
        (true, Scope::Shadowed),
    ] {
        let (base, before) = workspace("1.0.0", root_engine, scope);
        let (installed, after) = workspace("2.0.0", root_engine, scope);
        let edits = [change(".", &before, &after)];
        let result = converge(&base, &installed, &edits, Default::default()).unwrap();
        let config = locksmith::WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
        let manifests = BTreeMap::from([
            (".".into(), after.clone()),
            (
                "other".into(),
                json!({"dependencies":{"host":"1.0.0","engine":"1.0.0"}}),
            ),
        ]);
        let context = locksmith::MergeContext {
            target: locksmith::MergeTarget::Ours,
            configuration: &config,
            configurations: [&config; 3],
            manifests: &manifests,
            patches: &BTreeMap::new(),
            registry: None,
        };
        let merged = locksmith::merge(&base, &base, &installed, Some(&context)).unwrap();
        let reader = "reader@1.0.0(host@1.0.0)";
        let mut text_merge = installed.project().unwrap().clone();
        text_merge["snapshots"][reader] = base.project().unwrap()["snapshots"][reader].clone();
        let text_merge = parse(text_merge);
        let checked = context
            .resolve_candidate(&text_merge, [&base, &base, &installed], |_| Ok(None))
            .unwrap()
            .expect("candidate made from complete parent records");
        for output in [&result, &merged, &checked] {
            let snapshots = &output.project().unwrap()["snapshots"];
            let supplied = &snapshots["suite@2.0.0"]["dependencies"]["host"];
            assert_eq!(supplied, "1.0.0(engine@2.0.0)");
            let reader_host = &snapshots[reader]["dependencies"]["host"];
            if matches!(scope, Scope::Shadowed) {
                assert_eq!(
                    reader_host,
                    &snapshots["wrapper@1.0.0"]["dependencies"]["host"]
                );
                assert_eq!(reader_host, "1.0.0(engine@1.0.0)");
            } else {
                assert_eq!(reader_host, supplied);
            }
        }
        assert!(
            converge(&base, &result, &edits, Default::default())
                .unwrap()
                .documents_equal(&result)
        );
    }
}

#[test]
fn reconverging_a_restored_peer_preserves_the_installed_importer_order() {
    let (base, before) = workspace("1.0.0", true, Scope::Parent);
    let (installed, after) = workspace("2.0.0", true, Scope::Parent);
    let native = installed
        .to_yaml(locksmith::FormatOptions {
            canonical: true,
            ..Default::default()
        })
        .unwrap();
    let native = native.replace("\npackages:", "\n  added: {}\n\npackages:");
    let installed = Lockfile::parse(&native).unwrap();
    let empty = json!({});
    let changes = [
        change(".", &before, &after),
        locksmith::ManifestChange {
            importer: "added",
            before: None,
            after: Some(&empty),
        },
    ];
    let first = converge(&base, &installed, &changes, Default::default()).unwrap();
    assert!(first.documents_equal(&installed));
    let first = first.to_yaml(Default::default()).unwrap();
    assert_eq!(first, native);
    let second = converge(
        &base,
        &Lockfile::parse(&first).unwrap(),
        &changes,
        Default::default(),
    )
    .unwrap();
    assert_eq!(second.to_yaml(Default::default()).unwrap(), first);
}

fn adopted_workspace(version: &str) -> (Lockfile, Value) {
    let (lock, manifest) = workspace(version, true, Scope::Parent);
    let mut doc = lock.project().unwrap().clone();
    doc["packages"]["side@1.0.0"] = doc["packages"]["engine@1.0.0"].clone();
    doc["snapshots"]["side@1.0.0"] = json!({"dependencies":{
        "host":"1.0.0(engine@1.0.0)", "reader":"1.0.0(host@1.0.0)", "engine":"1.0.0"
    }});
    doc["importers"]["other"]["dependencies"]["side"] =
        json!({"specifier":"1.0.0","version":"1.0.0"});
    (parse(doc), manifest)
}

#[test]
fn an_adopted_parent_keeps_its_local_peer_when_another_parent_used_an_independent_instance() {
    let (base, before) = adopted_workspace("1.0.0");
    let (native, after) = adopted_workspace("2.0.0");
    let edits = [change(".", &before, &after)];
    let result = converge(&base, &native, &edits, Default::default()).unwrap();
    let snapshots = &result.project().unwrap()["snapshots"];
    let reader = &snapshots["reader@1.0.0(host@1.0.0)"]["dependencies"]["host"];
    assert_eq!(reader, &snapshots["suite@2.0.0"]["dependencies"]["host"]);
    assert_eq!(reader, "1.0.0(engine@2.0.0)");
    assert_eq!(
        snapshots["side@1.0.0"]["dependencies"]["host"],
        "1.0.0(engine@1.0.0)"
    );
    assert!(
        converge(&base, &result, &edits, Default::default())
            .unwrap()
            .documents_equal(&result)
    );

    let mut with_orphan = native.project().unwrap().clone();
    with_orphan["packages"]["retired@1.0.0"] = json!({"resolution":{"integrity":"sha512-retired"}});
    with_orphan["snapshots"]["retired@1.0.0"] = json!({});
    let config = locksmith::WorkspaceConfig::from_pnpm(&json!({"dedupePeers": true})).unwrap();
    let pruned = converge(
        &base,
        &parse(with_orphan),
        &edits,
        locksmith::ConvergeOptions {
            configuration: Some(&config),
            no_orphans: true,
            ..Default::default()
        },
    )
    .unwrap();
    pruned
        .validate(locksmith::ValidateOptions {
            no_orphans: true,
            ..Default::default()
        })
        .unwrap();
    let snapshots = &pruned.project().unwrap()["snapshots"];
    assert!(snapshots.get("retired@1.0.0").is_none());
    assert_eq!(
        snapshots["reader@1.0.0(host@1.0.0)"]["dependencies"]["host"],
        *reader
    );
}

#[test]
fn a_new_sdk_can_supply_a_forwarded_peer_previously_supplied_by_the_workspace() {
    let (base, _) = workspace("1.0.0", false, Scope::Forwarded);
    let mut old = base.project().unwrap().clone();
    old["importers"]["."]["dependencies"] = json!({
        "wrapper":{"specifier":"1.0.0","version":"1.0.0(host@1.0.0)"},
        "host":{"specifier":"1.0.0","version":"1.0.0(engine@1.0.0)"},
        "engine":{"specifier":"1.0.0","version":"1.0.0"}
    });
    let old = parse(old);
    let (incoming, after) = workspace("2.0.0", true, Scope::Forwarded);
    let config = locksmith::WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
    let manifests = BTreeMap::from([
        (".".into(), after),
        (
            "other".into(),
            json!({"dependencies":{"host":"1.0.0","engine":"1.0.0"}}),
        ),
    ]);
    let context = locksmith::MergeContext {
        target: locksmith::MergeTarget::Ours,
        configuration: &config,
        configurations: [&config; 3],
        manifests: &manifests,
        patches: &BTreeMap::new(),
        registry: None,
    };
    let result = locksmith::merge(&old, &old, &incoming, Some(&context)).unwrap();
    let snapshots = &result.project().unwrap()["snapshots"];
    assert_eq!(
        snapshots["suite@2.0.0"]["dependencies"]["host"],
        "1.0.0(engine@2.0.0)"
    );
    assert_eq!(
        snapshots["reader@1.0.0(host@1.0.0)"]["dependencies"]["host"],
        snapshots["suite@2.0.0"]["dependencies"]["host"]
    );
}

fn required_protocol_workspace(suite: &str) -> (Lockfile, Value) {
    let (lock, manifest) = workspace(suite, true, Scope::Parent);
    let mut doc = lock.project().unwrap().clone();
    doc["packages"]["host@1.0.0"]["peerDependencies"]["protocol"] = "1.0.0".into();
    for engine in ["1.0.0", "2.0.0"] {
        let old = format!("1.0.0(engine@{engine})");
        let Some(mut host) = doc["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove(&format!("host@{old}"))
        else {
            continue;
        };
        let concrete = format!("{old}(protocol@{engine})");
        host["dependencies"]["protocol"] = engine.into();
        doc["snapshots"][format!("host@{concrete}")] = host;
        doc["packages"][format!("protocol@{engine}")] =
            doc["packages"][format!("engine@{engine}")].clone();
        doc["snapshots"][format!("protocol@{engine}")] = json!({});
        for body in doc["snapshots"].as_object_mut().unwrap().values_mut() {
            if body["dependencies"]["host"] == old {
                body["dependencies"]["host"] = concrete.clone().into();
            }
        }
        if engine == "1.0.0" {
            doc["importers"]["other"]["dependencies"]["host"]["version"] = concrete.into();
        }
    }
    doc["snapshots"][format!("suite@{suite}")]["dependencies"]["protocol"] = suite.into();
    (parse(doc), manifest)
}

#[test]
fn sharing_a_local_host_cannot_break_a_required_peer_of_that_host() {
    let (base, _) = required_protocol_workspace("1.0.0");
    let (incoming, after) = required_protocol_workspace("2.0.0");
    let config = locksmith::WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
    let manifests = BTreeMap::from([
        (".".into(), after),
        (
            "other".into(),
            json!({"dependencies":{"host":"1.0.0","engine":"1.0.0"}}),
        ),
    ]);
    let context = locksmith::MergeContext {
        target: locksmith::MergeTarget::Ours,
        configuration: &config,
        configurations: [&config; 3],
        manifests: &manifests,
        patches: &BTreeMap::new(),
        registry: None,
    };
    let merged = locksmith::merge(&base, &base, &incoming, Some(&context)).unwrap();
    let snapshots = &merged.project().unwrap()["snapshots"];
    let reader_host = snapshots["reader@1.0.0(host@1.0.0)"]["dependencies"]["host"]
        .as_str()
        .unwrap();
    assert_eq!(
        snapshots[format!("host@{reader_host}")]["dependencies"]["protocol"],
        "1.0.0"
    );
}

fn complete_parent(version: &str, change_marker: bool) -> Lockfile {
    let (lock, _) = required_protocol_workspace(version);
    let mut doc = lock.project().unwrap().clone();
    doc["settings"]["autoInstallPeers"] = false.into();
    let mut owner = doc["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove(&format!("suite@{version}"))
        .unwrap();
    let deps = owner["dependencies"].as_object_mut().unwrap();
    // The suite supplies host. The host's own protocol is fixed by its
    // complete installed instance, independently of the suite's release.
    deps.remove("engine");
    deps.remove("protocol");
    let marker = if change_marker { version } else { "1.0.0" };
    deps.insert("marker".into(), marker.into());
    doc["packages"][format!("marker@{marker}")] = doc["packages"]["engine@1.0.0"].clone();
    doc["snapshots"][format!("marker@{marker}")] = json!({});
    doc["snapshots"]["suite@1.0.0"] = owner;
    let package = doc["packages"]
        .as_object_mut()
        .unwrap()
        .remove(&format!("suite@{version}"))
        .unwrap();
    doc["packages"]["suite@1.0.0"] = package;
    doc["importers"]["."]["dependencies"]["suite"] = json!({"specifier":"1.0.0","version":"1.0.0"});
    parse(doc)
}

fn resolve_parent(good: &Lockfile, installed: &Lockfile, mixed: &Lockfile) -> Lockfile {
    let config = locksmith::WorkspaceConfig::from_pnpm(
        &json!({"dedupePeers":true,"autoInstallPeers":false}),
    )
    .unwrap();
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"dependencies":{"suite":"1.0.0","engine":"3.0.0"}}),
        ),
        (
            "other".into(),
            json!({"dependencies":{"host":"1.0.0","engine":"1.0.0"}}),
        ),
    ]);
    let context = locksmith::MergeContext {
        target: locksmith::MergeTarget::Ours,
        configuration: &config,
        configurations: [&config; 3],
        manifests: &manifests,
        patches: &BTreeMap::new(),
        registry: None,
    };
    context
        .resolve_candidate(mixed, [good, good, installed], |_| Ok(None))
        .unwrap()
        .expect("whole input records")
        .into_owned()
}

#[test]
fn a_complete_parent_record_can_reunite_consumers_on_the_host_with_valid_peers() {
    let name = "reader@1.0.0(host@1.0.0)";
    for change_marker in [false, true] {
        let good = complete_parent("1.0.0", change_marker);
        let installed = complete_parent("2.0.0", change_marker);
        let mut mixed = installed.project().unwrap().clone();
        mixed["snapshots"][name] = good.project().unwrap()["snapshots"][name].clone();
        let mixed = parse(mixed);
        let resolved = resolve_parent(&good, &installed, &mixed);
        let snapshots = &resolved.project().unwrap()["snapshots"];
        let consumer = &snapshots[name]["dependencies"]["host"];
        let loaded = format!("host@{}", consumer.as_str().unwrap());
        assert_eq!(snapshots[loaded]["dependencies"]["protocol"], "1.0.0");
        let witness = if change_marker { &installed } else { &good };
        assert_eq!(
            snapshots["suite@1.0.0"],
            witness.project().unwrap()["snapshots"]["suite@1.0.0"]
        );
        if !change_marker {
            assert_eq!(consumer, &snapshots["suite@1.0.0"]["dependencies"]["host"]);
        }
    }
}
