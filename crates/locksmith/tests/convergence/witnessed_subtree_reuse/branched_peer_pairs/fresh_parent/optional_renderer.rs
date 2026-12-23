use super::{
    ADDED, BASE, GALLERY, child_bindings, feature_suites, installed_graph, json, pin, renderer,
    suite, workspace,
};
use serde_json::Value;

fn with_ink(reference: &str) -> String {
    format!("{reference}(ink@{BASE})")
}

fn optional_renderer(release: &str, host: &str, target_bound: bool) -> Value {
    let mut doc = workspace(release, host, true);
    let renderer_pkg = &mut doc["packages"]["renderer@1.0.0"];
    renderer_pkg["peerDependencies"]["ink"] = "*".into();
    renderer_pkg["peerDependenciesMeta"] = json!({"ink":{"optional":true}});
    if target_bound || host == ADDED {
        doc["packages"]["ink@1.0.0"] = json!({"resolution":{"integrity":"sha512-ink"}});
        doc["snapshots"]["ink@1.0.0"] = json!({});
    }
    let states = doc["snapshots"].as_object_mut().unwrap();
    if target_bound {
        let existing: Vec<_> = states
            .keys()
            .filter(|key| key.starts_with("renderer@"))
            .cloned()
            .collect();
        for key in existing {
            let mut record = states.remove(&key).unwrap();
            record["optionalDependencies"]["ink"] = BASE.into();
            states.insert(with_ink(&key), record);
        }
        for (key, record) in states {
            if let Some(pin) = record["dependencies"]["renderer"].as_str() {
                record["dependencies"]["renderer"] = with_ink(pin).into();
            }
            if key.starts_with("relay@") {
                record["dependencies"]["ink"] = BASE.into();
            }
        }
        for importer in doc["importers"].as_object_mut().unwrap().values_mut() {
            if let Some(pin) = importer["dependencies"]["renderer"]["version"].as_str() {
                importer["dependencies"]["renderer"]["version"] = with_ink(pin).into();
            }
        }
        doc["importers"]["catalog"]["dependencies"]["ink"] = pin(BASE, BASE);
    } else {
        for (key, record) in states {
            if key.starts_with("sdk@") || key.starts_with("relay@") || key.starts_with("gallery@") {
                let peers = record["transitivePeerDependencies"].as_array_mut().unwrap();
                peers.push("ink".into());
                peers.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
            }
        }
    }
    // A separate native install supplied this entire suite record. Its
    // renderer alone has the opposite optional selection in the mixed graph.
    if host == ADDED {
        let mut pin = renderer(ADDED);
        let mut record = json!({"dependencies":{"engine":ADDED}});
        if !target_bound {
            pin = with_ink(&pin);
            record["optionalDependencies"]["ink"] = BASE.into();
        }
        doc["snapshots"][format!("renderer@{pin}")] = record;
        doc["snapshots"][format!("suite@{}", suite(host, BASE))]["dependencies"]["renderer"] =
            pin.into();
    }
    doc
}

fn renderer_ink<'a>(doc: &'a Value, suite: &str) -> Option<&'a Value> {
    let renderer = doc["snapshots"][format!("suite@{suite}")]["dependencies"]["renderer"]
        .as_str()
        .unwrap();
    doc["snapshots"][format!("renderer@{renderer}")]["optionalDependencies"].get("ink")
}

#[test]
fn a_reused_renderer_keeps_its_own_bound_or_unbound_optional_peer() {
    for target_bound in [false, true] {
        let target = optional_renderer(BASE, BASE, target_bound);
        let installed = optional_renderer(ADDED, ADDED, target_bound);
        let [short, long] = feature_suites(&installed);
        assert_eq!(short, long);
        assert_eq!(renderer_ink(&installed, long).is_some(), !target_bound);
        let out = installed_graph(&target, &installed);
        let doc = out.project().unwrap();
        let [short, long] = feature_suites(doc);
        for (suite, engine) in [(short, BASE), (long, GALLERY)] {
            assert_eq!(child_bindings(doc, suite).1, engine);
            assert_eq!(
                renderer_ink(doc, suite).and_then(Value::as_str),
                target_bound.then_some(BASE)
            );
        }
        assert_eq!(doc, &optional_renderer(ADDED, BASE, target_bound));
    }
}

#[test]
fn a_peer_substitution_cannot_add_or_remove_an_ordinary_optional_child_of_the_renderer() {
    // The ordinary optional dependency was unavailable during one native
    // install. Both recorded closures are installable, but moving a peer
    // does not establish a new resolution for that ordinary dependency.
    for target_has_child in [false, true] {
        let make = |release: &str, host: &str| {
            let mut doc = workspace(release, host, true);
            let mut uses_ink = false;
            for (key, record) in doc["snapshots"].as_object_mut().unwrap() {
                if key.starts_with("renderer@") {
                    let fresh = record["dependencies"]["engine"] == ADDED;
                    if fresh != target_has_child {
                        record["optionalDependencies"]["ink"] = BASE.into();
                        uses_ink = true;
                    }
                }
            }
            if uses_ink {
                doc["packages"]["ink@1.0.0"] = json!({"resolution":{"integrity":"sha512-ink"}});
                doc["snapshots"]["ink@1.0.0"] = json!({});
            }
            doc
        };
        let base = make(BASE, BASE);
        let incoming = make(ADDED, ADDED);
        let result = installed_graph(&base, &incoming);
        let doc = result.project().unwrap();
        for suite in feature_suites(doc) {
            assert_eq!(
                renderer_ink(doc, suite).and_then(Value::as_str),
                (!target_has_child).then_some(BASE)
            );
        }
    }
}

#[test]
fn a_peer_substitution_cannot_downgrade_the_renderers_installed_ink_release() {
    use sha2::{Digest, Sha256};
    const NEW_INK: &str = "1.1.0";
    const PATCH: &str = "diff --git a/marker.txt b/marker.txt\nnew file mode 100644\n--- /dev/null\n+++ b/marker.txt\n@@ -0,0 +1 @@\n+patched\n";
    let hash = format!("{:x}", Sha256::digest(PATCH.as_bytes()));
    let make = |release: &str, host: &str, patched: bool| {
        let mut doc = workspace(release, host, true);
        let existing = if patched {
            doc["patchedDependencies"] =
                json!({"ink@1.0.0":{"hash":hash,"path":"patches/ink.patch"}});
            format!("{BASE}(patch_hash={hash})")
        } else {
            BASE.into()
        };
        for (key, record) in doc["snapshots"].as_object_mut().unwrap() {
            if key.starts_with("renderer@") {
                let ink = if record["dependencies"]["engine"] == ADDED {
                    NEW_INK
                } else {
                    &existing
                };
                record["dependencies"]["ink"] = ink.into();
                record["dependencies"]["base-font"] = BASE.into();
            }
        }
        for key in ["base-font@1.0.0", "ink@1.0.0", "ink@1.1.0"] {
            if key == "ink@1.1.0" && host != ADDED {
                continue;
            }
            doc["packages"][key] = json!({"resolution":{"integrity":format!("sha512-{key}")}});
            if key == "ink@1.0.0" {
                doc["snapshots"][format!("ink@{existing}")] = json!({});
            } else {
                doc["snapshots"][key] = json!({});
            }
        }
        doc
    };
    // Both installs use the same published renderer. It depends on ink@1,
    // and the separate install happened after ink@1.1.0 was published.
    for patched in [false, true] {
        let out = installed_graph(&make(BASE, BASE, patched), &make(ADDED, ADDED, patched));
        let doc = out.project().unwrap();
        for suite in feature_suites(doc) {
            let renderer = doc["snapshots"][format!("suite@{suite}")]["dependencies"]["renderer"]
                .as_str()
                .unwrap();
            let pins = &doc["snapshots"][format!("renderer@{renderer}")]["dependencies"];
            assert_eq!(pins["ink"], NEW_INK);
            assert_eq!(pins["base-font"], BASE);
        }
    }
}

#[test]
fn a_new_gallery_cannot_acquire_an_out_of_range_optional_peer_from_its_old_suite() {
    use super::super::super::installed_locks;
    use locksmith::Lockfile;
    fn gallery_suite(doc: &Value) -> &Value {
        let root = &doc["importers"]["apps/feature"]["dependencies"];
        let edges = |name: &str, pin: &Value| {
            &doc["snapshots"][format!("{name}@{}", pin.as_str().unwrap())]["dependencies"]
        };
        let relay = &edges("sdk", &root["sdk"]["version"])["relay"];
        let gallery = &edges("relay", relay)["gallery"];
        let suite = edges("gallery", gallery)["suite"].as_str().unwrap();
        &doc["snapshots"][format!("suite@{suite}")]
    }
    let base = Lockfile::parse(include_str!(
        "../../../../fixtures/optional-suite-peer/v9-base.yaml"
    ))
    .unwrap();
    let installed = Lockfile::parse(include_str!(
        "../../../../fixtures/optional-suite-peer/v9-installed.yaml"
    ))
    .unwrap();
    // The catalog supplies ink@1 to a suite that asks for ink@^2. The
    // gallery in the independent install has a complete suite without ink.
    let old = base.project().unwrap();
    assert_eq!(
        old["packages"]["suite@1.0.0"]["peerDependencies"]["ink"],
        "^2"
    );
    assert_eq!(gallery_suite(old)["optionalDependencies"]["ink"], BASE);
    assert!(
        gallery_suite(installed.project().unwrap())["optionalDependencies"]
            .get("ink")
            .is_none()
    );
    let out = installed_locks(&base, &installed, &["apps/feature"]);
    assert!(
        gallery_suite(out.project().unwrap())["optionalDependencies"]
            .get("ink")
            .is_none()
    );
}
