use super::{change, lock, parse};
use locksmith::{ConvergeOptions, WorkspaceConfig, converge};
use serde_json::json;

#[test]
fn a_forwarded_peer_and_its_plugin_cycle_follow_the_selected_workspace_provider() {
    let document = |root_helper: &str, local: bool, leaf: &str| {
        let helper = if local { "1.0.0" } else { root_helper };
        let backend = |v: &str| format!("1.0.0(helper@{v})");
        let compiler = format!("1.0.0(backend@{})", backend(helper));
        let plugin = format!("1.0.0(backend@{})(compiler@{compiler})", backend(helper));
        let router = format!("1.0.0(compiler@{compiler})");
        let pin = |spec: &str, reference: &str| json!({"specifier":spec,"version":reference});
        let mut importers = json!({
            ".":{"dependencies":{"helper":pin(root_helper,root_helper),"backend":pin("1.0.0",&backend(root_helper))}},
            "app":{"dependencies":{"router":pin("1.0.0",&router)}}
        });
        if local {
            importers["app"]["dependencies"]["backend"] = pin("1.0.0", &backend(helper));
            importers["app"]["dependencies"]["helper"] = pin(helper, helper);
        }
        let mut snapshots = json!({
            format!("router@{router}"):{"optionalDependencies":{"compiler":compiler},"dependencies":{"leaf":leaf}},
            format!("compiler@{compiler}"):{"optional":true,"dependencies":{"plugin":plugin},"transitivePeerDependencies":["backend"]},
            format!("plugin@{plugin}"):{"optional":true,"dependencies":{"compiler":compiler},"optionalDependencies":{"backend":backend(helper)}},
            format!("leaf@{leaf}"): {}
        });
        for v in [root_helper, helper] {
            snapshots[format!("backend@{}", backend(v))] =
                json!({"optionalDependencies":{"helper":v}});
            snapshots[format!("helper@{v}")] = json!({});
        }
        let mut doc = lock(importers, snapshots).project().unwrap().clone();
        for (package, optional, range) in [
            ("backend", "helper", "^1.0.0"),
            ("plugin", "backend", "^1.0.0"),
            ("router", "compiler", "^1.0.0"),
        ] {
            let release = &mut doc["packages"][format!("{package}@1.0.0")];
            release["peerDependencies"] = json!({optional:range});
            release["peerDependenciesMeta"] = json!({optional:{"optional":true}});
        }
        doc["packages"]["plugin@1.0.0"]["peerDependencies"]["compiler"] = "^1.0.0".into();
        parse(doc)
    };
    let manifest = |helper| json!({"dependencies":{"backend":"1.0.0","helper":helper}});
    let before = manifest("1.0.0");
    let after = manifest("1.1.0");
    let changes = [change(".", &before, &after)];
    let config = WorkspaceConfig::default();
    for local in [false, true] {
        let base = document("1.0.0", local, "1.0.0");
        let installed = document("1.1.0", local, "1.1.0");
        let expected = document("1.1.0", local, "1.0.0");
        for no_orphans in [false, true] {
            let options = ConvergeOptions {
                configuration: Some(&config),
                no_orphans,
                ..Default::default()
            };
            let result = converge(&base, &installed, &changes, options).unwrap();
            assert_eq!(
                result.project(),
                expected.project(),
                "local backend {local}"
            );
            assert!(
                converge(&base, &result, &changes, options)
                    .unwrap()
                    .documents_equal(&result)
            );
        }
    }
}

#[test]
fn new_importer_dependencies_keep_native_peers_when_projected_children_conflict() {
    let old = json!({"dependencies":{"host":"*"}});
    let new = json!({"dependencies":{"host":"*","sdk":"1.0.0"}});
    let mut baseline = json!({"lockfileVersion":"9.0",
        "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false,"dedupePeers":true},
        "importers":{".":{}}, "packages":{"host@1.0.0":{"resolution":{"integrity":"sha512-host1"}}},
        "snapshots":{"host@1.0.0":{}}});
    let mut installed = baseline.clone();
    installed["packages"] = json!({
        "sdk@1.0.0":{"resolution":{"integrity":"sha512-sdk"}},
        "plugin@1.0.0":{"resolution":{"integrity":"sha512-plugin"},"peerDependencies":{"host":"*"}}
    });
    installed["snapshots"] = json!({});
    for (app, host, leaf) in [("a", "2.0.0", "1.0.0"), ("b", "3.0.0", "1.1.0")] {
        baseline["importers"][app] =
            json!({"dependencies":{"host":{"specifier":"*","version":"1.0.0"}}});
        let bound = format!("1.0.0(host@{host})");
        installed["importers"][app] = json!({"dependencies":{
            "host":{"specifier":"*","version":host}, "sdk":{"specifier":"1.0.0","version":bound}
        }});
        for (name, version) in [("host", host), ("leaf", leaf)] {
            let release = format!("{name}@{version}");
            installed["packages"][&release] =
                json!({"resolution":{"integrity":format!("sha512-{release}")}});
            installed["snapshots"][&release] = json!({});
        }
        installed["snapshots"][format!("sdk@{bound}")] = json!({
            "dependencies":{"plugin":bound},"transitivePeerDependencies":["host"]});
        installed["snapshots"][format!("plugin@{bound}")] = json!({
            "dependencies":{"host":host,"leaf":leaf}});
    }
    let base = parse(baseline);
    let native = parse(installed);
    let config = WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
    let changes = ["a", "b"].map(|id| change(id, &old, &new));
    let options = ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };
    assert!(matches!(
        converge(&base, &native, &changes, Default::default()),
        Err(locksmith::LockfileError::ResolutionRequired { .. })
    ));
    let result = converge(&base, &native, &changes, options).unwrap();
    // Projecting both roots onto host@1 would assign the same plugin snapshot
    // two different ordinary leaf releases. Both installed contexts are witnessed.
    assert!(result.documents_equal(&native));
    assert!(
        converge(&base, &result, &changes, options)
            .unwrap()
            .documents_equal(&result)
    );
    let mut broken = native.project().unwrap().clone();
    broken["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("leaf@1.1.0");
    assert!(matches!(
        converge(&base, &parse(broken), &changes, options),
        Err(locksmith::LockfileError::InvalidGraph(_))
    ));
}

#[test]
fn a_peer_of_a_peer_uses_the_final_workspace_provider_on_the_first_convergence() {
    let document = |root: &str, nested: &str, leaf: &str, local_host: bool, root_kit: bool| {
        let host = format!("{root}(renderer@1.0.0)");
        let private_host = format!("{nested}(renderer@2.0.0)");
        let adapter = format!("1.0.0(host@{private_host})");
        let kit = format!("1.0.0(adapter@{adapter})");
        let suite = format!("1.0.0(host@{host})(kit@{kit})");
        let mut snapshots = json!({
            "renderer@1.0.0":{}, "renderer@2.0.0":{}, format!("leaf@{leaf}"): {},
            format!("host@{host}"): {"dependencies":{"renderer":"1.0.0"}},
            format!("host@{private_host}"): {"dependencies":{"renderer":"2.0.0"}},
            format!("adapter@{adapter}"): {"dependencies":{"host":private_host}},
            format!("shim@{kit}"): {"dependencies":{"adapter":adapter}},
            format!("kit@{kit}"): {
                "dependencies":{"shim":kit,"leaf":leaf,"renderer":"2.0.0"},
                "transitivePeerDependencies":["adapter"]
            },
            format!("suite@{suite}"): {"dependencies":{"host":host,"kit":kit}}
        });
        if local_host {
            snapshots[format!("kit@{kit}")]["dependencies"]["host"] = private_host.into();
        }
        let mut doc = lock(
            json!({
                ".":{"dependencies":{"host":{"specifier":root,"version":host},
                    "renderer":{"specifier":"1.0.0","version":"1.0.0"}}},
                "app":{"dependencies":{
                    "kit":{"specifier":"1.0.0","version":kit},
                    "suite":{"specifier":"1.0.0","version":suite}
                }}
            }),
            snapshots,
        )
        .project()
        .unwrap()
        .clone();
        if root_kit {
            let supplied = doc["importers"]["app"]["dependencies"]
                .as_object_mut()
                .unwrap()
                .remove("kit")
                .unwrap();
            doc["importers"]["."]["dependencies"]["kit"] = supplied;
        }
        for (name, peers) in [
            ("adapter", json!({"host":"*"})),
            ("shim", json!({"adapter":"*"})),
            ("suite", json!({"host":"*","kit":"*"})),
        ] {
            doc["packages"][format!("{name}@1.0.0")]["peerDependencies"] = peers;
        }
        for release in [root, nested] {
            doc["packages"][format!("host@{release}")]["peerDependencies"] =
                json!({"renderer":"*"});
        }
        parse(doc)
    };
    let manifest = |version, root_kit| {
        let mut manifest = json!({"dependencies":{"host":version,"renderer":"1.0.0"}});
        if root_kit {
            manifest["dependencies"]["kit"] = "1.0.0".into();
        }
        manifest
    };
    let config = WorkspaceConfig::default();
    let options = ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };
    for (local_host, root_kit) in [(false, false), (true, false), (false, true)] {
        let before = manifest("1.0.0", root_kit);
        let after = manifest("2.0.0", root_kit);
        let changes = [change(".", &before, &after)];
        let base = document("1.0.0", "1.0.0", "1.0.0", local_host, root_kit);
        let installed = document("2.0.0", "2.0.0", "1.1.0", local_host, root_kit);
        // The nested host keeps its private renderer. An ordinary host supplied
        // by the kit also keeps its independently selected baseline release.
        let nested = if local_host { "1.0.0" } else { "2.0.0" };
        let expected = document("2.0.0", nested, "1.0.0", local_host, root_kit);
        let result = converge(&base, &installed, &changes, options).unwrap();
        assert_eq!(
            result.project(),
            expected.project(),
            "local host {local_host}, workspace kit {root_kit}"
        );
        assert!(
            converge(&base, &result, &changes, options)
                .unwrap()
                .documents_equal(&result)
        );
    }
}
