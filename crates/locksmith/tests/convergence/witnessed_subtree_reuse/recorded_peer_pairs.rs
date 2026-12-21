use super::{
    ADDED, BASE, branch, child_bindings, installed_graph, installed_workspaces, json, pin,
    renderer, suite,
};
use serde_json::Value;

const OUTER_ENGINE: &str = "3.0.0";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum History {
    Split,
    SplitWithImporterRenderer,
    InstalledShared,
    TargetShared,
    OtherImporter,
    OtherDependencyGroup,
    OtherSuiteRelease,
    OrdinarySupplier,
    NearerOrdinarySupplier,
}

fn add_renderer(doc: &mut Value, engine: &str) -> String {
    let reference = renderer(engine);
    doc["packages"][format!("engine@{engine}")] = json!({"resolution":{"integrity":"sha512-test"}});
    doc["snapshots"][format!("engine@{engine}")] = json!({});
    doc["snapshots"][format!("renderer@{reference}")] = json!({"dependencies":{"engine":engine}});
    reference
}

// Two renderer@1 instances can load different engines. The sdk receives a
// renderer as a peer; its ordinary card dependency leads to a suite which
// also receives a renderer. Both keys expose only the renderer release.
// The edit upgrades sdk and card and introduces a fresh automatic host.
fn graph(history: History, incoming: bool) -> Value {
    let mut doc = branch(incoming, false);
    // Keep the outer renderer independently installed even in the history
    // where the old sdk and suite shared the stable renderer.
    let retained = add_renderer(&mut doc, OUTER_ENGINE);
    doc["importers"]["palette"] = json!({"dependencies":{
        "renderer":pin(BASE, &retained),"engine":pin(OUTER_ENGINE, OUTER_ENGINE)
    }});
    let outer_engine = match history {
        History::InstalledShared => ADDED,
        History::TargetShared if !incoming => BASE,
        _ => OUTER_ENGINE,
    };
    let mut add_sdk = |id: &str, version: &str, host: &str, engine: &str| {
        let outer = add_renderer(&mut doc, engine);
        let inherited = history != History::OrdinarySupplier;
        let suffix = format!("(host@{host})(renderer@{BASE})");
        let sdk = if inherited {
            format!("{version}{suffix}")
        } else {
            format!("{version}(host@{host})")
        };
        let near_supplier =
            history == History::NearerOrdinarySupplier && id == "feature" && incoming;
        let card = if near_supplier {
            format!("{version}(host@{host})")
        } else {
            format!("{version}{suffix}")
        };
        doc["packages"][format!("sdk@{version}")] =
            json!({"resolution":{"integrity":format!("sha512-sdk-{version}")}});
        if inherited {
            doc["packages"][format!("sdk@{version}")]["peerDependencies"] = json!({"renderer":"1"});
        }
        doc["packages"][format!("card@{version}")] =
            json!({"resolution":{"integrity":format!("sha512-card-{version}")}});
        let group = if history == History::OtherDependencyGroup && !incoming {
            "optionalDependencies"
        } else {
            "dependencies"
        };
        let sdk_record = &mut doc["snapshots"][format!("sdk@{sdk}")];
        *sdk_record =
            json!({"dependencies":{"renderer":outer},"transitivePeerDependencies":["host"]});
        sdk_record[group]["card"] = card.as_str().into();
        let mut selected_suite = suite(host, false);
        if history == History::OtherSuiteRelease && !incoming {
            let older = selected_suite.replacen(BASE, "0.9.0", 1);
            let mut body = doc["snapshots"][format!("suite@{selected_suite}")].clone();
            body["dependencies"]["renderer"] = renderer(OUTER_ENGINE).into();
            doc["packages"]["suite@0.9.0"] = doc["packages"]["suite@1.0.0"].clone();
            doc["packages"]["suite@0.9.0"]["resolution"]["integrity"] = "sha512-suite-old".into();
            doc["snapshots"][format!("suite@{older}")] = body;
            selected_suite = older;
        }
        let card_record = &mut doc["snapshots"][format!("card@{card}")];
        *card_record = json!({"dependencies":{"suite":selected_suite},"transitivePeerDependencies":["host","renderer"]});
        if near_supplier {
            card_record["dependencies"]["renderer"] = renderer(host).into();
            card_record["transitivePeerDependencies"] = json!(["host"]);
        }
        doc["importers"][id]["dependencies"] = json!({"sdk":pin(version, &sdk)});
        if history == History::SplitWithImporterRenderer {
            doc["importers"][id]["dependencies"]["renderer"] = pin(BASE, &outer);
            doc["importers"][id]["dependencies"]["engine"] = pin(engine, engine);
        }
    };
    if history == History::OtherImporter {
        add_sdk("archive", BASE, BASE, OUTER_ENGINE);
        if !incoming {
            return doc;
        }
    }
    let version = if incoming { ADDED } else { BASE };
    add_sdk("feature", version, version, outer_engine);
    doc
}

fn feature_bindings(doc: &Value) -> (&Value, &Value, &Value) {
    let sdk = doc["importers"]["feature"]["dependencies"]["sdk"]["version"]
        .as_str()
        .unwrap();
    let edges = &doc["snapshots"][format!("sdk@{sdk}")]["dependencies"];
    let outer = edges["renderer"].as_str().unwrap();
    let card = edges["card"].as_str().unwrap();
    for selected in [sdk, card] {
        assert_eq!(
            selected.split('(').next(),
            Some(ADDED),
            "the SDK upgrade must keep both new releases"
        );
    }
    let suite = doc["snapshots"][format!("card@{card}")]["dependencies"]["suite"]
        .as_str()
        .unwrap();
    let (host, inner_engine) = child_bindings(doc, suite);
    (
        &doc["snapshots"][format!("renderer@{outer}")]["dependencies"]["engine"],
        inner_engine,
        host,
    )
}

#[test]
fn an_inherited_renderer_pair_can_be_restored_only_on_the_path_that_recorded_it() {
    for history in [
        History::Split,
        History::SplitWithImporterRenderer,
        History::InstalledShared,
        History::TargetShared,
        History::OtherImporter,
        History::OtherDependencyGroup,
        History::OtherSuiteRelease,
        History::OrdinarySupplier,
        History::NearerOrdinarySupplier,
    ] {
        let target = graph(history, false);
        let candidate = graph(history, true);
        let result = installed_graph(&target, &candidate);
        let doc = result.project().unwrap();
        let (outer, inner, host) = feature_bindings(doc);
        assert_eq!(
            outer,
            if history == History::InstalledShared {
                ADDED
            } else {
                OUTER_ENGINE
            },
            "{history:?}"
        );
        let restored = matches!(history, History::Split | History::SplitWithImporterRenderer);
        let expected = if restored { BASE } else { ADDED };
        assert_eq!(inner, expected, "{history:?}: inner renderer engine");
        assert_eq!(host, expected, "{history:?}: plugin host");
    }
}

#[test]
fn a_shared_suite_respects_the_renderer_supplied_by_a_second_workspace() {
    fn with_viewer(incoming: bool, engine: &str) -> Value {
        let mut doc = graph(History::SplitWithImporterRenderer, incoming);
        let version = if incoming { ADDED } else { BASE };
        let viewer = format!("{version}(host@{version})");
        doc["importers"]["viewer"]["dependencies"]["viewer"] = pin(version, &viewer);
        doc["packages"][format!("viewer@{version}")] =
            json!({"resolution":{"integrity":format!("sha512-viewer-{version}")}});
        doc["snapshots"][format!("viewer@{viewer}")] = json!({
            "dependencies":{"engine":engine,"renderer":renderer(engine),"suite":suite(version, false)},
            "transitivePeerDependencies":["host"]
        });
        doc
    }

    let target = with_viewer(false, BASE);
    for viewer_engine in [BASE, ADDED] {
        let candidate = with_viewer(true, viewer_engine);
        let result = installed_workspaces(&target, &candidate, &["feature", "viewer"]);
        let doc = result.project().unwrap();
        let viewer = doc["importers"]["viewer"]["dependencies"]["viewer"]["version"]
            .as_str()
            .unwrap();
        let deps = &doc["snapshots"][format!("viewer@{viewer}")]["dependencies"];
        let suite = deps["suite"].as_str().unwrap();
        let (host, inner_engine) = child_bindings(doc, suite);
        assert_eq!(deps["renderer"], renderer(viewer_engine));
        assert_eq!(inner_engine, viewer_engine);
        assert_eq!(host, viewer_engine);
        let (outer, inner, feature_host) = feature_bindings(doc);
        assert_eq!(outer, OUTER_ENGINE);
        if viewer_engine == BASE {
            assert_eq!(inner, BASE);
            assert_eq!(feature_host, BASE);
        }
    }
}

#[test]
fn a_restored_gallery_keeps_its_suites_renderer_when_the_importer_adds_another_one() {
    let make = |installed: bool| {
        let mut doc = branch(installed, false);
        let release = if installed { ADDED } else { BASE };
        let sdk = format!("{release}(suite@{BASE})");
        let gallery = format!("{BASE}(suite@{BASE})");
        doc["importers"]["feature"]["dependencies"] = json!({"sdk":pin(release,&sdk)});
        if installed {
            let outer = add_renderer(&mut doc, OUTER_ENGINE);
            let deps = &mut doc["importers"]["feature"]["dependencies"];
            deps["renderer"] = pin(BASE, &outer);
            deps["engine"] = pin(OUTER_ENGINE, OUTER_ENGINE);
        }
        doc["packages"][format!("sdk@{release}")] =
            json!({"resolution":{"integrity":format!("sha512-sdk-{release}")}});
        doc["packages"]["gallery@1.0.0"] =
            json!({"resolution":{"integrity":"sha512-gallery"},"peerDependencies":{"suite":"1"}});
        doc["snapshots"][format!("sdk@{sdk}")] =
            json!({"dependencies":{"gallery":gallery},"transitivePeerDependencies":["suite"]});
        doc["snapshots"][format!("gallery@{gallery}")] =
            json!({"dependencies":{"suite":suite(release,false)}});
        doc
    };
    let target = make(false);
    let input = make(true);
    let out = installed_graph(&target, &input);
    let doc = out.project().unwrap();
    let root = &doc["importers"]["feature"]["dependencies"];
    let sdk = root["sdk"]["version"].as_str().unwrap();
    let gallery = &doc["snapshots"][format!("sdk@{sdk}")]["dependencies"]["gallery"];
    let chosen_suite = &doc["snapshots"][format!("gallery@{}", gallery.as_str().unwrap())]["dependencies"]
        ["suite"];
    assert_eq!(
        chosen_suite,
        &target["importers"]["stable"]["dependencies"]["suite"]["version"]
    );
    let (host, engine) = child_bindings(doc, chosen_suite.as_str().unwrap());
    assert_eq!(host, BASE);
    assert_eq!(engine, BASE);
    assert_eq!(root["renderer"]["version"], renderer(OUTER_ENGINE));
}
