use super::{
    ConvergeOptions, Lockfile, Value, WorkspaceConfig, change, converge, json, parse, workspace,
};

#[test]
fn a_recovered_v13_importer_keeps_the_optional_provider_loaded_below_it() {
    let make = |installed: bool| {
        let (lock, root) = workspace(if installed { "2.0.0" } else { "1.0.0" }, true);
        let mut wire: Value =
            serde_saphyr::from_str(&lock.to_yaml(Default::default()).unwrap()).unwrap();
        wire["projects"]["editor"] = json!({"dependencies":{"adapter":"1.0.0"}});
        let optional = json!({"specifier":"^1","optional":true});
        wire["packages"]["adapter@1.0.0"] = json!({"integrity":"sha512-adapter",
            "dependencies":{"renderer":"1.0.0"}, "peerDependencies":{"ink":optional}});
        wire["packages"]["renderer@1.0.0"] = json!({"integrity":"sha512-renderer",
            "peerDependencies":{"ink":optional}});
        if installed {
            wire["packages"]["ink@1.0.0"] = json!({"integrity":"sha512-ink"});
            wire["packages"]["renderer@1.0.0"]["peerDependencies"]["ink"]["version"] =
                "1.0.0".into();
            wire["packages"]["adapter@1.0.0"]["peerDependencies"]["ink"]["version"] =
                "1.0.0".into();
            wire["packages"]["adapter@1.0.0"]["peerDependencies"]["ink"]["below"] = true.into();
        }
        (parse(wire), root)
    };
    let (baseline, before) = make(false);
    let (native, after) = make(true);
    let config = WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
    let changes = [change(".", &before, &after)];
    let options = ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };
    let output = converge(&baseline, &native, &changes, options).unwrap();
    let project = output.project().unwrap();
    let adapter = project["importers"]["editor"]["dependencies"]["adapter"]["version"]
        .as_str()
        .unwrap();
    let deps = &project["snapshots"][format!("adapter@{adapter}")]["dependencies"];
    assert!(deps.get("ink").is_none());
    let renderer = deps["renderer"].as_str().unwrap();
    assert_eq!(
        project["snapshots"][format!("renderer@{renderer}")]["optionalDependencies"]["ink"],
        "1.0.0"
    );
    let reparsed = Lockfile::parse(&output.to_yaml(Default::default()).unwrap()).unwrap();
    assert!(reparsed.documents_equal(&output));
    assert!(
        converge(&baseline, &reparsed, &changes, options)
            .unwrap()
            .documents_equal(&output)
    );
}

fn graph(installed: bool, older_runtime_range: &str, catalog: bool) -> (Lockfile, Value) {
    let (lock, root) = workspace(if installed { "2.0.0" } else { "1.0.0" }, false);
    let mut doc = lock.project().unwrap().clone();
    let release = if installed { "1.1.1" } else { "1.1.0" };
    let range = if installed { "^1" } else { older_runtime_range };
    let reference = format!("{release}(runtime@1.0.0)");
    let specifier = if catalog { "catalog:" } else { "^1.1.0" };
    doc["importers"]["editor"] =
        json!({"devDependencies":{"adapter":{"specifier":specifier,"version":reference}}});
    if catalog {
        doc["catalogs"]["default"]["adapter"] = json!({"specifier":"^1.1.0","version":release});
    }
    for name in ["adapter", "bridge"] {
        doc["packages"][format!("{name}@{release}")] = json!({"resolution":{"integrity":format!("sha512-{name}-{release}")},"peerDependencies":{"runtime":if name == "bridge" { range } else { "*" }}});
    }
    doc["packages"]["runtime@1.0.0"] = json!({"resolution":{"integrity":"sha512-runtime"}});
    doc["snapshots"]["runtime@1.0.0"] = json!({});
    doc["snapshots"][format!("adapter@{reference}")] =
        json!({"dependencies":{"runtime":"1.0.0","bridge":reference}});
    doc["snapshots"][format!("bridge@{reference}")] = json!({"dependencies":{"runtime":"1.0.0"}});
    (parse(doc), root)
}

#[test]
fn recovering_a_mixed_workspace_can_restore_an_unrelated_peer_bearing_release() {
    for (catalog, older_range, expected) in [
        (false, "^1", "1.1.0"),
        (false, "^2", "1.1.1"),
        (true, "^1", "1.1.0"),
    ] {
        let (base, before) = graph(false, older_range, catalog);
        let (installed, after) = graph(true, older_range, catalog);
        let mut settings = json!({"dedupePeers":true});
        if catalog {
            settings["catalog"] = json!({"adapter":"^1.1.0"});
        }
        let config = WorkspaceConfig::from_pnpm(&settings).unwrap();
        let options = ConvergeOptions {
            configuration: Some(&config),
            ..Default::default()
        };
        let changes = [change(".", &before, &after)];
        let result = converge(&base, &installed, &changes, options).unwrap();
        let doc = result.project().unwrap();
        let reference = format!("{expected}(runtime@1.0.0)");
        assert_eq!(
            doc["importers"]["editor"]["devDependencies"]["adapter"]["version"],
            reference
        );
        assert_eq!(
            doc["snapshots"][format!("adapter@{reference}")]["dependencies"]["bridge"],
            reference
        );
        assert_eq!(
            doc["packages"][format!("bridge@{expected}")]["peerDependencies"]["runtime"],
            "^1"
        );
        if catalog {
            assert_eq!(doc["catalogs"]["default"]["adapter"]["version"], expected);
        }
        assert!(
            converge(&base, &result, &changes, options)
                .unwrap()
                .documents_equal(&result)
        );
    }
}

#[test]
fn a_new_catalog_consumer_can_keep_the_installed_release_when_an_existing_one_restores_its_pin() {
    let (base, before) = graph(false, "^1", true);
    let (input, after) = graph(true, "^1", true);
    let mut doc = input.project().unwrap().clone();
    let old = doc["importers"]["editor"].clone();
    doc["importers"]["exporter"] = old;
    let installed = parse(doc);
    let exporter = json!({"devDependencies":{"adapter":"catalog:"}});
    let config =
        WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true,"catalog":{"adapter":"^1.1.0"}}))
            .unwrap();
    let options = ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };
    let changes = [
        change(".", &before, &after),
        locksmith::ManifestChange {
            importer: "exporter",
            before: None,
            after: Some(&exporter),
        },
    ];
    let out = converge(&base, &installed, &changes, options).unwrap();
    let doc = out.project().unwrap();
    assert_eq!(
        doc["importers"]["editor"]["devDependencies"]["adapter"]["version"],
        "1.1.0(runtime@1.0.0)"
    );
    assert_eq!(
        doc["importers"]["exporter"]["devDependencies"]["adapter"]["version"],
        "1.1.1(runtime@1.0.0)"
    );
    assert_eq!(doc["catalogs"]["default"]["adapter"]["version"], "1.1.1");
    assert!(
        converge(&base, &out, &changes, options)
            .unwrap()
            .documents_equal(&out)
    );
}

#[test]
fn a_shared_catalog_release_moves_only_when_all_its_consumers_can_move() {
    let make = |installed| {
        let (lock, root) = graph(installed, "^1", true);
        let mut doc = lock.project().unwrap().clone();
        let entry = doc["catalogs"]["default"]["adapter"].clone();
        doc["catalogs"] = json!({"tools":{"adapter":entry}, "ci":{"adapter":entry}});
        let editor = &mut doc["importers"]["editor"]["devDependencies"]["adapter"];
        editor["specifier"] = "catalog:ci".into();
        let mut tools = editor.clone();
        tools["specifier"] = "catalog:tools".into();
        let renamed = if installed {
            tools.clone()
        } else {
            editor.clone()
        };
        doc["importers"]["tools-user"] = json!({"dependencies":{"adapter":tools}});
        doc["importers"]["switcher"] = json!({"dependencies":{"adapter":renamed}});
        if installed {
            doc["importers"]["exporter"] = json!({"dependencies":{"adapter":tools}});
        }
        (parse(doc), root)
    };
    let (base, before) = make(false);
    let (installed, after) = make(true);
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"dedupePeers":true,"catalogs":{"tools":{"adapter":"^1.1.0"},"ci":{"adapter":"^1.1.0"}}}),
        &"11.24.0".parse().unwrap(),
    ).unwrap();
    let exporter = json!({"dependencies":{"adapter":"catalog:tools"}});
    let ci = json!({"dependencies":{"adapter":"catalog:ci"}});
    let changes = [
        change(".", &before, &after),
        change("switcher", &ci, &exporter),
        locksmith::ManifestChange {
            importer: "exporter",
            before: None,
            after: Some(&exporter),
        },
    ];
    for no_orphans in [false, true] {
        let options = ConvergeOptions {
            configuration: Some(&config),
            no_orphans,
            ..Default::default()
        };
        let out = converge(&base, &installed, &changes, options).unwrap();
        let doc = out.project().unwrap();
        assert_eq!(doc["catalogs"]["tools"]["adapter"]["version"], "1.1.1");
        for id in ["tools-user", "exporter", "switcher"] {
            assert_eq!(
                doc["importers"][id]["dependencies"]["adapter"]["version"],
                "1.1.1(runtime@1.0.0)"
            );
        }
        assert_eq!(doc["catalogs"]["ci"]["adapter"]["version"], "1.1.0");
        assert_eq!(
            doc["importers"]["editor"]["devDependencies"]["adapter"]["version"],
            "1.1.0(runtime@1.0.0)"
        );
        assert!(
            converge(&base, &out, &changes, options)
                .unwrap()
                .documents_equal(&out)
        );
        // Both physical releases exist in the output. Choosing the other
        // slot's instance creates a stale consumer in an otherwise valid graph.
        let mut split = doc.clone();
        split["importers"]["switcher"]["dependencies"]["adapter"]["version"] =
            "1.1.0(runtime@1.0.0)".into();
        assert!(converge(&base, &parse(split), &changes, options).is_err());
        let mut stale_base = base.project().unwrap().clone();
        stale_base["catalogs"]["ci"]["adapter"]["version"] = "1.1.1".into();
        assert!(converge(&parse(stale_base), &installed, &changes, options).is_err());
    }
}

#[test]
fn recovery_can_retain_an_importer_pin_when_its_catalog_entry_is_omitted() {
    let make = |installed| {
        let (lock, root) = graph(installed, "^1", true);
        let mut doc = lock.project().unwrap().clone();
        doc.as_object_mut().unwrap().remove("catalogs");
        (parse(doc), root)
    };
    let (base, before) = make(false);
    let (installed, after) = make(true);
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"dedupePeers":true,"catalog":{"adapter":"^1.1.0"}}),
        &"11.24.0".parse().unwrap(),
    )
    .unwrap();
    let out = converge(
        &base,
        &installed,
        &[change(".", &before, &after)],
        ConvergeOptions {
            configuration: Some(&config),
            ..Default::default()
        },
    )
    .unwrap();
    let doc = out.project().unwrap();
    assert_eq!(
        doc["importers"]["editor"]["devDependencies"]["adapter"]["version"],
        "1.1.0(runtime@1.0.0)"
    );
    assert!(doc.get("catalogs").is_none());
}

#[test]
fn restoring_another_publication_cannot_split_the_peer_its_editor_and_observer_load() {
    let make = |installed| {
        let (input, root) = graph(installed, "^1", false);
        let mut doc = input.project().unwrap().clone();
        let version = if installed { "1.1.1" } else { "1.1.0" };
        let selected = if installed { "2.0.0" } else { "1.0.0" };
        doc["packages"]["runtime@1.0.0"]["peerDependencies"] = json!({"compiler":"*"});
        doc["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove("runtime@1.0.0");
        for v in [selected, "2.0.0"] {
            doc["packages"][format!("compiler@{v}")] =
                json!({"resolution":{"integrity":format!("sha512-compiler-{v}")}});
            doc["snapshots"][format!("compiler@{v}")] = json!({});
            doc["snapshots"][format!("runtime@1.0.0(compiler@{v})")] =
                json!({"dependencies":{"compiler":v}});
        }
        for name in ["bridge", "adapter"] {
            doc["snapshots"][format!("{name}@{version}(runtime@1.0.0)")]["dependencies"]["runtime"] =
                format!("1.0.0(compiler@{selected})").into();
        }
        doc["importers"]["editor"]["devDependencies"]["observer"] =
            json!({"specifier":"1.0.0","version":"1.0.0"});
        doc["packages"]["observer@1.0.0"] = json!({"resolution":{"integrity":"sha512-observer"}});
        doc["snapshots"]["observer@1.0.0"] =
            json!({"dependencies":{"compiler":"2.0.0", "runtime":"1.0.0(compiler@2.0.0)"}});
        (parse(doc), root)
    };
    let (base, before) = make(false);
    let (input, after) = make(true);
    let config = WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
    let options = ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };
    let out = converge(&base, &input, &[change(".", &before, &after)], options).unwrap();
    let doc = out.project().unwrap();
    let adapter = doc["importers"]["editor"]["devDependencies"]["adapter"]["version"]
        .as_str()
        .unwrap();
    let runtime = &doc["snapshots"][format!("adapter@{adapter}")]["dependencies"]["runtime"];
    assert_eq!(runtime, "1.0.0(compiler@2.0.0)");
    assert_eq!(
        runtime,
        &doc["snapshots"]["observer@1.0.0"]["dependencies"]["runtime"]
    );
}

#[test]
fn a_peer_bearing_release_cannot_replace_an_explicitly_linked_descendant_with_a_registry_package() {
    let rules = json!({"adapter@1.1.1>bridge":"link:packages/bridge"});
    let make = |incoming| {
        let (lock, root) = graph(incoming, "^1", false);
        let mut doc = lock.project().unwrap().clone();
        doc["overrides"] = rules.clone();
        doc["importers"]["packages/bridge"] = json!({});
        if incoming {
            doc["snapshots"]["adapter@1.1.1(runtime@1.0.0)"]["dependencies"]["bridge"] =
                "link:packages/bridge".into();
            doc["snapshots"]
                .as_object_mut()
                .unwrap()
                .remove("bridge@1.1.1(runtime@1.0.0)");
            doc["packages"]
                .as_object_mut()
                .unwrap()
                .remove("bridge@1.1.1");
        }
        (parse(doc), root)
    };
    let (base, before) = make(false);
    let (installed, after) = make(true);
    let member = json!({"name":"bridge","version":"1.1.1"});
    let changes = [
        change(".", &before, &after),
        change("packages/bridge", &member, &member),
    ];
    let config =
        WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true,"overrides":rules})).unwrap();
    let out = converge(
        &base,
        &installed,
        &changes,
        ConvergeOptions {
            configuration: Some(&config),
            ..Default::default()
        },
    )
    .unwrap();
    let doc = out.project().unwrap();
    let adapter = doc["importers"]["editor"]["devDependencies"]["adapter"]["version"]
        .as_str()
        .unwrap();
    assert_eq!(
        doc["snapshots"][format!("adapter@{adapter}")]["dependencies"]["bridge"],
        "link:packages/bridge"
    );
}

#[test]
fn restoring_a_peer_consumer_must_not_replace_its_out_of_range_runtime_by_another_one() {
    let make = |host, core: &str| {
        let (input, root) = workspace(host, false);
        let mut doc = input.project().unwrap().clone();
        let inspector = format!("0.1.5(core@{core})");
        doc["importers"]["editor"] =
            json!({"devDependencies":{"inspector":{"specifier":"^0.1.5", "version":inspector}}});
        doc["packages"]["inspector@0.1.5"] = json!({"resolution":{"integrity":"sha512-inspector"},"peerDependencies":{"core":"^0.5.1"}});
        doc["packages"][format!("core@{core}")] =
            json!({"resolution":{"integrity":format!("sha512-core-{core}")}});
        doc["snapshots"][format!("inspector@{inspector}")] = json!({"dependencies":{"core":core}});
        doc["snapshots"][format!("core@{core}")] = json!({});
        (parse(doc), root)
    };
    let (target, before) = make("1.0.0", "1.7.1");
    let (installed, after) = make("2.0.0", "2.2.0-rc.0");
    let config = WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
    let options = ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };
    let changes = [change(".", &before, &after)];
    let result = converge(&target, &installed, &changes, options).unwrap();
    let doc = result.project().unwrap();
    let pin = doc["importers"]["editor"]["devDependencies"]["inspector"]["version"]
        .as_str()
        .unwrap();
    assert_eq!(
        doc["snapshots"][format!("inspector@{pin}")]["dependencies"]["core"],
        "2.2.0-rc.0"
    );
    assert!(
        converge(&target, &result, &changes, options)
            .unwrap()
            .documents_equal(&result)
    );
}
