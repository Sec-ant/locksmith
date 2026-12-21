use super::super::OUTER;
use super::{
    ADDED, BASE, feature_suites, installed_graph, json, pin, relay, renderer, suite, workspace,
};
use crate::lock;
use crate::witnessed_subtree_reuse::branch;

#[test]
fn a_nearer_alias_of_the_same_renderer_release_cannot_override_the_importers_concrete_renderer() {
    let target = branch(false, false);
    let mut input = branch(true, false);
    let kit = format!("{BASE}(host@{ADDED})(renderer@{BASE})");
    input["importers"]["feature"]["dependencies"] = json!({
        "kit":pin(BASE, &kit), "renderer":pin(BASE, &renderer(ADDED)), "engine":pin(ADDED, ADDED)
    });
    input["packages"]["kit@1.0.0"] = json!({"resolution":{"integrity":"sha512-kit"}});
    input["snapshots"][format!("kit@{kit}")] = json!({"dependencies":{
        "drawing-kit":format!("renderer@{}",renderer(BASE)), "engine":BASE, "suite":kit
    },"transitivePeerDependencies":["host","renderer"]});

    let out = installed_graph(&target, &input);
    let doc = out.project().unwrap();
    let feature = &doc["importers"]["feature"]["dependencies"];
    let kit = feature["kit"]["version"].as_str().unwrap();
    let local = &doc["snapshots"][format!("kit@{kit}")]["dependencies"];
    let suite = local["suite"].as_str().unwrap();
    let received = &doc["snapshots"][format!("suite@{suite}")]["dependencies"]["renderer"];
    assert_eq!(received, &feature["renderer"]["version"]);
    assert_eq!(local["drawing-kit"], format!("renderer@{}", renderer(BASE)));
    assert_eq!(received.as_str().unwrap(), renderer(ADDED));
}

fn dashboard(added: bool, host: &str) -> serde_json::Value {
    let alpha = |version: &str| format!("{BASE}(host@{version})");
    let stable = alpha(BASE);
    let mut importers = json!({".":{},"archive":{"dependencies":{
        "host":pin(BASE,BASE),"alpha":pin(BASE,&stable),"bravo":pin(BASE,&stable)
    }},"feature":{}});
    let mut snapshots = json!({"host@1.0.0":{},
        format!("alpha@{stable}"):{"dependencies":{"host":BASE}},
        format!("bravo@{stable}"):{"dependencies":{"host":BASE}}
    });
    if added {
        let provider = alpha(host);
        let reader = format!("{BASE}(alpha@{provider})");
        let dashboard = format!("{reader}(host@{host})");
        importers["feature"]["dependencies"]["dashboard"] = pin(BASE, &dashboard);
        snapshots[format!("dashboard@{dashboard}")] = json!({"dependencies":{
            "bravo":provider,"drawing-kit":format!("alpha@{provider}"),"reader":reader
        },"transitivePeerDependencies":["alpha","host"]});
        snapshots[format!("reader@{reader}")] = json!({"dependencies":{"alpha":provider}});
        snapshots[format!("bravo@{provider}")] = json!({"dependencies":{"host":host}});
        snapshots[format!("alpha@{provider}")] = json!({"dependencies":{"host":host}});
        snapshots[format!("host@{host}")] = json!({});
    }
    let mut doc = lock(importers, snapshots).project().unwrap().clone();
    for name in ["alpha", "bravo"] {
        doc["packages"][format!("{name}@{BASE}")]["peerDependencies"] = json!({"host":"*"});
    }
    if added {
        doc["packages"]["reader@1.0.0"]["peerDependencies"] = json!({"alpha":"*"});
    }
    doc["settings"] = json!({"autoInstallPeers":true,"excludeLinksFromLockfile":false});
    doc
}

#[test]
fn the_only_remaining_alpha_instance_supplies_both_its_alias_and_its_sibling_peer() {
    let target = dashboard(false, BASE);
    let input = dashboard(true, ADDED);
    let out = installed_graph(&target, &input);
    let doc = out.project().unwrap();
    let chosen = doc["importers"]["feature"]["dependencies"]["dashboard"]["version"]
        .as_str()
        .unwrap();
    let siblings = &doc["snapshots"][format!("dashboard@{chosen}")]["dependencies"];
    let reader = siblings["reader"].as_str().unwrap();
    let bound = doc["snapshots"][format!("reader@{reader}")]["dependencies"]["alpha"]
        .as_str()
        .unwrap();
    assert_eq!(siblings["drawing-kit"], format!("alpha@{bound}"));
    assert_eq!(
        doc["snapshots"][format!("alpha@{bound}")]["dependencies"]["host"],
        BASE
    );
    assert_eq!(doc, &dashboard(true, BASE));
}

#[test]
fn an_ordinary_npm_alias_does_not_prove_its_concrete_suite_should_replace_the_shared_one() {
    let make = |release: &str, host: &str, canonical_root: bool| {
        let mut doc = workspace(release, host, false);
        doc["packages"]["gallery@1.0.0"]["peerDependencies"]["suite"] = "*".into();
        if host == ADDED {
            let mut local = doc["snapshots"][format!("suite@{}", suite(host, BASE))].clone();
            local["dependencies"]["paint"] = format!("{BASE}(style@{ADDED})").into();
            doc["snapshots"][format!("suite@{}", suite(host, ADDED))] = local;
        }
        for (parent_host, mode) in [(BASE, BASE), (host, release)] {
            let key = format!("relay@{}", relay(parent_host, mode, false));
            doc["snapshots"][key]["dependencies"]["drawing-kit"] =
                format!("suite@{}", suite(parent_host, ADDED)).into();
        }
        if canonical_root {
            let root_suite = format!("{ADDED}(host@{BASE})(renderer@{BASE})(style@{BASE})");
            doc["importers"]["feature"]["dependencies"]["suite"] = pin(ADDED, &root_suite);
            doc["packages"]["suite@2.0.0"] = doc["packages"]["suite@1.0.0"].clone();
            doc["packages"]["suite@2.0.0"]["resolution"]["integrity"] = "sha512-suite2".into();
            let mut body = doc["snapshots"][format!("suite@{}", suite(BASE, BASE))].clone();
            body["dependencies"]["renderer"] = renderer(OUTER).into();
            doc["snapshots"][format!("suite@{root_suite}")] = body;
        }
        doc
    };
    let target = make(BASE, BASE, false);
    for canonical_root in [true, false] {
        let input = make(ADDED, ADDED, canonical_root);
        let out = installed_graph(&target, &input);
        let doc = out.project().unwrap();
        let feature = &doc["importers"]["feature"]["dependencies"];
        let sdk = feature["sdk"]["version"].as_str().unwrap();
        let relay = doc["snapshots"][format!("sdk@{sdk}")]["dependencies"]["relay"]
            .as_str()
            .unwrap();
        let alias = &doc["snapshots"][format!("relay@{relay}")]["dependencies"]["drawing-kit"];
        let [short, long] = feature_suites(doc);
        // pnpm can use the alias as a fallback. It cannot force gallery to
        // load that instance when the shared input and native choice differ.
        assert_ne!(
            alias,
            &format!("suite@{long}"),
            "canonical at root = {canonical_root}"
        );
        assert!(short == long || feature["suite"]["version"] == long);
    }
}

fn forwarding_preview(doc: &mut serde_json::Value, installed: bool) {
    doc["packages"]["relay@1.0.0"]["peerDependencies"] = json!({"preview":"*"});
    doc["packages"]["relay@1.0.0"]["peerDependenciesMeta"] = json!({"preview":{"optional":true}});
    let states = doc["snapshots"].as_object_mut().unwrap();
    for (key, body) in &mut *states {
        if key.starts_with("gallery@") {
            body["transitivePeerDependencies"] = json!(["host", "mode", "preview"]);
        } else if key.starts_with("sdk@") {
            body["transitivePeerDependencies"] =
                json!(["host", "mode", "preview", "style", "suite"]);
        }
    }
    if !installed {
        return;
    }
    let selected = suite(ADDED, ADDED);
    let mut local = states[&format!("suite@{}", suite(BASE, ADDED))].clone();
    local["dependencies"]["plugin"] = format!("{BASE}(host@{ADDED})").into();
    states.insert(format!("suite@{selected}"), local);
    // pnpm flattens both suite and its alias preview to suite@1 in the key.
    // Two native installations selected different preview bodies for the relay.
    let common = relay(ADDED, ADDED, false);
    let sdk = doc["importers"]["feature"]["dependencies"]["sdk"]["version"]
        .as_str()
        .unwrap()
        .to_owned();
    let states = doc["snapshots"].as_object_mut().unwrap();
    for (name, old, child) in [
        ("sdk", sdk.as_str(), "relay"),
        ("relay", &common, "gallery"),
        ("gallery", &common, "relay"),
    ] {
        let mut body = states.remove(&format!("{name}@{old}")).unwrap();
        body["dependencies"][child] = format!("{common}(suite@{BASE})").into();
        if name == "relay" {
            body["optionalDependencies"]["preview"] = format!("suite@{selected}").into();
        }
        states.insert(format!("{name}@{old}(suite@{BASE})"), body);
    }
    doc["importers"]["feature"]["dependencies"]["sdk"]["version"] =
        format!("{sdk}(suite@{BASE})").into();
}

#[test]
fn the_gallery_cannot_take_an_old_suite_that_conflicts_with_its_new_importer_alias() {
    let workspace_suite = suite(BASE, BASE);
    for relay_receives_alias in [false, true] {
        let mut target = workspace(BASE, BASE, false);
        let mut input = workspace(ADDED, ADDED, false);
        if relay_receives_alias {
            forwarding_preview(&mut target, false);
            forwarding_preview(&mut input, true);
        }
        input["importers"]["feature"]["dependencies"]["preview"] =
            pin("npm:suite@1.0.0", &format!("suite@{workspace_suite}"));
        let [_, incoming] = feature_suites(&input);
        if relay_receives_alias {
            let sdk = input["importers"]["feature"]["dependencies"]["sdk"]["version"]
                .as_str()
                .unwrap();
            let relay = input["snapshots"][format!("sdk@{sdk}")]["dependencies"]["relay"]
                .as_str()
                .unwrap();
            let forwarded =
                input["snapshots"][format!("relay@{relay}")]["optionalDependencies"]["preview"]
                    .as_str()
                    .unwrap();
            assert_eq!(forwarded, format!("suite@{}", suite(ADDED, ADDED)));
            assert_ne!(forwarded, format!("suite@{incoming}"));
        }
        let [_, historic] = feature_suites(&target);
        assert_ne!(historic, workspace_suite);
        let out = installed_graph(&target, &input);
        let doc = out.project().unwrap();
        let [_, long] = feature_suites(doc);
        assert_eq!(
            doc["importers"]["feature"]["dependencies"]["preview"]["version"],
            format!("suite@{workspace_suite}")
        );
        // A frozen mixed install loads the incoming suite. A staged install
        // uses the workspace alias. Neither selects the old catalog's suite.
        assert!(long == incoming || long == workspace_suite);
    }
}
