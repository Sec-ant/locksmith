use super::{Value, adopted_workspace, change, converge, json, parse};

fn keeper_workspace(suite: &str) -> (Value, Value) {
    let (lock, manifest) = adopted_workspace(suite);
    let mut doc = lock.project().unwrap().clone();
    let release = doc["packages"]["engine@1.0.0"].clone();
    for name in ["keeper@1.0.0", "tool@1.0.0", "extra@1.0.0"] {
        doc["packages"][name] = release.clone();
    }
    doc["packages"]["tool@1.0.0"]["peerDependencies"] = json!({"engine":"*"});
    doc["importers"]["backup"] =
        json!({"dependencies":{"keeper":{"specifier":"1.0.0","version":"1.0.0"}}});
    doc["snapshots"]["keeper@1.0.0"] = json!({
        "dependencies":{"engine":"1.0.0","tool":"1.0.0(engine@1.0.0)"},
        "optionalDependencies":{"extra":"1.0.0"}
    });
    doc["snapshots"]["tool@1.0.0(engine@1.0.0)"] = json!({"dependencies":{"engine":"1.0.0"}});
    doc["snapshots"]["extra@1.0.0"] = json!({"optional":true});
    (doc, manifest)
}

fn damaged_keeper() -> (Value, Value) {
    let (mut native, after) = keeper_workspace("2.0.0");
    native["snapshots"]["keeper@1.0.0"]["dependencies"]["tool"] = "1.0.0(engine@9.0.0)".into();
    native["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("extra@1.0.0");
    (native, after)
}

#[test]
fn recovering_an_adopted_peer_completes_independent_dangling_snapshot_edges() {
    let (base, before) = keeper_workspace("1.0.0");
    let (native, after) = damaged_keeper();
    let (base, native) = (parse(base), parse(native));
    let edits = [change(".", &before, &after)];
    for no_orphans in [false, true] {
        let options = locksmith::ConvergeOptions {
            no_orphans,
            ..Default::default()
        };
        let result = converge(&base, &native, &edits, options).unwrap();
        let snapshots = &result.project().unwrap()["snapshots"];
        let reader = &snapshots["reader@1.0.0(host@1.0.0)"]["dependencies"]["host"];
        assert_eq!(reader, &snapshots["suite@2.0.0"]["dependencies"]["host"]);
        assert_eq!(reader, "1.0.0(engine@2.0.0)");
        assert_eq!(
            snapshots["side@1.0.0"]["dependencies"]["host"],
            "1.0.0(engine@1.0.0)"
        );
        assert_eq!(
            snapshots["keeper@1.0.0"]["dependencies"]["tool"],
            "1.0.0(engine@1.0.0)"
        );
        assert_eq!(snapshots["extra@1.0.0"], json!({"optional":true}));
        assert!(
            converge(&base, &result, &edits, options)
                .unwrap()
                .documents_equal(&result)
        );
    }
}

#[test]
fn a_missing_snapshot_can_expose_another_exact_witnessed_dependency() {
    let (mut base, before) = keeper_workspace("1.0.0");
    let (mut native, after) = damaged_keeper();
    for doc in [&mut base, &mut native] {
        doc["packages"]["extra-leaf@1.0.0"] = doc["packages"]["extra@1.0.0"].clone();
    }
    base["snapshots"]["extra@1.0.0"]["dependencies"] = json!({"extra-leaf":"1.0.0"});
    base["snapshots"]["extra-leaf@1.0.0"] = json!({"optional":true});
    let edits = [change(".", &before, &after)];
    let result = converge(&parse(base), &parse(native), &edits, Default::default()).unwrap();
    assert_eq!(
        result.project().unwrap()["snapshots"]["extra-leaf@1.0.0"],
        json!({"optional":true})
    );
}

#[test]
fn a_dangling_ordinary_reference_requires_the_original_parent_target_and_scope() {
    let (base, before) = keeper_workspace("1.0.0");
    let (native, after) = damaged_keeper();
    let edits = [change(".", &before, &after)];
    let rejects = |base: Value, native: Value| {
        let error = converge(&parse(base), &parse(native), &edits, Default::default())
            .expect_err("a changed or ambiguous witness must prevent recovery");
        assert!(
            matches!(
                error,
                locksmith::LockfileError::InvalidGraph(_) | locksmith::LockfileError::Conflicts(_)
            ),
            "{error}"
        );
    };
    let keeper = "keeper@1.0.0";
    let mut another_field = native.clone();
    another_field["snapshots"][keeper]["optional"] = true.into();
    rejects(base.clone(), another_field);

    let mut another_artifact = native.clone();
    another_artifact["packages"]["tool@1.0.0"]["resolution"]["integrity"] = "sha512-another".into();
    rejects(base.clone(), another_artifact);

    let mut unwitnessed_descendant = native.clone();
    unwitnessed_descendant["packages"]
        .as_object_mut()
        .unwrap()
        .remove("extra@1.0.0");
    rejects(base.clone(), unwitnessed_descendant);

    let mut another_release = native.clone();
    another_release["snapshots"][keeper]["dependencies"]["tool"] = "2.0.0(engine@1.0.0)".into();
    rejects(base.clone(), another_release);

    let mut competing = base.clone();
    competing["packages"]["engine@9.0.0"] = competing["packages"]["engine@1.0.0"].clone();
    competing["snapshots"]["engine@9.0.0"] = json!({});
    competing["snapshots"]["tool@1.0.0(engine@9.0.0)"] = json!({"dependencies":{"engine":"9.0.0"}});
    rejects(competing, native.clone());

    let (mut before_peer, mut after_peer) = (base.clone(), native.clone());
    for doc in [&mut before_peer, &mut after_peer] {
        doc["packages"][keeper]["peerDependencies"] = json!({"tool":"^1"});
    }
    rejects(before_peer, after_peer);

    // Here the supplier is one level above keeper. Its changed binding
    // genuinely accounts for the new context requested by the missing edge.
    let (mut before_scope, mut after_scope) = (base, native);
    for (doc, provider) in [(&mut before_scope, "1.0.0"), (&mut after_scope, "3.0.0")] {
        doc["snapshots"][keeper]["dependencies"]
            .as_object_mut()
            .unwrap()
            .remove("engine");
        doc["snapshots"][keeper]["transitivePeerDependencies"] = json!(["engine"]);
        doc["importers"]["backup"]["dependencies"]["engine"] =
            json!({"specifier":"*","version":provider});
    }
    after_scope["snapshots"][keeper]["dependencies"]["tool"] = "1.0.0(engine@3.0.0)".into();
    rejects(before_scope, after_scope);
}

#[test]
fn a_damaged_context_can_only_recover_the_same_named_set_of_peers() {
    let (base, before) = keeper_workspace("1.0.0");
    let (native, after) = damaged_keeper();
    let edits = [change(".", &before, &after)];
    let base = parse(base);
    for absent in [
        "1.0.0(other@9.0.0)",
        "1.0.0(7e8a85446507c83e72aecdedfc7feb23)",
    ] {
        let mut lock = native.clone();
        lock["snapshots"]["keeper@1.0.0"]["dependencies"]["tool"] = absent.into();
        assert!(converge(&base, &parse(lock), &edits, Default::default()).is_err());
    }
}

#[test]
fn a_repaired_peer_context_preserves_its_different_enclosing_suppliers() {
    let (mut base, before) = keeper_workspace("1.0.0");
    let (mut native, after) = damaged_keeper();
    let keeper = "keeper@1.0.0";
    for doc in [&mut base, &mut native] {
        let pin = json!({"specifier":"1.0.0","version":"1.0.0"});
        doc["snapshots"][keeper]["dependencies"]
            .as_object_mut()
            .unwrap()
            .remove("engine");
        doc["snapshots"][keeper]["transitivePeerDependencies"] = json!(["engine"]);
        // The nested engine supplies itself. The two workspaces reach keeper
        // through a dependency cycle, with a local engine or none at all.
        doc["snapshots"]["engine@1.0.0"]["dependencies"] = json!({"keeper":"1.0.0"});
        doc["snapshots"][keeper]["dependencies"]["wrapper"] = "1.0.0".into();
        doc["packages"]["wrapper@1.0.0"] = doc["packages"][keeper].clone();
        doc["snapshots"]["wrapper@1.0.0"] = json!({"dependencies":{"keeper":"1.0.0"}});
        doc["importers"]["backup"]["dependencies"]["engine"] =
            json!({"specifier":"workspace:*","version":"link:../local-engine"});
        doc["importers"]["local-engine"] = json!({});
        doc["importers"]["unbound"] = json!({"dependencies":{"keeper":pin}});
    }
    let config = locksmith::WorkspaceConfig::from_pnpm(
        &json!({"dedupePeers":true,"resolvePeersFromWorkspaceRoot":false}),
    )
    .unwrap();
    let edits = [change(".", &before, &after)];
    let result = converge(
        &parse(base),
        &parse(native),
        &edits,
        locksmith::ConvergeOptions {
            configuration: Some(&config),
            ..Default::default()
        },
    )
    .unwrap();
    let doc = result.project().unwrap();
    assert_eq!(
        doc["snapshots"][keeper]["dependencies"]["tool"],
        "1.0.0(engine@1.0.0)"
    );
    assert_eq!(
        doc["importers"]["backup"]["dependencies"]["engine"]["version"],
        "link:../local-engine"
    );
    assert!(
        doc["importers"]["unbound"]["dependencies"]
            .get("engine")
            .is_none()
    );
}

#[test]
fn completing_dangling_edges_rechecks_the_hook_processed_publications() {
    use locksmith::{
        ConvergeOptions, FileRoots, RegistryMetadata, RegistryRequest,
        converge_in_with_read_package,
    };
    const INTEGRITY: &str = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let (mut base, mut before) = keeper_workspace("1.0.0");
    let (mut native, mut after) = damaged_keeper();
    // Both consumers see a transitive peer. The native readPackage witness
    // must authorize every independently repaired record in the installed graph.
    for manifest in [&mut before, &mut after] {
        manifest["dependencies"]
            .as_object_mut()
            .unwrap()
            .remove("engine");
    }
    for doc in [&mut base, &mut native] {
        doc["importers"]["."]["dependencies"]
            .as_object_mut()
            .unwrap()
            .remove("engine");
        for key in ["host", "engine"] {
            doc["importers"]["other"]["dependencies"]
                .as_object_mut()
                .unwrap()
                .remove(key);
        }
        for key in ["keeper@1.0.0", "extra@1.0.0"] {
            doc["packages"][key]["resolution"]["integrity"] = INTEGRITY.into();
        }
    }
    let (base, native) = (parse(base), parse(native));
    let edits = [change(".", &before, &after)];
    let config = locksmith::WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
    let run = |registry| {
        converge_in_with_read_package(
            FileRoots {
                lockfile_dir: std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
                home_dir: None,
            },
            &base,
            &native,
            &edits,
            ConvergeOptions {
                configuration: Some(&config),
                registry,
                ..Default::default()
            },
        )
    };
    let mut registry = RegistryMetadata::for_pnpmfile();
    for (name, deps, optional) in [
        (
            "keeper",
            json!({"engine":"1.0.0","tool":"1.0.0"}),
            json!({"extra":"1.0.0"}),
        ),
        ("extra", json!({}), json!({})),
    ] {
        registry.insert(&RegistryRequest::Manifest{name:name.into(),version:"1.0.0".into()},
            json!({"name":name,"version":"1.0.0","dependencies":deps,"optionalDependencies":optional,
                "dist":{"integrity":INTEGRITY,"tarball":format!("https://registry.example/{name}/-/{name}-1.0.0.tgz")}}),
            "https://registry.example/",false).unwrap();
    }
    assert!(run(None).is_err());
    let result = run(Some(&registry)).unwrap();
    assert_eq!(
        result.project().unwrap()["snapshots"]["keeper@1.0.0"]["dependencies"]["tool"],
        "1.0.0(engine@1.0.0)"
    );
}

#[test]
fn an_unrelated_malformed_snapshot_still_prevents_installed_recovery() {
    let (base, before) = keeper_workspace("1.0.0");
    let (mut native, after) = damaged_keeper();
    native["snapshots"]["unidentified@1.0.0"] = json!({});
    let edits = [change(".", &before, &after)];
    let result = converge(
        &parse(base),
        &parse(native),
        &edits,
        locksmith::ConvergeOptions {
            no_orphans: true,
            ..Default::default()
        },
    );
    assert!(
        matches!(result, Err(locksmith::LockfileError::InvalidGraph(_))),
        "{result:?}"
    );
}

#[test]
fn restoring_one_dangling_context_keeps_an_independent_valid_snapshot() {
    let (base, before) = keeper_workspace("1.0.0");
    let (mut native, after) = damaged_keeper();
    native["snapshots"]["extra@1.0.0"] = json!({"optional":true});
    let result = converge(
        &parse(base),
        &parse(native),
        &[change(".", &before, &after)],
        Default::default(),
    )
    .unwrap();
    let snapshots = &result.project().unwrap()["snapshots"];
    assert_eq!(
        snapshots["keeper@1.0.0"]["dependencies"]["tool"],
        "1.0.0(engine@1.0.0)"
    );
    assert_eq!(snapshots["extra@1.0.0"], json!({"optional":true}));
}

#[test]
fn recovery_requires_a_source_for_dangling_edges_of_unreachable_parents_too() {
    let (base, before) = keeper_workspace("1.0.0");
    let (mut native, after) = damaged_keeper();
    native["packages"]["detached@1.0.0"] = native["packages"]["keeper@1.0.0"].clone();
    native["snapshots"]["detached@1.0.0"] = json!({"dependencies":{"unknown":"1.0.0"}});
    let result = converge(
        &parse(base),
        &parse(native),
        &[change(".", &before, &after)],
        Default::default(),
    );
    assert!(matches!(
        result,
        Err(locksmith::LockfileError::InvalidGraph(_))
    ));
}

#[test]
fn completing_an_exact_snapshot_keeps_the_identity_of_other_registry_aliases() {
    let (mut base, before) = keeper_workspace("1.0.0");
    let (mut native, after) = damaged_keeper();
    // The added named spelling would take precedence over the full key
    // selected by the separate consumer in the installed input.
    let exact = "nested@child@1.0.0";
    for doc in [&mut base, &mut native] {
        doc["snapshots"]["keeper@1.0.0"]["optionalDependencies"]["extra"] = exact.into();
        doc["packages"][exact] = doc["packages"]["extra@1.0.0"].clone();
        doc["packages"]
            .as_object_mut()
            .unwrap()
            .remove("extra@1.0.0");
        doc["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove("extra@1.0.0");
    }
    base["snapshots"][exact] = json!({"optional":true});
    for key in ["separate@1.0.0", "child@1.0.0"] {
        native["packages"][key] = native["packages"][exact].clone();
    }
    native["snapshots"]["separate@1.0.0"] = json!({"dependencies":{"nested":"child@1.0.0"}});
    native["snapshots"]["child@1.0.0"] = json!({});
    let result = converge(
        &parse(base),
        &parse(native),
        &[change(".", &before, &after)],
        Default::default(),
    );
    assert!(matches!(
        result,
        Err(locksmith::LockfileError::InvalidGraph(_))
    ));
}
