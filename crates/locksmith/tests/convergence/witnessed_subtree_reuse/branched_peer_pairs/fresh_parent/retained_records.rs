use super::{ADDED, BASE, GALLERY, installed_graph, json, pin, renderer, workspace};
use serde_json::Value;

fn gallery_renderer(doc: &Value) -> &Value {
    let edges = |name: &str, p: &Value| {
        &doc["snapshots"][format!("{name}@{}", p.as_str().unwrap())]["dependencies"]
    };
    let sdk = &doc["importers"]["feature"]["dependencies"]["sdk"]["version"];
    let relay = &edges("sdk", sdk)["relay"];
    let gallery = &edges("relay", relay)["gallery"];
    let suite = &edges("gallery", gallery)["suite"];
    let reference = edges("suite", suite)["renderer"].as_str().unwrap();
    &doc["snapshots"][format!("renderer@{reference}")]
}

#[test]
fn the_retained_suite_cannot_change_the_installed_renderers_snapshot_id() {
    for historical in ["renderer@1.0.0", "legacy-registry/renderer/1.0.0"] {
        let make = |release, host| {
            let mut doc = workspace(release, host, true);
            for (k, rec) in doc["snapshots"].as_object_mut().unwrap() {
                if k.starts_with("renderer@") {
                    rec["id"] = if rec["dependencies"]["engine"] == GALLERY {
                        historical
                    } else {
                        "renderer@1.0.0"
                    }
                    .into();
                }
            }
            doc
        };
        let before = make(BASE, BASE);
        let input = make(ADDED, ADDED);
        let out = installed_graph(&before, &input);
        let selected = gallery_renderer(out.project().unwrap());
        assert_eq!(selected["id"], "renderer@1.0.0");
        if historical == "renderer@1.0.0" {
            assert_eq!(selected["dependencies"]["engine"], GALLERY);
        }
    }
}

#[test]
fn two_linked_engines_do_not_allow_a_gallery_to_adopt_an_out_of_range_directory() {
    let make = |release, host| {
        let mut doc = workspace(release, host, true);
        doc["overrides"] = json!({"relay>engine":"link:vendor/engine-4"});
        doc["packages"]["renderer@1.0.0"]["peerDependencies"]["engine"] = "<4".into();
        for (version, dir) in [
            (BASE, "vendor/engine-1"),
            (ADDED, "vendor/engine-2"),
            ("3.0.0", "vendor/engine-3"),
            (GALLERY, "vendor/engine-4"),
        ] {
            let previous = renderer(version);
            let linked = format!("{BASE}(engine@{})", dir.replace('/', "+"));
            let states = doc["snapshots"].as_object_mut().unwrap();
            if let Some(body) = states.remove(&format!("renderer@{previous}")) {
                states.insert(format!("renderer@{linked}"), body);
            }
            states.remove(&format!("engine@{version}"));
            for body in states.values_mut() {
                if body["dependencies"]["engine"] == version {
                    body["dependencies"]["engine"] = format!("link:{dir}").into();
                }
                if body["dependencies"]["renderer"] == previous {
                    body["dependencies"]["renderer"] = linked.clone().into();
                }
            }
            doc["packages"]
                .as_object_mut()
                .unwrap()
                .remove(&format!("engine@{version}"));
            for project in doc["importers"].as_object_mut().unwrap().values_mut() {
                let Some(deps) = project.get_mut("dependencies") else {
                    continue;
                };
                if deps["renderer"]["version"] == previous {
                    deps["renderer"]["version"] = linked.clone().into();
                }
                if deps["engine"]["version"] == version {
                    let path = format!("link:../{dir}");
                    deps["engine"] = pin(&path, &path);
                }
            }
            doc["importers"][dir] = json!({});
        }
        doc
    };
    let target = make(BASE, BASE);
    let installed = make(ADDED, ADDED);
    let source = |doc: &Value| {
        gallery_renderer(doc)["dependencies"]["engine"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(source(&target), "link:vendor/engine-4");
    assert_eq!(source(&installed), "link:vendor/engine-2");
    let out = installed_graph(&target, &installed);
    assert!(matches!(
        source(out.project().unwrap()).as_str(),
        "link:vendor/engine-1" | "link:vendor/engine-2" | "link:vendor/engine-3"
    ));
}
