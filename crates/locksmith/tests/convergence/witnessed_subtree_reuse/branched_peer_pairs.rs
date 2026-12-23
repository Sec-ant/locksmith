mod fresh_parent;

use super::{ADDED, BASE, child_bindings, installed_graph, json, lock, pin, renderer};
use serde_json::Value;

const OUTER: &str = "3.0.0";
const GALLERY: &str = "4.0.0";

fn suite(host: &str, style: &str) -> String {
    format!("{BASE}(host@{host})(renderer@{BASE})(style@{style})")
}

fn relay(host: &str) -> String {
    format!("{BASE}(host@{host})(suite@{BASE})")
}

// sdk -> card -> suite and sdk -> relay -> gallery -> suite. Gallery also
// depends on relay. The archive and catalog retain complete suites with two
// styles. Gallery receives suite as a peer, so its key names only the suite
// release even when it loads the other style's renderer.
fn graph(release: &str, host: &str) -> Value {
    let short = suite(host, BASE);
    let card = format!("{release}(host@{host})(renderer@{BASE})(style@{BASE})");
    let sdk = format!("{card}(suite@{BASE})");
    let importers = json!({
        ".":{}, "tools":{"dependencies":{"engine":pin(ADDED, ADDED)}},
        "archive":{"dependencies":{"renderer":pin(BASE, &renderer(BASE)),"engine":pin(BASE, BASE),
            "suite":pin(BASE, &suite(BASE, BASE)),"style":pin(BASE, BASE),"host":pin(BASE, BASE)}},
        "catalog":{"dependencies":{"renderer":pin(BASE, &renderer(GALLERY)),"engine":pin(GALLERY, GALLERY),
            "suite":pin(BASE, &suite(BASE, ADDED)),"style":pin(ADDED, ADDED),"host":pin(BASE, BASE),
            "gallery":pin(BASE, &relay(BASE))}},
        "feature":{"dependencies":{"sdk":pin(release, &sdk),"renderer":pin(BASE, &renderer(OUTER)),
            "engine":pin(OUTER, OUTER),"style":pin(BASE, BASE)}}
    });
    let mut snapshots = json!({
        "engine@2.0.0":{},
        format!("sdk@{sdk}"):{"dependencies":{"card":card,"relay":relay(host),"renderer":renderer(OUTER)},
            "transitivePeerDependencies":["host","style","suite"]},
        format!("card@{card}"):{"dependencies":{"suite":short},"transitivePeerDependencies":["host","renderer","style"]},
        format!("renderer@{}", renderer(OUTER)):{"dependencies":{"engine":OUTER}},
        format!("engine@{OUTER}"): {}
    });
    let mut suites = vec![(BASE, BASE, BASE), (BASE, ADDED, GALLERY)];
    let mut galleries = vec![(BASE, ADDED)];
    if host == ADDED {
        suites.push((ADDED, BASE, ADDED));
        galleries.push((ADDED, BASE));
    }
    for (provider, style, engine) in suites {
        let plugin = format!("{BASE}(host@{provider})");
        let theme = renderer(engine);
        snapshots[format!("host@{provider}")] = json!({});
        snapshots[format!("engine@{engine}")] = json!({});
        snapshots[format!("style@{style}")] = json!({});
        snapshots[format!("renderer@{theme}")] = json!({"dependencies":{"engine":engine}});
        snapshots[format!("plugin@{plugin}")] = json!({"dependencies":{"host":provider}});
        snapshots[format!("suite@{}", suite(provider, style))] = json!({"dependencies":{"plugin":plugin,"renderer":theme},
            "optionalDependencies":{"style":style},"transitivePeerDependencies":["host"]});
    }
    for (provider, style) in galleries {
        let context = relay(provider);
        snapshots[format!("relay@{context}")] = json!({"dependencies":{"gallery":context},
            "transitivePeerDependencies":["host","suite"]});
        snapshots[format!("gallery@{context}")] = json!({"dependencies":{"relay":context,
            "plugin":format!("{BASE}(host@{provider})"),"suite":suite(provider, style)},
            "transitivePeerDependencies":["host"]});
    }
    let mut doc = lock(importers, snapshots).project().unwrap().clone();
    doc["settings"] =
        json!({"dedupePeers":true,"autoInstallPeers":true,"excludeLinksFromLockfile":false});
    for (name, peers) in [
        ("renderer", json!({"engine":"*"})),
        ("suite", json!({"renderer":"1","style":"*"})),
        ("plugin", json!({"host":"*"})),
        ("gallery", json!({"suite":"1"})),
    ] {
        doc["packages"][format!("{name}@{BASE}")]["peerDependencies"] = peers;
    }
    doc["packages"]["suite@1.0.0"]["peerDependenciesMeta"] = json!({"style":{"optional":true}});
    doc["packages"][format!("sdk@{release}")]["peerDependencies"] = json!({"renderer":"1"});
    doc
}

fn feature_suites(doc: &Value) -> [&str; 2] {
    workspace_suites(doc, "feature")
}

fn workspace_suites<'a>(doc: &'a Value, workspace: &str) -> [&'a str; 2] {
    let snapshots = &doc["snapshots"];
    let sdk = doc["importers"][workspace]["dependencies"]["sdk"]["version"]
        .as_str()
        .unwrap();
    let sdk = &snapshots[format!("sdk@{sdk}")]["dependencies"];
    let outer_renderer = sdk["renderer"].as_str().unwrap();
    assert_eq!(
        snapshots[format!("renderer@{outer_renderer}")]["dependencies"]["engine"],
        OUTER
    );
    let short = sdk["card"].as_str().unwrap();
    let relay = sdk["relay"].as_str().unwrap();
    let gallery = snapshots[format!("relay@{relay}")]["dependencies"]["gallery"]
        .as_str()
        .unwrap();
    let long = &snapshots[format!("gallery@{gallery}")]["dependencies"];
    assert_eq!(long["relay"], relay);
    [
        snapshots[format!("card@{short}")]["dependencies"]["suite"]
            .as_str()
            .unwrap(),
        long["suite"].as_str().unwrap(),
    ]
}

#[test]
fn a_shared_incoming_suite_recovers_two_concrete_renderers_on_different_target_paths() {
    let base = graph(BASE, BASE);
    let incoming = graph(ADDED, ADDED);
    let [short, long] = feature_suites(&incoming);
    assert_eq!(short, long);
    let (incoming_host, incoming_engine) = child_bindings(&incoming, short);
    assert_eq!(incoming_host, ADDED);
    assert_eq!(incoming_engine, ADDED);

    let output = installed_graph(&base, &incoming);
    let doc = output.project().unwrap();
    let [short, long] = feature_suites(doc);
    assert_ne!(short, long);
    let (short_host, short_engine) = child_bindings(doc, short);
    let (long_host, long_engine) = child_bindings(doc, long);
    assert_eq!(short_host, BASE);
    assert_eq!(long_host, BASE);
    assert_eq!(short_engine, BASE);
    assert_eq!(long_engine, GALLERY);
    assert_eq!(doc, &graph(ADDED, BASE));
}
