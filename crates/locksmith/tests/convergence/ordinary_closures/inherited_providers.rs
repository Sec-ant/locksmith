use super::{install, optional_host_graph, try_install};
use locksmith::LockfileError;
use serde_json::{Value, json};

/// Give the candidate middle its own host@3. The retained middle has only an
/// ordinary cycle and a plugin that must look up host through its ancestors.
fn with_local_candidate(host: bool, direct: bool, shims: usize) -> (Value, Value, Value) {
    let mut base = optional_host_graph(!host, "1.0.0", "1.0.0");
    let mut candidate = optional_host_graph(host, "1.0.0", "1.0.0");
    let unbound = "1.0.0(renderer@1.0.0)";
    let bound = "1.0.0(host@2.0.0)(renderer@1.0.0)";
    let current = if host { bound } else { unbound };
    let local_plugin = "1.0.0(host@3.0.0)(palette@1.0.0)(renderer@1.0.0)";
    let snapshots = candidate["snapshots"].as_object_mut().unwrap();
    let mut middle = snapshots.remove(&format!("middle@{current}")).unwrap();
    let plugin = middle["dependencies"]["plugin"]
        .as_str()
        .unwrap()
        .to_owned();
    middle["optionalDependencies"]["host"] = "3.0.0".into();
    middle["dependencies"]["plugin"] = local_plugin.into();
    middle["dependencies"]["middle"] = unbound.into();
    middle["transitivePeerDependencies"] = json!(["renderer"]);
    snapshots.insert(format!("middle@{unbound}"), middle);
    snapshots.get_mut(&format!("widget@{current}")).unwrap()["dependencies"]["middle"] =
        unbound.into();
    let good = snapshots.remove(&format!("plugin@{plugin}")).unwrap();
    let mut local = good.clone();
    local["optionalDependencies"]["host"] = "3.0.0".into();
    snapshots.insert(format!("plugin@{local_plugin}"), local);
    snapshots.insert("host@3.0.0".into(), json!({"optional":true}));
    candidate["packages"]["host@3.0.0"] = json!({"resolution":{"integrity":"sha512-host-3"}});
    for (doc, installed) in [(&mut base, false), (&mut candidate, true)] {
        let roots = &mut doc["importers"]["."]["dependencies"];
        let widget = roots["widget"]["version"].as_str().unwrap().to_owned();
        let mut record = doc["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove(&format!("widget@{widget}"))
            .unwrap();
        let reference = record["dependencies"]["middle"]
            .as_str()
            .unwrap()
            .to_owned();
        if !direct {
            let package = &mut doc["packages"]["widget@1.0.0"];
            package["peerDependencies"]
                .as_object_mut()
                .unwrap()
                .remove("host");
            package
                .as_object_mut()
                .unwrap()
                .remove("peerDependenciesMeta");
            record
                .as_object_mut()
                .unwrap()
                .remove("optionalDependencies");
            if !installed {
                record["transitivePeerDependencies"] = json!(["host"]);
            }
        }
        let mut child = "middle".to_owned();
        for depth in 0..shims {
            let shim = format!("shim-{depth}");
            doc["packages"][format!("{shim}@1.0.0")] =
                json!({"resolution":{"integrity":format!("sha512-{shim}")}});
            doc["snapshots"][format!("{shim}@{reference}")] = json!({
                "dependencies":{child:reference},
                "transitivePeerDependencies":if installed {json!(["renderer"])} else {json!(["host", "renderer"])}
            });
            child = shim;
        }
        record["dependencies"]
            .as_object_mut()
            .unwrap()
            .remove("middle");
        record["dependencies"][child] = reference.as_str().into();
        let root = if direct { widget } else { reference };
        doc["importers"]["."]["dependencies"]["widget"]["version"] = root.as_str().into();
        doc["snapshots"][format!("widget@{root}")] = record;
    }
    (base, candidate, good)
}

fn inherited_result(host: bool, direct: bool, shims: usize, alias: bool, full: bool) {
    let (base, mut candidate, mut good) = with_local_candidate(host, direct, shims);
    let key = if host {
        "1.0.0(host@2.0.0)(renderer@1.0.0)"
    } else {
        "1.0.0(renderer@1.0.0)"
    };
    let plugin = key.replace("(renderer@", "(palette@1.0.0)(renderer@");
    let reference = if full { "host@2.0.0" } else { "2.0.0" };
    if host {
        good["optionalDependencies"]["host"] = reference.into();
    }
    candidate["snapshots"][format!("plugin@{plugin}")] = good;
    let (name, specifier, version) = if alias {
        (
            "held-plugin",
            "npm:plugin@1.0.0",
            format!("plugin@{plugin}"),
        )
    } else {
        ("plugin", "1.0.0", plugin.clone())
    };
    candidate["importers"]["."]["dependencies"][name] =
        json!({"specifier":specifier,"version":version});
    let result = install(base, candidate);
    let doc = result.project().unwrap();
    assert_eq!(
        doc["importers"]["."]["dependencies"]["widget"]["version"],
        key
    );
    let snapshots = &doc["snapshots"];
    for depth in 0..shims {
        let shim = &snapshots[format!("shim-{depth}@{key}")];
        assert_eq!(
            shim["transitivePeerDependencies"],
            json!(["host", "renderer"])
        );
    }
    let middle = &snapshots[format!("middle@{key}")];
    assert!(middle["optionalDependencies"].get("host").is_none());
    assert_eq!(
        middle["transitivePeerDependencies"],
        json!(["host", "renderer"])
    );
    assert_eq!(middle["dependencies"]["plugin"], plugin);
    assert_eq!(middle["dependencies"]["middle"], key);
    assert_eq!(
        snapshots[format!("plugin@{plugin}")]["optionalDependencies"]["host"]
            .as_str()
            .map(|value| value.strip_prefix("host@").unwrap_or(value)),
        host.then_some("2.0.0")
    );
}

#[test]
fn a_candidate_local_peer_cannot_witness_the_retained_parents_inherited_provider() {
    for host in [true, false] {
        for direct in [true, false] {
            let (base, candidate, _) = with_local_candidate(host, direct, 0);
            assert!(
                matches!(
                    try_install(base, candidate),
                    Err(LockfileError::ResolutionRequired { .. })
                ),
                "host={host} direct={direct}"
            );
        }
        inherited_result(host, true, 0, false, false);
        inherited_result(host, true, 0, true, false);
    }
}

#[test]
fn a_pure_transitive_root_binds_the_witnessed_plugin_through_the_retained_cycle() {
    inherited_result(true, false, 0, true, false);
    inherited_result(false, false, 1, false, false);
}

#[test]
fn intermediate_wrappers_keep_exposing_an_unbound_optional_peer_at_every_depth() {
    for shims in [1, 2] {
        inherited_result(false, true, shims, true, false);
    }
}

#[test]
fn direct_and_aliased_witnesses_accept_a_full_reference_to_the_exact_provider() {
    for alias in [false, true] {
        inherited_result(true, true, 0, alias, true);
    }
}

#[test]
fn a_witness_cannot_substitute_another_provider_with_the_same_version() {
    for (reference, peer) in [
        ("replacement@2.0.0", "replacement@2.0.0"),
        (
            "host@git+https://example.test/host#abc",
            "host@git+https://example.test/host#abc",
        ),
        ("link:packages/host", "host@packages+host"),
    ] {
        let (mut base, mut candidate, mut plugin) = with_local_candidate(true, false, 1);
        let mut suffix = [peer, "palette@1.0.0", "renderer@1.0.0"];
        suffix.sort_unstable();
        let key = format!("plugin@1.0.0({})", suffix.join(")("));
        plugin["optionalDependencies"]["host"] = reference.into();
        candidate["snapshots"][&key] = plugin;
        if reference.starts_with("link:") {
            for doc in [&mut base, &mut candidate] {
                doc["importers"]["packages/host"] = json!({});
            }
        } else {
            candidate["packages"][reference] =
                json!({"resolution":{"integrity":"sha512-other-source"}});
            candidate["snapshots"][reference] = json!({});
        }
        candidate["importers"]["."]["dependencies"]["held-plugin"] =
            json!({"specifier":"npm:plugin@1.0.0","version":key});
        assert!(
            matches!(
                try_install(base, candidate),
                Err(LockfileError::ResolutionRequired { .. })
            ),
            "{reference}"
        );
    }
}

#[test]
fn a_shared_peer_locator_requires_one_artifact_for_the_retained_and_adopted_roots() {
    let (base, mut candidate, plugin) = with_local_candidate(true, false, 1);
    let witness = "plugin@1.0.0(host@2.0.0)(palette@1.0.0)(renderer@1.0.0)";
    candidate["snapshots"][witness] = plugin;
    candidate["importers"]["."]["dependencies"]["held-plugin"] =
        json!({"specifier":"npm:plugin@1.0.0","version":witness});
    candidate["packages"]["palette@1.0.0"]["resolution"]["integrity"] = "sha512-changed".into();
    let result = try_install(base, candidate);
    assert!(
        matches!(result, Err(LockfileError::Conflicts(ref conflicts)) if conflicts.iter().any(|c| c.path == ["packages", "palette@1.0.0"])),
        "{result:?}"
    );
}

#[test]
fn two_paths_to_a_retained_consumer_can_observe_different_importer_scopes() {
    let (mut base, mut candidate, unbound_plugin) = with_local_candidate(false, true, 0);
    let unbound = "1.0.0(renderer@1.0.0)";
    let bound = "1.0.0(host@2.0.0)(renderer@1.0.0)";
    let plugin = "1.0.0(palette@1.0.0)(renderer@1.0.0)";
    candidate["snapshots"][format!("plugin@{plugin}")] = unbound_plugin;
    candidate["importers"]["."]["dependencies"]["held-plugin"] =
        json!({"specifier":"npm:plugin@1.0.0","version":format!("plugin@{plugin}")});
    candidate["packages"]["host@2.0.0"] = base["packages"]["host@2.0.0"].clone();
    candidate["snapshots"]["host@2.0.0"] = json!({});
    for (doc, middle) in [(&mut base, bound), (&mut candidate, unbound)] {
        doc["packages"]["fixed@1.0.0"] = json!({"resolution":{"integrity":"sha512-fixed"}});
        doc["snapshots"][format!("fixed@{unbound}")] = json!({
            "dependencies":{"middle":middle,"compat":"host@2.0.0"},
            "transitivePeerDependencies":["renderer"]
        });
        doc["snapshots"][format!("widget@{middle}")]["dependencies"]["fixed"] = unbound.into();
    }
    let result = install(base, candidate);
    let snapshots = &result.project().unwrap()["snapshots"];
    assert_eq!(
        snapshots[format!("widget@{unbound}")]["dependencies"]["middle"],
        unbound
    );
    assert_eq!(
        snapshots[format!("fixed@{unbound}")]["dependencies"]["middle"],
        bound
    );
    for (middle, host) in [(unbound, None), (bound, Some("2.0.0"))] {
        let plugin = snapshots[format!("middle@{middle}")]["dependencies"]["plugin"]
            .as_str()
            .unwrap();
        assert_eq!(
            snapshots[format!("plugin@{plugin}")]["optionalDependencies"]["host"].as_str(),
            host
        );
    }
}

fn linked_host_graph(renderer: &str, token: Option<&str>) -> Value {
    let host = token.map(|t| format!("(host@{t})")).unwrap_or_default();
    let widget = format!("1.0.0{host}(renderer@{renderer})");
    let key = format!("widget@{widget}");
    let mut doc = json!({
        "lockfileVersion":"9.0",
        "importers":{".":{"dependencies":{
            "renderer":{"specifier":"*","version":renderer},
            "widget":{"specifier":"1.0.0","version":widget}
        }},"con":{}},
        "packages":{
            "widget@1.0.0":{"resolution":{"integrity":"sha512-widget"},
                "peerDependencies":{"host":"*","renderer":"*"},
                "peerDependenciesMeta":{"host":{"optional":true}}},
            format!("renderer@{renderer}"):{"resolution":{"integrity":"sha512-renderer"}}
        },
        "snapshots":{&key:{"dependencies":{"renderer":renderer}},format!("renderer@{renderer}"):{}}
    });
    if token.is_some() {
        doc["importers"]["."]["dependencies"]["host"] =
            json!({"specifier":"link:con","version":"link:con"});
        doc["snapshots"][key]["optionalDependencies"] = json!({"host":"link:con"});
    }
    doc
}

#[test]
fn mixed_peer_contexts_preserve_the_link_encoding_witnessed_in_the_lock() {
    // pnpm 10 and 11 both use lockfile v9. Only the peer suffix distinguishes
    // a linked directory named "con" when the renderer stays at its old version.
    let base = linked_host_graph("1.0.0", None);
    for (pnpm, token) in [("10.34.9", "con+"), ("11.28.12", "con")] {
        let candidate = linked_host_graph("2.0.0", Some(token));
        let expected = linked_host_graph("1.0.0", Some(token));
        for declared in [None, Some("10.34.9"), Some("11.28.12")] {
            let config = declared.map(|v| {
                locksmith::WorkspaceConfig::from_pnpm_context(
                    &json!({"packageManager":format!("pnpm@{v}")}),
                    None,
                    None,
                )
                .unwrap()
            });
            let result = super::try_install_with(base.clone(), candidate.clone(), config.as_ref());
            if declared.is_none_or(|v| v == pnpm) {
                assert_eq!(
                    result.unwrap().project(),
                    Some(&expected),
                    "{pnpm} {declared:?}"
                );
            } else {
                assert!(matches!(
                    result,
                    Err(LockfileError::ResolutionRequired { .. })
                ));
            }
        }
    }
}

#[test]
fn a_linked_peer_leaves_an_unrelated_snapshot_with_the_same_spelling_alone() {
    let key = "host@link:con";
    let input = |renderer, token, integrity| {
        let mut doc = linked_host_graph(renderer, token);
        doc["packages"][key] = json!({"resolution":{"integrity":integrity}});
        doc["snapshots"][key] = json!({});
        let lock = super::parse(doc);
        lock.validate(Default::default()).unwrap();
        lock
    };
    let base = input("1.0.0", None, "sha512-retained");
    let candidate = input("2.0.0", Some("con"), "sha512-other");
    let before = json!({"dependencies":{"renderer":"*","widget":"1.0.0"}});
    let mut after = before.clone();
    after["dependencies"]["host"] = "link:con".into();
    let out = locksmith::converge(
        &base,
        &candidate,
        &[super::change(".", &before, &after)],
        Default::default(),
    )
    .unwrap();
    let mut expected = linked_host_graph("1.0.0", Some("con"));
    expected["packages"][key] = base.project().unwrap()["packages"][key].clone();
    expected["snapshots"][key] = base.project().unwrap()["snapshots"][key].clone();
    // The registry-snapshot spelling collides with a link, but the widget
    // must still use the exact linked optional peer and retained renderer.
    assert_eq!(out.project(), Some(&expected));
}
