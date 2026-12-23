mod npm_aliases;
mod optional_renderer;
mod retained_records;
mod shared_gallery;

use super::{
    ADDED, BASE, GALLERY, child_bindings, feature_suites, graph, installed_graph, json, pin,
    renderer, suite,
};
use serde_json::Value;

fn gallery(host: &str, mode: &str) -> String {
    format!("{BASE}(host@{host})(mode@{mode})(suite@{BASE})")
}

fn relay(host: &str, mode: &str, supplies_suite: bool) -> String {
    if supplies_suite {
        format!("{BASE}(host@{host})(mode@{mode})")
    } else {
        gallery(host, mode)
    }
}

// In this registry suite inherits style through paint and gallery inherits
// mode through meter. Together with the host change this creates a gallery
// identity absent from both inputs. The two workspaces still retain both
// complete target suites and the previous gallery.
fn workspace(release: &str, host: &str, supplies_suite: bool) -> Value {
    let mut doc = graph(release, host);
    let sdk_peers = format!("(host@{host})(mode@{release})(renderer@{BASE})(style@{BASE})");
    let sdk = if supplies_suite {
        format!("{release}{sdk_peers}")
    } else {
        format!("{release}{sdk_peers}(suite@{BASE})")
    };
    let feature = &mut doc["importers"]["feature"]["dependencies"];
    let old_sdk = feature["sdk"]["version"].as_str().unwrap().to_owned();
    feature["sdk"] = pin(release, &sdk);
    feature["mode"] = pin(release, release);
    let catalog = &mut doc["importers"]["catalog"]["dependencies"];
    catalog["mode"] = pin(BASE, BASE);
    catalog["gallery"] = pin(BASE, &gallery(BASE, BASE));
    let meta = &mut doc["packages"];
    meta["suite@1.0.0"]
        .as_object_mut()
        .unwrap()
        .remove("peerDependenciesMeta");
    meta["suite@1.0.0"]["peerDependencies"] = json!({"renderer":"1"});
    for (package, peer) in [("meter", "mode"), ("paint", "style")] {
        meta[format!("{package}@{BASE}")] = json!({"resolution":{"integrity":format!("sha512-{package}")},"peerDependencies":{peer:"*"}});
    }
    for mode in [BASE, release] {
        meta[format!("mode@{mode}")] =
            json!({"resolution":{"integrity":format!("sha512-mode-{mode}")}});
    }

    let snapshots = doc["snapshots"].as_object_mut().unwrap();
    let mut new_sdk = snapshots.remove(&format!("sdk@{old_sdk}")).unwrap();
    new_sdk["dependencies"]["relay"] = relay(host, release, supplies_suite).into();
    new_sdk["transitivePeerDependencies"] = if supplies_suite {
        json!(["host", "mode", "style"])
    } else {
        json!(["host", "mode", "style", "suite"])
    };
    snapshots.insert(format!("sdk@{sdk}"), new_sdk);
    snapshots.retain(|key, _| !key.starts_with("relay@") && !key.starts_with("gallery@"));
    if supplies_suite && host == ADDED {
        // The ordinary suite sibling in the fresh relay has its local style.
        let mut sibling = snapshots[&format!("suite@{}", suite(host, BASE))].clone();
        sibling["optionalDependencies"]["style"] = ADDED.into();
        snapshots.insert(format!("suite@{}", suite(host, ADDED)), sibling);
    }
    for (key, record) in snapshots.iter_mut() {
        if key.starts_with("suite@") {
            let style = record
                .as_object_mut()
                .unwrap()
                .remove("optionalDependencies")
                .unwrap();
            let style = style["style"].as_str().unwrap();
            record["dependencies"]["paint"] = format!("{BASE}(style@{style})").into();
            record["transitivePeerDependencies"] = json!(["host", "style"]);
        }
    }
    for style in [BASE, ADDED] {
        snapshots.insert(
            format!("paint@{BASE}(style@{style})"),
            json!({"dependencies":{"style":style}}),
        );
    }
    // The catalog keeps gallery(host@1)(mode@1). The SDK upgrade supplies
    // mode@2, so its final gallery cannot reuse that whole snapshot body.
    let mut paths = vec![(BASE, BASE, ADDED)];
    if release == ADDED {
        let style = if host == BASE && supplies_suite {
            ADDED
        } else {
            BASE
        };
        paths.push((host, release, style));
    }
    for (provider, mode, selected_style) in paths {
        let caller = relay(provider, mode, supplies_suite);
        let callee = gallery(provider, mode);
        let meter = format!("{BASE}(mode@{mode})");
        snapshots.insert(format!("mode@{mode}"), json!({}));
        snapshots.insert(
            format!("meter@{meter}"),
            json!({"dependencies":{"mode":mode}}),
        );
        let mut body = json!({"dependencies":{"gallery":callee,"engine":GALLERY,"renderer":renderer(GALLERY),"style":ADDED},
            "transitivePeerDependencies":["host","mode","suite"]});
        if supplies_suite {
            body["dependencies"]["suite"] = suite(provider, ADDED).into();
            body["transitivePeerDependencies"] = json!(["host", "mode"]);
        }
        snapshots.insert(format!("relay@{caller}"), body);
        snapshots.insert(format!("gallery@{callee}"), json!({"dependencies":{
            "meter":meter,"plugin":format!("{BASE}(host@{provider})"),"relay":caller,"suite":suite(provider, selected_style)
        },"transitivePeerDependencies":["host","mode"]}));
    }
    doc
}

fn converge_fresh_parent(supplies_suite: bool) -> locksmith::Lockfile {
    let target = workspace(BASE, BASE, supplies_suite);
    let incoming = workspace(ADDED, ADDED, supplies_suite);
    let fresh = format!("gallery@{}", gallery(BASE, ADDED));
    let [old_short, old_long] = feature_suites(&target);
    assert_ne!(old_short, old_long);
    for doc in [&target, &incoming] {
        assert!(doc["snapshots"].get(&fresh).is_none());
    }
    for witness in [old_short, old_long] {
        let key = format!("suite@{witness}");
        assert_eq!(incoming["snapshots"][&key], target["snapshots"][&key]);
    }
    let [short, long] = feature_suites(&incoming);
    assert_eq!(short, long);
    installed_graph(&target, &incoming)
}

#[test]
fn a_new_gallery_uses_the_concrete_suite_supplied_on_its_own_path() {
    let output = converge_fresh_parent(true);
    let doc = output.project().unwrap();
    let [short, long] = feature_suites(doc);
    assert_ne!(short, long);
    let (short_host, short_engine) = child_bindings(doc, short);
    let (long_host, long_engine) = child_bindings(doc, long);
    assert_eq!(short_host, BASE);
    assert_eq!(long_host, BASE);
    assert_eq!(short_engine, BASE);
    assert_eq!(long_engine, GALLERY);
    assert_eq!(doc, &workspace(ADDED, BASE, true));
}

#[test]
fn the_gallery_and_card_can_share_the_same_retained_suite_after_the_sdk_update() {
    let make = |release: &str, host: &str| {
        let mut doc = workspace(release, host, true);
        let catalog = &mut doc["importers"]["catalog"]["dependencies"];
        catalog["style"] = pin(BASE, BASE);
        catalog["engine"] = pin(BASE, BASE);
        catalog["renderer"] = pin(BASE, &renderer(BASE));
        catalog["suite"] = pin(BASE, &suite(BASE, BASE));
        let states = doc["snapshots"].as_object_mut().unwrap();
        for (provider, mode) in [(BASE, BASE), (host, release)] {
            let selected = suite(provider, BASE);
            states[&format!("gallery@{}", gallery(provider, mode))]["dependencies"]["suite"] =
                selected.clone().into();
            let deps =
                &mut states[&format!("relay@{}", relay(provider, mode, true))]["dependencies"];
            deps["suite"] = selected.into();
            deps["style"] = BASE.into();
            deps["engine"] = BASE.into();
            deps["renderer"] = renderer(BASE).into();
        }
        for key in [
            format!("suite@{}", suite(BASE, ADDED)),
            format!("suite@{}", suite(ADDED, ADDED)),
            format!("paint@{BASE}(style@{ADDED})"),
            format!("renderer@{}", renderer(GALLERY)),
            format!("style@{ADDED}"),
            format!("engine@{GALLERY}"),
        ] {
            states.remove(&key);
        }
        let packages = doc["packages"].as_object_mut().unwrap();
        packages.remove("style@2.0.0");
        packages.remove("engine@4.0.0");
        doc
    };
    let target = make(BASE, BASE);
    let incoming = make(ADDED, ADDED);
    let [old_short, old_long] = feature_suites(&target);
    assert_eq!(old_short, old_long);
    let out = installed_graph(&target, &incoming);
    let doc = out.project().unwrap();
    let [short, long] = feature_suites(doc);
    assert_eq!(short, long);
    assert_eq!(child_bindings(doc, long).1, BASE);
    assert_eq!(doc, &make(ADDED, BASE));
}

#[test]
fn a_relay_that_supplies_the_renderer_and_style_does_not_supply_the_suite() {
    let output = converge_fresh_parent(false);
    let doc = output.project().unwrap();
    let [short, long] = feature_suites(doc);
    // The relay still owns renderer and style. The new gallery must keep the
    // shared suite even though the historical gallery selected another one.
    assert_eq!(short, long);
    let (_, engine) = child_bindings(doc, long);
    assert!(engine == BASE || engine == ADDED);
}

#[test]
fn the_gallery_and_its_relay_keep_the_same_forwarded_suite() {
    let make = |release: &str, host: &str| {
        let mut doc = workspace(release, host, false);
        doc["packages"]["relay@1.0.0"]["peerDependencies"] = json!({"suite":"1"});
        for (provider, mode) in [(BASE, BASE), (host, release)] {
            let record = format!("relay@{}", relay(provider, mode, false));
            let selected=doc["snapshots"][format!("gallery@{}",gallery(provider,mode))]["dependencies"]["suite"].clone();
            doc["snapshots"][&record]["dependencies"]["suite"] = selected;
            doc["snapshots"][&record]["transitivePeerDependencies"] = json!(["host", "mode"]);
        }
        doc
    };
    let target = make(BASE, BASE);
    let installed = make(ADDED, ADDED);
    let result = installed_graph(&target, &installed);
    let doc = result.project().unwrap();
    let [short, long] = feature_suites(doc);
    let sdk = doc["importers"]["feature"]["dependencies"]["sdk"]["version"]
        .as_str()
        .unwrap();
    let relay = doc["snapshots"][format!("sdk@{sdk}")]["dependencies"]["relay"]
        .as_str()
        .unwrap();
    assert_eq!(long, short);
    assert_eq!(
        doc["snapshots"][format!("relay@{relay}")]["dependencies"]["suite"],
        long
    );
}

#[test]
fn a_new_importer_suite_binding_keeps_the_short_and_long_consumers_together() {
    let target = workspace(BASE, BASE, true);
    let mut incoming = workspace(ADDED, ADDED, true);
    // The final importer adds the style@1 suite. The relay still owns a
    // style@2 suite; earlier installs of this gallery could use that one.
    let supplied = suite(BASE, BASE);
    incoming["importers"]["feature"]["dependencies"]["suite"] = pin(BASE, &supplied);
    let [short, long] = feature_suites(&incoming);
    assert_eq!(short, long);

    let out = installed_graph(&target, &incoming);
    let doc = out.project().unwrap();
    assert_eq!(
        doc["importers"]["feature"]["dependencies"]["suite"]["version"],
        supplied
    );
    let [short, long] = feature_suites(doc);
    assert_eq!(short, long);
    let paint = &doc["snapshots"][format!("suite@{long}")]["dependencies"]["paint"];
    let paint = paint.as_str().unwrap();
    assert_eq!(
        doc["snapshots"][format!("paint@{paint}")]["dependencies"]["style"],
        BASE
    );
}

#[test]
fn a_nearer_ordinary_suite_shadows_a_different_release_owned_by_the_sdk() {
    let make = |release: &str, host: &str| {
        let mut doc = workspace(release, host, true);
        let sdk = doc["importers"]["feature"]["dependencies"]["sdk"]["version"]
            .as_str()
            .unwrap();
        let sdk_key = format!("sdk@{sdk}");
        doc["snapshots"][sdk_key]["dependencies"]["suite"] = ADDED.into();
        doc["packages"]["suite@2.0.0"] = json!({"resolution":{"integrity":"sha512-suite2"}});
        doc["snapshots"]["suite@2.0.0"] = json!({});
        doc
    };
    let out = installed_graph(&make(BASE, BASE), &make(ADDED, ADDED));
    let doc = out.project().unwrap();
    let [short, long] = feature_suites(doc);
    assert_eq!(child_bindings(doc, short).1, BASE);
    assert_eq!(child_bindings(doc, long).1, GALLERY);
    let sdk = doc["importers"]["feature"]["dependencies"]["sdk"]["version"]
        .as_str()
        .unwrap();
    let outer = &doc["snapshots"][format!("sdk@{sdk}")]["dependencies"];
    let relay = outer["relay"].as_str().unwrap();
    assert_eq!(outer["suite"], ADDED);
    assert_eq!(
        doc["snapshots"][format!("relay@{relay}")]["dependencies"]["suite"],
        long
    );
    assert_eq!(doc, &make(ADDED, BASE));
}

#[test]
fn reusing_the_target_host_drops_the_installed_hosts_plugin_cycle() {
    let with_alias = |release: &str, host: &str| {
        let mut doc = workspace(release, host, true);
        for (key, record) in doc["snapshots"].as_object_mut().unwrap() {
            if key.starts_with("suite@") {
                let plugin = record["dependencies"]["plugin"].as_str().unwrap();
                record["dependencies"]["plugin-compat"] = format!("plugin@{plugin}").into();
            }
        }
        doc
    };
    let target = with_alias(BASE, BASE);
    let mut installed = with_alias(ADDED, ADDED);
    // host@2 installs a plugin that takes this very host as its peer.
    // The complete host@1 package has no plugin dependency.
    let plugin = format!("{BASE}(host@{ADDED})");
    installed["snapshots"]["host@2.0.0"] = json!({"dependencies":{"plugin":plugin}});
    assert_eq!(
        installed["snapshots"][format!("plugin@{plugin}")]["dependencies"]["host"],
        ADDED
    );
    let result = installed_graph(&target, &installed);
    let doc = result.project().unwrap();
    let [short, long] = feature_suites(doc);
    assert_eq!(child_bindings(doc, short).1, BASE);
    assert_eq!(child_bindings(doc, long).1, GALLERY);
    for suite in [short, long] {
        let edges = &doc["snapshots"][format!("suite@{suite}")]["dependencies"];
        assert_eq!(
            edges["plugin-compat"],
            format!("plugin@{}", edges["plugin"].as_str().unwrap())
        );
    }
    assert_eq!(doc, &with_alias(ADDED, BASE));
}

#[test]
fn the_new_gallery_must_not_inherit_an_out_of_range_engine_from_its_historical_suite() {
    let make = |release, host| {
        let mut doc = workspace(release, host, true);
        doc["packages"]["renderer@1.0.0"]["peerDependencies"]["engine"] = "<4.0.0".into();
        doc
    };
    let target = make(BASE, BASE);
    let installed = make(ADDED, ADDED);
    let [_, prior_gallery] = feature_suites(&target);
    assert_eq!(child_bindings(&target, prior_gallery).1, GALLERY);
    for suite in feature_suites(&installed) {
        assert_eq!(child_bindings(&installed, suite).1, ADDED);
    }
    // The relay's own renderer already loads engine@4. Moving the gallery
    // to that renderer would newly break a required peer on this branch.
    let output = installed_graph(&target, &installed);
    let doc = output.project().unwrap();
    for suite in feature_suites(doc) {
        assert_ne!(child_bindings(doc, suite).1, GALLERY);
    }
}
