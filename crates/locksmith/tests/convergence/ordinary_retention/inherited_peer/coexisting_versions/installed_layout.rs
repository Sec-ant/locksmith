use super::{change, parse, reconcile, workspace};
use locksmith::{ConvergeOptions, WorkspaceConfig, converge};
use serde_json::{Value, json};

#[test]
fn both_logger_releases_can_keep_the_same_flattened_tracer_selected_by_a_new_debug_user() {
    let material = |added, painter| {
        let mut doc = workspace(added, painter, false);
        let old_key = format!("tracer@1.0.0(debug@4.0.0(painter@{painter}))");
        let mut record = doc["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove(&old_key)
            .unwrap();
        record["dependencies"]["painter"] = Value::from(painter);
        let tracer = "1.0.0(debug@4.0.0)";
        doc["snapshots"][format!("tracer@{tracer}")] = record;
        for k in ["logger@1.0.0", "logger@1.1.0"] {
            doc["snapshots"][k]["dependencies"]["tracer"] = tracer.into();
        }
        if added {
            doc["importers"]["feature"]["dependencies"]["tracer"]["version"] = tracer.into();
        }
        doc["importers"]["debug-user"] = if added {
            json!({"dependencies":{"debug":{"specifier":"4.0.0","version":format!("4.0.0(painter@{painter})")},"painter":{"specifier":painter,"version":painter}}})
        } else {
            json!({})
        };
        if added {
            for key in [
                format!("debug@4.0.0(painter@{painter})"),
                format!("painter@{painter}"),
            ] {
                doc["snapshots"][key]
                    .as_object_mut()
                    .unwrap()
                    .remove("optional");
            }
        }
        parse(doc)
    };
    let base = material(false, "1.0.0");
    let installed = material(true, "2.0.0");
    let empty = json!({});
    let feature = json!({"dependencies":{"sdk":"1.0.0","tracer":"1.0.0"}});
    let debugger = json!({"dependencies":{"debug":"4.0.0","painter":"2.0.0"}});
    let changes = [
        change("feature", &empty, &feature),
        change("debug-user", &empty, &debugger),
    ];
    let config = WorkspaceConfig::default();
    let options = ConvergeOptions {
        configuration: Some(&config),
        no_orphans: true,
        ..Default::default()
    };
    let result = converge(&base, &installed, &changes, options).unwrap();
    assert!(result.documents_equal(&installed));
    assert!(
        converge(&base, &result, &changes, options)
            .unwrap()
            .documents_equal(&result)
    );
}

#[test]
fn the_final_owner_must_not_supply_a_newly_unbound_peer_through_an_old_tarball_alias() {
    let make = |added: bool, painter: &str| {
        let mut doc = workspace(added, painter, false);
        doc["importers"]["local"] = json!({});
        doc["importers"]["viewer"] = json!({"dependencies":{"local":{"specifier":"^1","version":if added{"1.1.0"}else{"link:../local"}}}});
        // Both locks use the same filename. Each records the published name in its alias pin.
        let actual = if added { "hue" } else { "color" };
        let key = format!("{actual}@file:vendor/palette.tgz");
        doc["importers"]["viewer"]["dependencies"]["palette"] =
            json!({"specifier":"file:../vendor/palette.tgz","version":key});
        doc["packages"][&key] = json!({"version":"3.0.0","resolution":{"tarball":"file:vendor/palette.tgz","integrity":format!("sha512-{actual}")}});
        doc["snapshots"][key] = json!({});
        if added {
            doc["packages"]["local@1.1.0"] = doc["packages"]["sdk@1.0.0"].clone();
            doc["snapshots"]["local@1.1.0"] = json!({"dependencies":{"logger":"1.1.0"}});
        }
        parse(doc)
    };
    let base = make(false, "1.0.0");
    let native = make(true, "2.0.0");
    let empty = json!({});
    let old_local = json!({"name":"local","version":"1.0.0"});
    let new_local = json!({"name":"local","version":"2.0.0"});
    let feature = json!({"dependencies":{"sdk":"1.0.0","tracer":"1.0.0"}});
    let owner = json!({"dependencies":{"local":"^1","palette":"file:../vendor/palette.tgz"}});
    let changes = [
        change("local", &old_local, &new_local),
        change("feature", &empty, &feature),
        change("viewer", &owner, &owner),
    ];
    let config = WorkspaceConfig::from_pnpm(&json!({"linkWorkspacePackages":true})).unwrap();
    let opts = ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };
    let output = converge(&base, &native, &changes, opts).unwrap();
    let doc = output.project().unwrap();
    assert_eq!(
        doc["importers"]["viewer"],
        native.project().unwrap()["importers"]["viewer"]
    );
    assert_eq!(
        doc["snapshots"]["sdk@1.0.0"]["dependencies"]["logger"],
        "1.1.0"
    );
    assert!(
        converge(&base, &output, &changes, opts)
            .unwrap()
            .documents_equal(&output)
    );
}

#[test]
fn a_flattened_writer_with_two_concrete_layouts_retains_both_installed_consumers() {
    let make = |added: bool, paint: &str, layout: &str| {
        let mut doc = workspace(added, paint, false);
        let immutable = doc["packages"]["sdk@1.0.0"].clone();
        let writer = format!("1.0.0(layout@{layout})");
        doc["snapshots"]["logger@1.0.0"]["dependencies"]["writer"] = writer.clone().into();
        doc["packages"]["writer@1.0.0"] = immutable.clone();
        let mut children = json!({});
        for (n, seed) in [("first", "1.0.0"), ("second", "2.0.0")] {
            let host = format!("{layout}(seed@{seed})");
            let printer = format!("1.0.0(layout@{host})");
            children[n] = printer.clone().into();
            doc["packages"][format!("{n}@1.0.0")] =
                json!({"resolution":immutable["resolution"],"peerDependencies":{"layout":"*"}});
            doc["snapshots"][format!("{n}@{printer}")] = json!({"dependencies":{"layout":host}});
            doc["packages"][format!("layout@{layout}")] =
                json!({"resolution":immutable["resolution"],"peerDependencies":{"seed":"*"}});
            doc["snapshots"][format!("layout@{host}")] = json!({"dependencies":{"seed":seed}});
            doc["packages"][format!("seed@{seed}")] = immutable.clone();
            doc["snapshots"][format!("seed@{seed}")] = json!({});
        }
        doc["snapshots"][format!("writer@{writer}")] =
            json!({"dependencies":children,"transitivePeerDependencies":["layout"]});
        parse(doc)
    };
    let base = make(false, "1.0.0", "1.0.0");
    let installed = make(true, "2.0.0", "2.0.0");
    let manifest = json!({"sdk":"1.0.0","tracer":"1.0.0"});
    let out = reconcile(&base, &installed, &manifest).unwrap();
    let snapshots = &out.project().unwrap()["snapshots"];
    let writer = snapshots["logger@1.0.0"]["dependencies"]["writer"]
        .as_str()
        .unwrap();
    assert_eq!(writer, "1.0.0(layout@2.0.0)");
    for (name, seed) in [("first", "1.0.0"), ("second", "2.0.0")] {
        let printer = snapshots[format!("writer@{writer}")]["dependencies"][name]
            .as_str()
            .unwrap();
        assert_eq!(
            snapshots[format!("{name}@{printer}")]["dependencies"]["layout"],
            format!("2.0.0(seed@{seed})")
        );
    }
    assert!(
        reconcile(&base, &out, &manifest)
            .unwrap()
            .documents_equal(&out)
    );
}

#[test]
fn a_local_layout_cannot_remove_the_last_installed_owner_of_a_coexisting_release() {
    let source = |added: bool, painter: &str| {
        let mut doc = workspace(added, painter, false);
        let projects = doc["importers"].as_object_mut().unwrap();
        projects.remove("old-logger");
        projects.remove("new-logger");
        let pin = if added { "1.0.0" } else { "1.1.0" };
        doc["importers"]["other"] =
            json!({"dependencies":{"logger":{"specifier":"^1","version":pin}}});
        parse(doc)
    };
    let base = source(false, "1.0.0");
    let native = source(true, "2.0.0");
    let manifest = json!({"sdk":"1.0.0","tracer":"1.0.0"});
    let out = reconcile(&base, &native, &manifest).unwrap();
    let doc = out.project().unwrap();
    assert_eq!(
        doc["importers"]["other"],
        native.project().unwrap()["importers"]["other"]
    );
    assert_eq!(
        doc["snapshots"]["sdk@1.0.0"]["dependencies"]["logger"],
        "1.1.0"
    );
    assert_eq!(
        doc["snapshots"]["logger@1.0.0"],
        native.project().unwrap()["snapshots"]["logger@1.0.0"]
    );
    assert_eq!(
        doc["snapshots"]["logger@1.1.0"],
        native.project().unwrap()["snapshots"]["logger@1.1.0"]
    );
    assert!(
        reconcile(&base, &out, &manifest)
            .unwrap()
            .documents_equal(&out)
    );
}

#[test]
fn a_retired_sdk_leaves_both_independently_owned_logger_releases_at_their_prior_bindings() {
    let make = |added| {
        let (version, painter) = if added {
            ("1.1.0", "2.0.0")
        } else {
            ("1.0.0", "1.0.0")
        };
        let mut doc = workspace(added, painter, false);
        let deps = json!({
            "validator":{"specifier":"1.0.0","version":"1.0.0(host@2.0.0)"},
            "host":{"specifier":"2.0.0","version":"2.0.0"},
            "processor":{"specifier":"1.0.0","version":"1.0.0"}
        });
        doc["importers"]["stable"]["dependencies"] = deps.clone();
        if added {
            doc["importers"]["feature"]["dependencies"] = deps;
        }
        let publication = doc["packages"]["sdk@1.0.0"].clone();
        let tool = format!("tool@{version}");
        let checker = format!("checker@{version}");
        for package in [
            "validator@1.0.0",
            "processor@1.0.0",
            "host@2.0.0",
            "worker@1.0.0",
            &tool,
            &checker,
        ] {
            doc["packages"][package] = publication.clone();
        }
        let package = &mut doc["packages"][checker];
        package["peerDependencies"]["host"] = if added { "^1 || ^2" } else { "^1" }.into();
        package["peerDependenciesMeta"]["host"] = json!({"optional":true});
        if added {
            package["peerDependencies"]["feature"] = "^1".into();
            package["peerDependenciesMeta"]["feature"] = json!({"optional":true});
        }
        doc["packages"]["worker@1.0.0"]["peerDependencies"] = json!({"tool":"^1"});
        let snapshots = &mut doc["snapshots"];
        let worker = format!("1.0.0(tool@{version})");
        let checker_pin = format!("{version}(host@2.0.0)");
        let checker = format!("checker@{checker_pin}");
        let inherited = if added {
            &["feature", "host"][..]
        } else {
            &["host"][..]
        };
        snapshots["validator@1.0.0(host@2.0.0)"] =
            json!({"dependencies":{"checker":checker_pin}, "transitivePeerDependencies":inherited});
        snapshots["host@2.0.0"] = json!({});
        snapshots[&checker] = json!({"dependencies":{"host":"2.0.0"}});
        snapshots["processor@1.0.0"] =
            json!({"dependencies":{"worker":worker}, "transitivePeerDependencies":["tool"]});
        snapshots[format!("worker@{worker}")] = json!({"dependencies":{"tool":version}});
        snapshots[&tool] = json!({});
        // The SDK belongs to the old checker and to the newly installed tool.
        let owner = if added { tool } else { checker };
        snapshots[owner]["dependencies"]["sdk"] = "1.0.0".into();
        parse(doc)
    };
    let base = make(false);
    let native = make(true);
    let before = json!({});
    let after = json!({"dependencies":{"validator":"1.0.0","processor":"1.0.0","host":"2.0.0"}});
    let changes = [change("feature", &before, &after)];
    let config = WorkspaceConfig::default();
    let options = ConvergeOptions {
        configuration: Some(&config),
        no_orphans: true,
        ..Default::default()
    };
    let result = converge(&base, &native, &changes, options).unwrap();
    let snapshots = &result.project().unwrap()["snapshots"];
    assert_eq!(
        snapshots["validator@1.0.0(host@2.0.0)"]["dependencies"]["checker"],
        "1.1.0(host@2.0.0)"
    );
    assert_eq!(
        snapshots["processor@1.0.0"]["dependencies"]["worker"],
        "1.0.0(tool@1.0.0)"
    );
    assert!(snapshots.get("sdk@1.0.0").is_none());
    for key in ["logger@1.0.0", "logger@1.1.0"] {
        assert_eq!(
            snapshots[key]["dependencies"]["tracer"],
            base.project().unwrap()["snapshots"][key]["dependencies"]["tracer"]
        );
    }
    assert!(
        converge(&base, &result, &changes, options)
            .unwrap()
            .documents_equal(&result)
    );
}
