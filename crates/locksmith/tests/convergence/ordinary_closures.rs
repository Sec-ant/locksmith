use super::{change, parse};
use locksmith::{
    ConflictKind, ConvergeOptions, Lockfile, LockfileError, ValidateOptions, WorkspaceConfig,
    converge,
};
use serde_json::{Value, json};

const DIRECTORY: &str = "file:vendor/host";

fn graph(peer: &str, declaration: Option<(&str, &str)>, leaf_reference: &str) -> Value {
    let widget = format!("1.0.0(host@{peer})");
    let host = format!("host@{peer}");
    let mut doc = json!({
        "lockfileVersion":"9.0",
        "importers":{".":{"dependencies":{"widget":{"specifier":"1.0.0","version":widget}}}},
        "packages":{
            "widget@1.0.0":{"resolution":{"integrity":"sha512-widget"},"peerDependencies":{"host":"*"}},
            &host:{"resolution":{"integrity":"sha512-host"}},
            "leaf@1.0.0":{"resolution":{"integrity":"sha512-leaf"}},
            "inner@1.0.0":{"resolution":{"integrity":"sha512-inner"}}
        },
        "snapshots":{
            format!("widget@{widget}"):{"dependencies":{"host":peer,"leaf":leaf_reference}},
            &host:{},
            "leaf@1.0.0":{"optionalDependencies":{"inner":"1.0.0"}},
            "inner@1.0.0":{"dependencies":{"leaf":"1.0.0"}}
        }
    });
    if let Some((name, specifier)) = declaration {
        let reference = if name == "host" {
            specifier.into()
        } else {
            format!("host@{specifier}")
        };
        doc["importers"]["."]["dependencies"][name] =
            json!({"specifier":specifier,"version":reference});
        if specifier == DIRECTORY {
            doc["packages"]["host@file:vendor/host"] =
                json!({"resolution":{"type":"directory","directory":"vendor/host"}});
            doc["snapshots"]["host@file:vendor/host"] = json!({});
        }
    }
    doc
}

fn try_install(base: Value, candidate: Value) -> Result<Lockfile, LockfileError> {
    try_install_with(base, candidate, None)
}

fn try_install_with(
    base: Value,
    candidate: Value,
    config: Option<&WorkspaceConfig>,
) -> Result<Lockfile, LockfileError> {
    let manifest = |doc: &Value| {
        let roots = doc["importers"]["."]["dependencies"].as_object().unwrap();
        let specs = roots
            .iter()
            .map(|(name, dep)| (name.clone(), dep["specifier"].clone()))
            .collect();
        json!({"dependencies":Value::Object(specs)})
    };
    let (before, after) = (manifest(&base), manifest(&candidate));
    let (base, candidate) = (parse(base), parse(candidate));
    let validate = ValidateOptions {
        no_orphans: true,
        ..Default::default()
    };
    for lock in [&base, &candidate] {
        lock.validate(validate).unwrap();
    }
    let result = converge(
        &base,
        &candidate,
        &[change(".", &before, &after)],
        ConvergeOptions {
            baseline_configuration: config,
            configuration: config,
            ..Default::default()
        },
    )?;
    result.validate(validate).unwrap();
    Ok(result)
}

fn install(base: Value, candidate: Value) -> Lockfile {
    try_install(base, candidate).unwrap()
}

#[test]
fn a_peer_witness_preserves_the_selected_consumers_ordinary_closure() {
    for (before, after) in [
        (Some(("host", "1.0.0")), Some(("host", "2.0.0"))),
        (None, Some(("compat", DIRECTORY))),
    ] {
        let base = graph("1.0.0", before, "1.0.0");
        for child in ["leaf@1.0.0", "inner@1.0.0"] {
            let mut candidate = graph("2.0.0", after, "1.0.0");
            candidate["packages"]["widget@1.0.0"]["deprecated"] = "use widget 2".into();
            candidate["packages"][child]["resolution"]["integrity"] = "sha512-other".into();
            let result = install(base.clone(), candidate);
            let doc = result.project().unwrap();
            assert_eq!(
                doc["importers"]["."]["dependencies"]["widget"]["version"],
                "1.0.0(host@2.0.0)"
            );
            assert_eq!(
                doc["snapshots"]["widget@1.0.0(host@2.0.0)"]["dependencies"]["host"],
                "2.0.0"
            );
            assert_eq!(doc["packages"][child], base["packages"][child]);
        }
    }
}

#[test]
fn ordinary_references_in_a_witness_resolve_in_their_own_graph() {
    for (before, after) in [("1.0.0", "leaf@1.0.0"), ("leaf@1.0.0", "1.0.0")] {
        let result = install(
            graph("1.0.0", None, before),
            graph(DIRECTORY, Some(("compat", DIRECTORY)), after),
        );
        let doc = result.project().unwrap();
        assert_eq!(
            doc["importers"]["."]["dependencies"]["widget"]["version"],
            "1.0.0(host@file:vendor/host)"
        );
        assert_eq!(
            doc["packages"]["leaf@1.0.0"]["resolution"]["integrity"],
            "sha512-leaf"
        );
    }
}

fn add_widget_alias(candidate: &mut Value, peer: &str) {
    candidate["importers"]["."]["dependencies"]["also-widget"] = json!({
        "specifier":"npm:widget@1.0.0","version":format!("widget@1.0.0(host@{peer})")
    });
}

fn make_leaf_optional(snapshot: &mut Value) {
    let leaf = snapshot["dependencies"]
        .as_object_mut()
        .unwrap()
        .remove("leaf")
        .unwrap();
    snapshot["optionalDependencies"]["leaf"] = leaf;
}

#[test]
fn sharing_a_snapshot_accepts_equivalent_child_references() {
    for (peer, declaration) in [("1.0.0", None), (DIRECTORY, Some(("compat", DIRECTORY)))] {
        let widget = format!("widget@1.0.0(host@{peer})");
        for (before, after) in [("1.0.0", "leaf@1.0.0"), ("leaf@1.0.0", "1.0.0")] {
            for group in ["dependencies", "optionalDependencies"] {
                let mut baseline = graph("1.0.0", None, before);
                let mut candidate = graph(peer, declaration, after);
                add_widget_alias(&mut candidate, peer);
                if group == "optionalDependencies" {
                    make_leaf_optional(&mut baseline["snapshots"]["widget@1.0.0(host@1.0.0)"]);
                    make_leaf_optional(&mut candidate["snapshots"][&widget]);
                }
                let result = install(baseline, candidate);
                let doc = result.project().unwrap();
                let roots = &doc["importers"]["."]["dependencies"];
                assert_eq!(roots["also-widget"]["version"], widget);
                assert_eq!(roots["widget"]["version"], format!("1.0.0(host@{peer})"));
                assert!(doc["snapshots"][&widget][group].get("leaf").is_some());
                assert!(
                    result
                        .workspace_closure()
                        .unwrap()
                        .snapshots
                        .contains("leaf@1.0.0")
                );
            }
        }
    }
}

#[test]
fn sharing_a_rebound_snapshot_rejects_different_targets_groups_and_metadata() {
    let widget = "widget@1.0.0(host@2.0.0)";
    let baseline = graph("1.0.0", Some(("host", "1.0.0")), "1.0.0");
    for variant in ["target", "group", "metadata"] {
        let mut candidate = graph("2.0.0", Some(("host", "2.0.0")), "leaf@1.0.0");
        add_widget_alias(&mut candidate, "2.0.0");
        match variant {
            "target" => {
                candidate["packages"]["leaf@2.0.0"] =
                    json!({"resolution":{"integrity":"sha512-new"}});
                candidate["snapshots"]["leaf@2.0.0"] = json!({"dependencies":{"leaf":"1.0.0"}});
                candidate["snapshots"][widget]["dependencies"]["leaf"] = "2.0.0".into();
            }
            "group" => {
                make_leaf_optional(&mut candidate["snapshots"][widget]);
            }
            "metadata" => {
                candidate["snapshots"][widget]["transitivePeerDependencies"] = json!(["extra"]);
            }
            _ => unreachable!(),
        }
        let error = try_install(baseline.clone(), candidate).unwrap_err();
        let LockfileError::Conflicts(conflicts) = error else {
            panic!("expected a shared snapshot conflict for {variant}, got {error}");
        };
        assert!(
            conflicts.iter().any(|conflict| {
                conflict.kind == ConflictKind::SharedDependency
                    && conflict.path == ["snapshots", widget]
            }),
            "{variant}: {conflicts:?}"
        );
    }
}

#[test]
fn adding_an_optional_peer_keeps_ordinary_children_from_the_selected_source() {
    let mut base = graph("1.0.0", None, "1.0.0");
    let mut candidate = graph("2.0.0", Some(("host", "2.0.0")), "leaf@1.0.0");
    for doc in [&mut base, &mut candidate] {
        doc["packages"]["widget@1.0.0"]["peerDependenciesMeta"] = json!({"host":{"optional":true}});
    }
    base["packages"]
        .as_object_mut()
        .unwrap()
        .remove("host@1.0.0");
    let snapshots = base["snapshots"].as_object_mut().unwrap();
    snapshots.remove("host@1.0.0");
    let mut widget = snapshots.remove("widget@1.0.0(host@1.0.0)").unwrap();
    widget["dependencies"]
        .as_object_mut()
        .unwrap()
        .remove("host");
    snapshots.insert("widget@1.0.0".into(), widget);
    base["importers"]["."]["dependencies"]["widget"]["version"] = "1.0.0".into();
    candidate["packages"]["inner@1.0.0"]["resolution"]["integrity"] = "sha512-other".into();
    let result = install(base.clone(), candidate.clone());
    let doc = result.project().unwrap();
    assert_eq!(
        doc["importers"]["."]["dependencies"]["widget"]["version"],
        "1.0.0(host@2.0.0)"
    );
    assert_eq!(
        doc["packages"]["inner@1.0.0"],
        base["packages"]["inner@1.0.0"]
    );

    // The optional peer can change the ordinary child's instance too. Its
    // underlying release and cyclic children are still the original artifacts.
    for doc in [&mut base, &mut candidate] {
        doc["packages"]["leaf@1.0.0"]["peerDependencies"] = json!({"host":"*"});
        doc["packages"]["leaf@1.0.0"]["peerDependenciesMeta"] = json!({"host":{"optional":true}});
    }
    let new_leaf = "1.0.0(host@2.0.0)";
    let root = "widget@1.0.0(host@2.0.0)";
    let snapshots = candidate["snapshots"].as_object_mut().unwrap();
    let mut leaf = snapshots.remove("leaf@1.0.0").unwrap();
    leaf["optionalDependencies"]["host"] = "2.0.0".into();
    snapshots.insert(format!("leaf@{new_leaf}"), leaf);
    snapshots.get_mut(root).unwrap()["dependencies"]["leaf"] = new_leaf.into();
    snapshots.get_mut("inner@1.0.0").unwrap()["dependencies"]["leaf"] = new_leaf.into();
    for cyclic in [false, true] {
        let (mut retained, mut installed) = (base.clone(), candidate.clone());
        if !cyclic {
            for document in [&mut retained, &mut installed] {
                document["snapshots"]["inner@1.0.0"] = json!({});
            }
        }
        // A refreshed ordinary artifact can declare a different child, too.
        // This install only changes the consumer's peer provider.
        installed["packages"]["extra@1.0.0"] = json!({"resolution":{"integrity":"sha512-extra"}});
        installed["snapshots"]["extra@1.0.0"] = json!({});
        installed["snapshots"]["inner@1.0.0"]["dependencies"]["extra"] = "1.0.0".into();
        let mut conflicting = installed.clone();
        conflicting["importers"]["."]["dependencies"]["also-inner"] = json!({
            "specifier":"npm:inner@1.0.0", "version":"inner@1.0.0"
        });
        assert!(
            matches!(try_install(retained.clone(), conflicting), Err(LockfileError::Conflicts(conflicts))
            if conflicts.iter().any(|c| c.kind == ConflictKind::SharedDependency && c.path == ["packages", "inner@1.0.0"]))
        );
        let result = install(retained, installed);
        let result = result.project().unwrap();
        assert_eq!(result["snapshots"][root]["dependencies"]["leaf"], new_leaf);
        assert_eq!(
            result["snapshots"][format!("leaf@{new_leaf}")]["optionalDependencies"]["host"],
            "2.0.0"
        );
        assert_eq!(
            result["packages"]["inner@1.0.0"],
            base["packages"]["inner@1.0.0"]
        );
        assert!(result["snapshots"].get("extra@1.0.0").is_none());
        if cyclic {
            assert_eq!(
                result["snapshots"]["inner@1.0.0"]["dependencies"]["leaf"],
                new_leaf
            );
        }
    }
}

fn optional_host_graph(host: bool, renderer: &str, local: &str) -> Value {
    let inherited = if host { "(host@2.0.0)" } else { "" };
    let widget = format!("1.0.0{inherited}(renderer@{renderer})");
    let middle = format!("1.0.0{inherited}(renderer@{renderer})");
    let plugin = format!("1.0.0{inherited}(palette@{local})(renderer@{renderer})");
    let mut doc = json!({
        "lockfileVersion":"9.0",
        "importers":{".":{"dependencies":{"widget":{"specifier":"1.0.0","version":widget}}}},
        "packages":{
            "widget@1.0.0":{"resolution":{"integrity":"sha512-widget"},"peerDependencies":{"host":"*","renderer":"*"},"peerDependenciesMeta":{"host":{"optional":true}}},
            "plugin@1.0.0":{"resolution":{"integrity":"sha512-plugin"},"peerDependencies":{"host":"*","palette":"*","renderer":"*"},"peerDependenciesMeta":{"host":{"optional":true}}},
            "middle@1.0.0":{"resolution":{"integrity":"sha512-middle"}}
        },
        "snapshots":{
            format!("widget@{widget}"):{"dependencies":{"middle":middle,"renderer":renderer}},
            format!("middle@{middle}"):{"dependencies":{"leaf":local,"palette":local,"plugin":plugin,"middle":middle},"transitivePeerDependencies":["host","renderer"]},
            format!("plugin@{plugin}"):{"dependencies":{"palette":local,"renderer":renderer}},
            format!("leaf@{local}"):{}
        }
    });
    for (name, version) in [("leaf", local), ("palette", local), ("renderer", renderer)] {
        let key = format!("{name}@{version}");
        doc["packages"][&key] = json!({"resolution":{"integrity":format!("sha512-{key}")}});
        if name != "leaf" {
            doc["snapshots"][key] = json!({});
        }
    }
    if host {
        doc["importers"]["."]["dependencies"]["host"] =
            json!({"specifier":"2.0.0","version":"2.0.0"});
        doc["packages"]["host@2.0.0"] = json!({"resolution":{"integrity":"sha512-host"}});
        doc["snapshots"]["host@2.0.0"] = json!({});
        for (name, reference) in [("widget", widget), ("plugin", plugin)] {
            doc["snapshots"][format!("{name}@{reference}")]["optionalDependencies"]["host"] =
                "2.0.0".into();
        }
    }
    doc
}

fn held_leaf_inputs() -> (Value, Value) {
    let mut base = optional_host_graph(false, "1.0.0", "1.0.0");
    let mut candidate = optional_host_graph(true, "2.0.0", "2.0.0");
    for doc in [&mut base, &mut candidate] {
        doc["packages"]["leaf@1.0.0"] = json!({
            "resolution":{"integrity":"sha512-original-leaf"},
            "peerDependencies":{"host":"*"},"peerDependenciesMeta":{"host":{"optional":true}}
        });
    }
    candidate["snapshots"]["leaf@1.0.0(host@2.0.0)"] =
        json!({"optionalDependencies":{"host":"2.0.0"}});
    candidate["importers"]["."]["dependencies"]["held-leaf"] =
        json!({"specifier":"npm:leaf@1.0.0", "version":"leaf@1.0.0(host@2.0.0)"});
    (base, candidate)
}

#[test]
fn an_importer_alias_witnesses_a_retained_descendant_after_its_direct_edge_drifts() {
    for existing_alias in [true, false] {
        let (mut base, candidate) = held_leaf_inputs();
        if existing_alias {
            base["importers"]["."]["dependencies"]["held-leaf"] =
                json!({"specifier":"npm:leaf@1.0.0","version":"leaf@1.0.0"});
        }
        let result = install(base.clone(), candidate);
        let doc = result.project().unwrap();
        let middle = &doc["snapshots"]["middle@1.0.0(host@2.0.0)(renderer@1.0.0)"];
        assert_eq!(middle["dependencies"]["leaf"], "1.0.0(host@2.0.0)");
        assert_eq!(
            doc["snapshots"]["leaf@1.0.0(host@2.0.0)"]["optionalDependencies"]["host"],
            "2.0.0"
        );
        assert_eq!(
            doc["packages"]["leaf@1.0.0"],
            base["packages"]["leaf@1.0.0"]
        );
        assert_eq!(
            doc["importers"]["."]["dependencies"]["held-leaf"]["version"],
            "leaf@1.0.0(host@2.0.0)"
        );
    }
}

#[test]
fn descendant_witnesses_respect_artifacts_alias_agreement_and_importer_scope() {
    let (base, candidate) = held_leaf_inputs();
    for problem in [
        "integrity",
        "other importer",
        "local palette",
        "ambiguous aliases",
        "other host",
    ] {
        let (mut base, mut candidate) = (base.clone(), candidate.clone());
        match problem {
            "integrity" => {
                candidate["packages"]["leaf@1.0.0"]["resolution"]["integrity"] =
                    "sha512-changed".into();
            }
            "other importer" => {
                let alias = candidate["importers"]["."]["dependencies"]
                    .as_object_mut()
                    .unwrap()
                    .remove("held-leaf")
                    .unwrap();
                candidate["importers"]["apps/other"] = json!({"dependencies":{"held-leaf":alias}});
                base["importers"]["apps/other"] = json!({"dependencies":{"held-leaf":{
                    "specifier":"npm:leaf@1.0.0", "version":"leaf@1.0.0"
                }}});
            }
            "local palette" => {
                for (doc, original, palette) in [
                    (&mut base, "leaf@1.0.0", "1.0.0"),
                    (&mut candidate, "leaf@1.0.0(host@2.0.0)", "2.0.0"),
                ] {
                    doc["packages"]["leaf@1.0.0"]["peerDependencies"]["palette"] = "*".into();
                    let mut body = doc["snapshots"]
                        .as_object_mut()
                        .unwrap()
                        .remove(original)
                        .unwrap();
                    body["dependencies"]["palette"] = palette.into();
                    doc["snapshots"][format!("{original}(palette@{palette})")] = body;
                }
                base["snapshots"]["middle@1.0.0(renderer@1.0.0)"]["dependencies"]["leaf"] =
                    "1.0.0(palette@1.0.0)".into();
                candidate["importers"]["."]["dependencies"]["held-leaf"]["version"] =
                    "leaf@1.0.0(host@2.0.0)(palette@2.0.0)".into();
            }
            _ => {
                candidate["packages"]["host@3.0.0"] =
                    json!({"resolution":{"integrity":"sha512-other-host"}});
                candidate["snapshots"]["host@3.0.0"] = json!({});
                candidate["snapshots"]["leaf@1.0.0(host@3.0.0)"] =
                    json!({"optionalDependencies":{"host":"3.0.0"}});
                let alias = if problem == "other host" {
                    candidate["snapshots"]
                        .as_object_mut()
                        .unwrap()
                        .remove("leaf@1.0.0(host@2.0.0)");
                    "held-leaf"
                } else {
                    "other-leaf"
                };
                candidate["importers"]["."]["dependencies"][alias] =
                    json!({"specifier":"npm:leaf@1.0.0","version":"leaf@1.0.0(host@3.0.0)"});
            }
        }
        let result = try_install(base, candidate);
        assert!(
            matches!(&result, Err(LockfileError::ResolutionRequired {path,..})
            if path == &["importers", ".", "dependencies", "widget"]),
            "{problem}: {result:?}"
        );
    }
}

#[test]
fn adding_a_peer_projects_the_retained_cycle_under_the_final_root_identity() {
    let mut base = optional_host_graph(false, "1.0.0", "1.0.0");
    let mut candidate = optional_host_graph(true, "2.0.0", "2.0.0");
    for (doc, leaf) in [(&mut base, "leaf@1.0.0"), (&mut candidate, "leaf@2.0.0")] {
        let middle = doc["snapshots"]
            .as_object()
            .unwrap()
            .keys()
            .find_map(|k| k.strip_prefix("middle@"))
            .unwrap()
            .to_owned();
        doc["snapshots"][leaf] = json!({
            "dependencies":{"middle":middle},
            "transitivePeerDependencies":["z-optional", "a-optional", "z-optional"]
        });
    }
    let result = install(base, candidate);
    let doc = result.project().unwrap();
    let root = "1.0.0(host@2.0.0)(renderer@1.0.0)";
    let middle = "1.0.0(host@2.0.0)(renderer@1.0.0)";
    assert_eq!(
        doc["importers"]["."]["dependencies"]["widget"]["version"],
        root
    );
    assert_eq!(
        doc["snapshots"][format!("widget@{root}")]["dependencies"]["middle"],
        middle
    );
    assert_eq!(
        doc["snapshots"][format!("middle@{middle}")]["dependencies"]["leaf"],
        "1.0.0"
    );
    assert_eq!(
        doc["snapshots"][format!("middle@{middle}")]["dependencies"]["middle"],
        middle
    );
    let leaf = &doc["snapshots"]["leaf@1.0.0"];
    assert_eq!(leaf["dependencies"]["middle"], middle);
    assert_eq!(
        leaf["transitivePeerDependencies"],
        json!(["z-optional", "a-optional", "z-optional"])
    );
    assert!(doc["snapshots"].get("leaf@2.0.0").is_none());
}

#[test]
fn an_inherited_peer_updates_a_child_identity_and_keeps_its_local_peer() {
    let base = optional_host_graph(false, "1.0.0", "1.0.0");
    let candidate = optional_host_graph(true, "1.0.0", "2.0.0");
    let result = install(base, candidate);
    let doc = result.project().unwrap();
    let middle = &doc["snapshots"]["middle@1.0.0(host@2.0.0)(renderer@1.0.0)"]["dependencies"];
    let plugin = "1.0.0(host@2.0.0)(palette@1.0.0)(renderer@1.0.0)";
    assert_eq!(middle["palette"], "1.0.0");
    assert_eq!(middle["plugin"], plugin);
    let body = &doc["snapshots"][format!("plugin@{plugin}")];
    assert_eq!(body["dependencies"]["palette"], "1.0.0");
    assert_eq!(body["optionalDependencies"]["host"], "2.0.0");
}

#[test]
fn an_ordinary_local_provider_shadows_a_new_importer_peer_for_its_children() {
    let mut base = optional_host_graph(false, "1.0.0", "1.0.0");
    let mut candidate = optional_host_graph(true, "1.0.0", "2.0.0");
    let middle = "1.0.0(renderer@1.0.0)";
    for (doc, local) in [(&mut base, "1.0.0"), (&mut candidate, "2.0.0")] {
        let snapshots = doc["snapshots"].as_object_mut().unwrap();
        let mut take = |package: &str| {
            let key = snapshots
                .keys()
                .find(|k| k.starts_with(package))
                .unwrap()
                .clone();
            (key.clone(), snapshots.remove(&key).unwrap())
        };
        let (widget_key, mut widget) = take("widget@");
        let (_, mut parent) = take("middle@");
        let (_, mut child) = take("plugin@");
        let plugin = format!("1.0.0(host@{local})(palette@{local})(renderer@1.0.0)");
        widget["dependencies"]["middle"] = middle.into();
        parent["dependencies"]["middle"] = middle.into();
        parent["dependencies"]["host"] = local.into();
        parent["dependencies"]["plugin"] = plugin.as_str().into();
        parent["transitivePeerDependencies"] = json!(["renderer"]);
        child["optionalDependencies"]["host"] = local.into();
        snapshots.insert(widget_key, widget);
        snapshots.insert(format!("middle@{middle}"), parent);
        snapshots.insert(format!("plugin@{plugin}"), child);
        snapshots.insert(format!("host@{local}"), json!({}));
        doc["packages"][format!("host@{local}")] =
            json!({"resolution":{"integrity":format!("sha512-host-{local}")}});
    }
    let result = install(base, candidate);
    let doc = result.project().unwrap();
    assert_eq!(
        doc["importers"]["."]["dependencies"]["host"]["version"],
        "2.0.0"
    );
    let parent = &doc["snapshots"][format!("middle@{middle}")]["dependencies"];
    let plugin = "1.0.0(host@1.0.0)(palette@1.0.0)(renderer@1.0.0)";
    assert_eq!(parent["host"], "1.0.0");
    assert_eq!(parent["plugin"], plugin);
    assert_eq!(
        doc["snapshots"][format!("plugin@{plugin}")]["optionalDependencies"]["host"],
        "1.0.0"
    );
}

fn nested_provider_graph(host: bool, flat: bool, renderer: &str) -> Value {
    let host_suffix = if host { "(host@2.0.0)" } else { "" };
    let palette = format!("1.0.0{host_suffix}");
    let encode = |name: &str, reference: &str| {
        format!("({name}@{})", if flat { "1.0.0" } else { reference })
    };
    let plugin = format!(
        "1.0.0{host_suffix}{}(renderer@{renderer})",
        encode("palette", &palette)
    );
    let observer = format!("1.0.0{}", encode("plugin", &plugin));
    let middle = format!("1.0.0{host_suffix}(renderer@{renderer})");
    let wrapper = observer.clone();
    let mut doc = json!({
        "lockfileVersion":"9.0","settings":{"dedupePeers":flat},
        "importers":{".":{"dependencies":{"widget":{"specifier":"1.0.0","version":middle}}}},
        "packages":{},"snapshots":{
            format!("widget@{middle}"):{"dependencies":{"middle":middle,"renderer":renderer}},
            format!("middle@{middle}"):{"dependencies":{"palette":palette,"plugin":plugin,"wrapper":wrapper},"transitivePeerDependencies":["host","renderer"]},
            format!("wrapper@{wrapper}"):{"dependencies":{"observer":observer},"transitivePeerDependencies":["plugin"]},
            format!("observer@{observer}"):{"dependencies":{"plugin":plugin}},
            format!("plugin@{plugin}"):{"dependencies":{"palette":palette,"renderer":renderer}},
            format!("palette@{palette}"): {}
        }
    });
    for (name, peers) in [
        ("widget", vec!["host", "renderer"]),
        ("palette", vec!["host"]),
        ("plugin", vec!["host", "palette", "renderer"]),
        ("observer", vec!["plugin"]),
        ("middle", vec![]),
        ("wrapper", vec![]),
    ] {
        let package = &mut doc["packages"][format!("{name}@1.0.0")];
        *package = json!({"resolution":{"integrity":format!("sha512-{name}")}});
        for peer in peers {
            package["peerDependencies"][peer] = "*".into();
            if peer == "host" {
                package["peerDependenciesMeta"][peer] = json!({"optional":true});
            }
        }
    }
    doc["packages"][format!("renderer@{renderer}")] =
        json!({"resolution":{"integrity":format!("sha512-renderer-{renderer}")}});
    doc["snapshots"][format!("renderer@{renderer}")] = json!({});
    if host {
        doc["importers"]["."]["dependencies"]["host"] =
            json!({"specifier":"2.0.0","version":"2.0.0"});
        doc["packages"]["host@2.0.0"] = json!({"resolution":{"integrity":"sha512-host"}});
        doc["snapshots"]["host@2.0.0"] = json!({});
        for (name, version) in [("widget", middle), ("plugin", plugin), ("palette", palette)] {
            doc["snapshots"][format!("{name}@{version}")]["optionalDependencies"]["host"] =
                "2.0.0".into();
        }
    }
    doc
}

#[test]
fn every_peer_edge_and_consumer_identity_use_the_final_nested_provider() {
    for flat in [false, true] {
        let mut config = WorkspaceConfig::default();
        config.resolution.lock.dedupe_peers = flat;
        for (from, to, candidate_renderer) in [
            (false, true, "1.0.0"),
            (true, false, "1.0.0"),
            (false, true, "2.0.0"),
        ] {
            let expected = nested_provider_graph(to, flat, "1.0.0");
            for requested in [Some(&config), None] {
                let result = try_install_with(
                    nested_provider_graph(from, flat, "1.0.0"),
                    nested_provider_graph(to, flat, candidate_renderer),
                    requested,
                )
                .unwrap();
                assert_eq!(
                    result.project().unwrap()["snapshots"],
                    expected["snapshots"],
                    "flat={flat}, host={to}, installed renderer={candidate_renderer}, configured={}",
                    requested.is_some()
                );
            }
        }
    }
}

#[test]
fn witnessed_recursive_peers_publish_the_concrete_edges_of_the_cycle() {
    let graph = |host: bool| {
        let suffix = if host { "(host@2.0.0)" } else { "" };
        let a = format!("1.0.0(b@1.0.0){suffix}");
        let b = format!("1.0.0(a@1.0.0){suffix}");
        let widget = format!("1.0.0{suffix}");
        let mut doc = json!({
            "lockfileVersion":"9.0", "settings":{"dedupePeers":false},
            "importers":{".":{"dependencies":{"widget":{"specifier":"1.0.0","version":widget}}}},
            "packages":{},"snapshots":{
                format!("widget@{widget}"):{"dependencies":{"a":a,"b":b}},
                format!("a@{a}"):{"dependencies":{"b":b}},
                format!("b@{b}"):{"dependencies":{"a":a}}
            }
        });
        for (name, reference) in [("widget", widget), ("a", a), ("b", b)] {
            doc["packages"][format!("{name}@1.0.0")] = json!({"resolution":{"integrity":format!("sha512-{name}")},
                "peerDependencies":{"host":"*"}, "peerDependenciesMeta":{"host":{"optional":true}}});
            if host {
                doc["snapshots"][format!("{name}@{reference}")]["optionalDependencies"]["host"] =
                    "2.0.0".into();
            }
        }
        doc["packages"]["a@1.0.0"]["peerDependencies"]["b"] = "*".into();
        doc["packages"]["b@1.0.0"]["peerDependencies"]["a"] = "*".into();
        if host {
            doc["importers"]["."]["dependencies"]["host"] =
                json!({"specifier":"2.0.0","version":"2.0.0"});
            doc["packages"]["host@2.0.0"] = json!({"resolution":{"integrity":"sha512-host"}});
            doc["snapshots"]["host@2.0.0"] = json!({});
        }
        doc
    };
    for (from, to) in [(false, true), (true, false)] {
        let candidate = graph(to);
        let result = try_install_with(
            graph(from),
            candidate.clone(),
            Some(&WorkspaceConfig::default()),
        )
        .unwrap();
        assert_eq!(
            result.project().unwrap()["snapshots"],
            candidate["snapshots"]
        );
    }
}

fn shared_optional_instance(host: bool, optional_branch: &str) -> Value {
    let bound = "1.0.0(host@2.0.0)";
    let root = if host { bound } else { "1.0.0" };
    let mut doc = json!({
        "lockfileVersion":"9.0","importers":{".":{"dependencies":{"widget":{"specifier":"1.0.0","version":root}}}},
        "packages":{},"snapshots":{"host@2.0.0":{},
            format!("widget@{root}"): {},
            format!("left@{root}"):{"dependencies":{"plugin":root},"transitivePeerDependencies":["host"]},
            "right@1.0.0":{"dependencies":{"host":"2.0.0","plugin":bound}},
            format!("plugin@{bound}"):{"optionalDependencies":{"host":"2.0.0"}}
        }
    });
    for name in ["widget", "left", "right", "plugin", "host"] {
        let release = if name == "host" { "2.0.0" } else { "1.0.0" };
        doc["packages"][format!("{name}@{release}")] =
            json!({"resolution":{"integrity":format!("sha512-{name}")}});
        if matches!(name, "widget" | "plugin") {
            doc["packages"][format!("{name}@{release}")]["peerDependencies"] = json!({"host":"*"});
            doc["packages"][format!("{name}@{release}")]["peerDependenciesMeta"] =
                json!({"host":{"optional":true}});
        }
    }
    if host {
        doc["importers"]["."]["dependencies"]["host"] =
            json!({"specifier":"2.0.0","version":"2.0.0"});
        doc["snapshots"][format!("widget@{root}")]["optionalDependencies"]["host"] = "2.0.0".into();
    } else {
        doc["snapshots"]["plugin@1.0.0"] = json!({});
    }
    for (name, pin) in [("left", root), ("right", "1.0.0")] {
        let optional = name == optional_branch || optional_branch == "both";
        let group = if optional {
            "optionalDependencies"
        } else {
            "dependencies"
        };
        doc["snapshots"][format!("widget@{root}")][group][name] = pin.into();
        if optional {
            doc["snapshots"][format!("{name}@{pin}")]["optional"] = true.into();
            if !host || optional_branch == "both" {
                let plugin = if name == "left" { root } else { bound };
                doc["snapshots"][format!("plugin@{plugin}")]["optional"] = true.into();
            }
        }
    }
    doc
}

#[test]
fn coalescing_projected_instances_derives_optionality_from_all_final_paths() {
    let plugin = "plugin@1.0.0(host@2.0.0)";
    for optional in ["left", "right", "both"] {
        let mut base = shared_optional_instance(false, optional);
        let mut candidate = shared_optional_instance(true, optional);
        for doc in [&mut base, &mut candidate] {
            doc["packages"]["extra@1.0.0"] = json!({"resolution":{"integrity":"sha512-extra-one"}});
            doc["snapshots"]["extra@1.0.0"] = json!({});
            doc["snapshots"][plugin]["dependencies"]["extra"] = "extra@1.0.0".into();
        }
        base["snapshots"]["plugin@1.0.0"]["dependencies"]["extra"] = "1.0.0".into();
        for conflicting_group in [false, true] {
            let mut conflicting = base.clone();
            let record = &mut conflicting["snapshots"][plugin];
            if conflicting_group {
                record.as_object_mut().unwrap().remove("dependencies");
                record["optionalDependencies"]["extra"] = "1.0.0".into();
            } else {
                record["dependencies"]["extra"] = "2.0.0".into();
                conflicting["packages"]["extra@2.0.0"] =
                    json!({"resolution":{"integrity":"sha512-extra-two"}});
                conflicting["snapshots"]["extra@2.0.0"] = json!({});
            }
            assert!(matches!(
                try_install(conflicting, candidate.clone()),
                Err(LockfileError::ResolutionRequired { .. })
            ));
        }
        let result = install(base, candidate);
        assert_eq!(
            result.project().unwrap()["snapshots"][plugin]
                .get("optional")
                .and_then(Value::as_bool),
            (optional == "both").then_some(true)
        );
    }
}

#[test]
fn a_candidate_local_peer_cannot_witness_the_retained_parents_inherited_provider() {
    for host in [true, false] {
        let base = optional_host_graph(!host, "1.0.0", "1.0.0");
        let mut candidate = optional_host_graph(host, "1.0.0", "1.0.0");
        let inherited_middle = if host {
            "1.0.0(host@2.0.0)(renderer@1.0.0)"
        } else {
            "1.0.0(renderer@1.0.0)"
        };
        let local_middle = "1.0.0(renderer@1.0.0)";
        let inherited_plugin = if host {
            "1.0.0(host@2.0.0)(palette@1.0.0)(renderer@1.0.0)"
        } else {
            "1.0.0(palette@1.0.0)(renderer@1.0.0)"
        };
        let local_plugin = "1.0.0(host@3.0.0)(palette@1.0.0)(renderer@1.0.0)";
        let widget = if host {
            "widget@1.0.0(host@2.0.0)(renderer@1.0.0)"
        } else {
            "widget@1.0.0(renderer@1.0.0)"
        };
        let snapshots = candidate["snapshots"].as_object_mut().unwrap();
        let mut middle = snapshots
            .remove(&format!("middle@{inherited_middle}"))
            .unwrap();
        middle["optionalDependencies"]["host"] = "3.0.0".into();
        middle["dependencies"]["plugin"] = local_plugin.into();
        middle["dependencies"]["middle"] = local_middle.into();
        middle["transitivePeerDependencies"] = json!(["renderer"]);
        snapshots.insert(format!("middle@{local_middle}"), middle);
        snapshots.get_mut(widget).unwrap()["dependencies"]["middle"] = local_middle.into();
        let good = snapshots
            .remove(&format!("plugin@{inherited_plugin}"))
            .unwrap();
        let mut local = good.clone();
        local["optionalDependencies"]["host"] = "3.0.0".into();
        snapshots.insert(format!("plugin@{local_plugin}"), local);
        snapshots.insert("host@3.0.0".into(), json!({"optional":true}));
        candidate["packages"]["host@3.0.0"] = json!({"resolution":{"integrity":"sha512-host-3"}});
        assert!(matches!(
            try_install(base.clone(), candidate.clone()),
            Err(LockfileError::ResolutionRequired { .. })
        ));
        candidate["snapshots"][format!("plugin@{inherited_plugin}")] = good;
        for name in ["plugin", "held-plugin"] {
            let mut witnessed = candidate.clone();
            witnessed["importers"]["."]["dependencies"][name] = if name == "plugin" {
                json!({"specifier":"1.0.0","version":inherited_plugin})
            } else {
                json!({"specifier":"npm:plugin@1.0.0","version":format!("plugin@{inherited_plugin}")})
            };
            let result = install(base.clone(), witnessed);
            let snapshots = &result.project().unwrap()["snapshots"];
            assert_eq!(
                snapshots[widget]["dependencies"]["middle"],
                inherited_middle
            );
            let middle = &snapshots[format!("middle@{inherited_middle}")];
            assert!(middle["optionalDependencies"].get("host").is_none());
            assert_eq!(
                middle["transitivePeerDependencies"],
                json!(["host", "renderer"])
            );
            assert_eq!(middle["dependencies"]["plugin"], inherited_plugin);
            assert_eq!(
                snapshots[format!("plugin@{inherited_plugin}")]["optionalDependencies"]["host"]
                    .as_str(),
                host.then_some("2.0.0")
            );
        }
    }
}
