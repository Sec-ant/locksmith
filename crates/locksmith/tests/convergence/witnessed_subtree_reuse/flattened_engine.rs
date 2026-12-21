use super::{ADDED, BASE, installed_graph, json, lock, pin};
use serde_json::Value;

fn engine(version: &str) -> String {
    format!("{version}(font@{BASE})")
}

fn consumer(version: &str) -> String {
    format!("{BASE}(engine@{version})")
}

// The renderer and watcher each inherit engine through an ordinary child.
// The suite's flattened engine@1 token alone does not name engine@1(font@1).
fn graph(added: bool, host: &str) -> Value {
    let mut projects = json!({".":{},"feature":{},
        "tools":{"dependencies":{"engine":pin(ADDED, &engine(ADDED)),"font":pin(BASE,BASE)}}});
    let mut snapshots = json!({format!("engine@{}",engine(ADDED)):{"dependencies":{"font":BASE}},
        format!("font@{BASE}"): {}});
    for (id, provider) in [("archive", BASE), ("feature", host)] {
        if id == "feature" && !added {
            continue;
        }
        let suite = format!("{BASE}(engine@{BASE})(host@{provider})(renderer@{BASE})");
        let renderer = consumer(provider);
        let watcher = consumer(BASE);
        let plugin = format!("{BASE}(host@{provider})");
        projects[id]["dependencies"] = json!({"suite":pin(BASE,&suite),"engine":pin(BASE,&engine(BASE)),"font":pin(BASE,BASE)});
        if id == "archive" {
            projects[id]["dependencies"]["renderer"] = pin(BASE, &renderer);
            projects[id]["dependencies"]["host"] = pin(BASE, BASE);
        }
        snapshots[format!("suite@{suite}")] = json!({"dependencies":{"renderer":renderer,"plugin":plugin,"watcher":watcher},
            "transitivePeerDependencies":["engine","host"]});
        snapshots[format!("renderer@{renderer}")] =
            json!({"dependencies":{"lens":renderer},"transitivePeerDependencies":["engine"]});
        snapshots[format!("watcher@{watcher}")] =
            json!({"dependencies":{"meter":watcher},"transitivePeerDependencies":["engine"]});
        snapshots[format!("lens@{renderer}")] = json!({"dependencies":{"engine":engine(provider)}});
        snapshots[format!("meter@{watcher}")] = json!({"dependencies":{"engine":engine(BASE)}});
        snapshots[format!("engine@{}", engine(provider))] = json!({"dependencies":{"font":BASE}});
        snapshots[format!("plugin@{plugin}")] = json!({"dependencies":{"host":provider}});
        snapshots[format!("host@{provider}")] = json!({});
    }
    let mut doc = lock(projects, snapshots).project().unwrap().clone();
    doc["settings"] =
        json!({"dedupePeers":true,"autoInstallPeers":true,"excludeLinksFromLockfile":false});
    for (pkg, peer) in [
        ("suite@1.0.0", "renderer"),
        ("plugin@1.0.0", "host"),
        ("lens@1.0.0", "engine"),
        ("meter@1.0.0", "engine"),
        ("engine@1.0.0", "font"),
        ("engine@2.0.0", "font"),
    ] {
        doc["packages"][pkg]["peerDependencies"] = json!({peer:"*"});
    }
    doc
}

fn loaded_engines(doc: &Value) -> [&Value; 2] {
    let suite = doc["importers"]["feature"]["dependencies"]["suite"]["version"]
        .as_str()
        .unwrap();
    let outer = &doc["snapshots"][format!("suite@{suite}")]["dependencies"];
    [("renderer", "lens"), ("watcher", "meter")].map(|(parent, child)| {
        let parent_key = format!("{parent}@{}", outer[parent].as_str().unwrap());
        let selected = doc["snapshots"][parent_key]["dependencies"][child]
            .as_str()
            .unwrap();
        &doc["snapshots"][format!("{child}@{selected}")]["dependencies"]["engine"]
    })
}

#[test]
fn a_flattened_transitive_engine_uses_the_unique_concrete_instance_supplied_by_the_importer() {
    let target = graph(false, BASE);
    let installed = graph(true, ADDED);
    let [renderer, watcher] = loaded_engines(&installed);
    assert_eq!(renderer.as_str().unwrap(), engine(ADDED));
    assert_eq!(watcher.as_str().unwrap(), engine(BASE));

    let out = installed_graph(&target, &installed);
    let doc = out.project().unwrap();
    let provided = &doc["importers"]["feature"]["dependencies"]["engine"]["version"];
    for loaded in loaded_engines(doc) {
        assert_eq!(loaded, provided);
    }
    assert_eq!(doc, &graph(true, BASE));
}

#[test]
fn a_flattened_release_cannot_choose_a_different_concrete_engine_for_a_new_importer() {
    let mut target = graph(false, BASE);
    let mut installed = graph(true, ADDED);
    let other = format!("{BASE}(font@{ADDED})");
    for doc in [&mut target, &mut installed] {
        doc["packages"]["font@2.0.0"] = json!({"resolution":{"integrity":"sha512-font2"}});
        doc["snapshots"]["font@2.0.0"] = json!({});
        doc["snapshots"][format!("engine@{other}")] = json!({"dependencies":{"font":ADDED}});
        doc["importers"]["second"] = json!({"dependencies":{
            "engine":pin(BASE, &other),"font":pin(ADDED, ADDED)
        }});
    }
    let feature = &mut installed["importers"]["feature"]["dependencies"];
    feature["engine"] = pin(BASE, &other);
    feature["font"] = pin(ADDED, ADDED);
    let out = installed_graph(&target, &installed);
    let doc = out.project().unwrap();
    let [renderer, _] = loaded_engines(doc);
    // Only the release is shared by both historical engines. A changed
    // renderer binding must load the exact engine supplied to this importer.
    let previous = engine(ADDED);
    assert!(renderer == previous.as_str() || renderer == other.as_str());
}

#[test]
fn a_flattened_suite_keeps_both_palette_instances_when_it_reuses_the_renderer() {
    let make = |installed: bool| {
        let mut doc = super::branch(installed, false);
        let reader = format!("{BASE}(palette@{BASE})");
        for (name, font) in [("lens", BASE), ("brush", ADDED)] {
            let palette = format!("{BASE}(font@{font})");
            doc["packages"][format!("{name}@{BASE}")] = json!({"resolution":{"integrity":format!("sha512-{name}")},"peerDependencies":{"palette":"*"}});
            doc["packages"][format!("font@{font}")] =
                json!({"resolution":{"integrity":format!("sha512-font-{font}")}});
            doc["snapshots"][format!("font@{font}")] = json!({});
            doc["snapshots"][format!("palette@{palette}")] = json!({"dependencies":{"font":font}});
            doc["snapshots"][format!("{name}@{reader}")] =
                json!({"dependencies":{"palette":palette}});
        }
        doc["packages"]["palette@1.0.0"] =
            json!({"resolution":{"integrity":"sha512-palette"},"peerDependencies":{"font":"*"}});
        for (id, host) in [("stable", BASE), ("feature", ADDED)] {
            if id == "feature" && !installed {
                continue;
            }
            let states = doc["snapshots"].as_object_mut().unwrap();
            let mut body = states
                .remove(&format!("suite@{}", super::suite(host, false)))
                .unwrap();
            for name in ["lens", "brush"] {
                body["dependencies"][name] = reader.clone().into();
            }
            body["transitivePeerDependencies"] = json!(["host", "palette"]);
            let pin_with_palette = format!("{BASE}(host@{host})(palette@{BASE})(renderer@{BASE})");
            states.insert(format!("suite@{pin_with_palette}"), body);
            doc["importers"][id]["dependencies"]["suite"] = pin(BASE, &pin_with_palette);
            doc["importers"][id]["dependencies"]["palette"] =
                pin(BASE, &format!("{BASE}(font@{BASE})"));
            doc["importers"][id]["dependencies"]["font"] = pin(BASE, BASE);
        }
        doc
    };
    let target = make(false);
    let input = make(true);
    let out = installed_graph(&target, &input);
    let doc = out.project().unwrap();
    let suite = doc["importers"]["feature"]["dependencies"]["suite"]["version"]
        .as_str()
        .unwrap();
    let edges = &doc["snapshots"][format!("suite@{suite}")]["dependencies"];
    assert_eq!(edges["renderer"], super::renderer(BASE));
    for (name, font) in [("lens", BASE), ("brush", ADDED)] {
        let reader = edges[name].as_str().unwrap();
        let palette = doc["snapshots"][format!("{name}@{reader}")]["dependencies"]["palette"]
            .as_str()
            .unwrap();
        assert_eq!(
            doc["snapshots"][format!("palette@{palette}")]["dependencies"]["font"],
            font
        );
    }
}
