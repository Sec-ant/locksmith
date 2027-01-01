mod bound_optional;
mod merge_callbacks;
mod paths;
mod required_presence;

use super::{change, lock, parse};
use locksmith::{Lockfile, converge};
use serde_json::{Value, json};

/// The archive and the live entry use different installations of bridge, even
/// though their widgets have the same release and the workspace supplies tag.
fn workspace(upgraded: bool, engine: &str) -> (Lockfile, Value) {
    let pin = |v: &str| json!({"specifier":v,"version":v});
    let entry = if upgraded { "2.0.0" } else { "1.0.0" };
    let bridge = if upgraded { "1.0.0" } else { "2.0.0" };
    let bound = |release| format!("{release}(tag@1.0.0)(widget@1.0.0)");
    let widget = |e| format!("1.0.0(engine@{e})");
    let mut manifest = json!({"dependencies":{"entry":entry,"tag":"1.0.0"}});
    let mut importer = json!({"dependencies":{"entry":pin(entry),"tag":pin("1.0.0")}});
    let mut snapshots = json!({
        format!("entry@{entry}"):{"dependencies":{"bridge":bound(bridge)}},
        format!("bridge@{}",bound(bridge)):{"dependencies":{"widget":widget(engine),"tag":"1.0.0"}},
        format!("widget@{}",widget(engine)):{"dependencies":{"engine":engine}},
        format!("engine@{engine}"):{},"tag@1.0.0":{}
    });
    if !upgraded {
        manifest["dependencies"]["archive"] = "1.0.0".into();
        importer["dependencies"]["archive"] = pin("1.0.0");
        snapshots["archive@1.0.0"] = json!({"dependencies":{"bridge":bound("1.0.0")}});
        snapshots[format!("bridge@{}", bound("1.0.0"))] =
            json!({"dependencies":{"widget":widget("1.0.0"),"tag":"1.0.0"}});
        snapshots[format!("widget@{}", widget("1.0.0"))] =
            json!({"dependencies":{"engine":"1.0.0"}});
        snapshots["engine@1.0.0"] = json!({});
    }
    let mut doc = lock(json!({".":importer}), snapshots)
        .project()
        .unwrap()
        .clone();
    for v in ["1.0.0", bridge] {
        doc["packages"][format!("bridge@{v}")]["peerDependencies"] =
            json!({"widget":"1","tag":"1"});
    }
    doc["packages"]["widget@1.0.0"]["peerDependencies"] = json!({"engine":"^2"});
    (parse(doc), manifest)
}

#[test]
fn a_removed_roots_peer_warning_does_not_replace_a_satisfied_live_binding() {
    let (base, before) = workspace(false, "2.0.0");
    let (installed, after) = workspace(true, "2.0.0");
    let changes = [change(".", &before, &after)];
    let out = converge(&base, &installed, &changes, Default::default()).unwrap();
    let doc = out.project().unwrap();
    let bridge = &doc["snapshots"]["bridge@1.0.0(tag@1.0.0)(widget@1.0.0)"];
    assert_eq!(bridge["dependencies"]["widget"], "1.0.0(engine@2.0.0)");
    assert!(
        converge(&base, &out, &changes, Default::default())
            .unwrap()
            .documents_equal(&out)
    );
}

#[test]
fn an_already_unmet_peer_does_not_exclude_the_other_native_assignment() {
    let (base, before) = workspace(false, "1.1.0");
    let (installed, after) = workspace(true, "1.1.0");
    let out = converge(
        &base,
        &installed,
        &[change(".", &before, &after)],
        Default::default(),
    )
    .unwrap();
    let bridge = &out.project().unwrap()["snapshots"]["bridge@1.0.0(tag@1.0.0)(widget@1.0.0)"];
    assert_eq!(bridge["dependencies"]["widget"], "1.0.0(engine@1.0.0)");
    let rules = locksmith::PeerRules::from_pnpm(
        &json!({"peerDependencyRules":{
            "allowedVersions":{"widget@1>engine":"^1"}
        }}),
        locksmith::PeerVersionMatching::Pnpm10,
    )
    .unwrap();
    let warned = |rules| {
        locksmith::inspect_peers(&out, rules, None)
            .iter()
            .any(|i| i.peer == "engine" && i.snapshot.starts_with("widget@"))
    };
    let default = locksmith::PeerRules::default();
    assert!(warned(&default));
    assert!(!warned(&rules));
}

fn v13_workspace(
    entry: &str,
    engine: &str,
    below: bool,
    inherited_path: bool,
    nested: bool,
) -> (Value, Value) {
    let artifact = "sha512-test";
    let old = entry == "1.0.0";
    let binding = |bridge: &str, host: &str| {
        let mut body =
            json!({"peerDependencies":{"bridge":{"version":bridge},"engine":{"version":host}}});
        if below {
            body["peerDependencies"]["engine"]["below"] = true.into();
            if !nested {
                body["dependencies"]["engine"] = host.into();
            }
        }
        body
    };
    let bridge_record = |v: &str, host: &str| {
        json!({"integrity":artifact,"peerDependencies":{
            "tag":{"specifier":"1","version":"1.0.0"},
            "widget":{"specifier":"1","version":"1.0.0","with":{"bridge":v,"engine":host}}}})
    };
    let mut manifest = json!({"dependencies":{"entry":entry,"tag":"1.0.0"}});
    let mut pkg = json!({
            format!("entry@{entry}"):{"integrity":artifact,"dependencies":{"bridge":if old {"2.0.0"}else{"1.0.0"}}},
            "bridge@1.0.0":bridge_record("1.0.0",engine),
            "widget@1.0.0":{"integrity":artifact,"peerDependencies":{"bridge":"*","engine":"^2"},
                "snapshots":[binding("1.0.0",engine)]},
            "tag@1.0.0":{"integrity":artifact},"engine@2.0.0":{"integrity":artifact}});
    if old {
        manifest["dependencies"]["archive"] = "1.0.0".into();
        pkg["archive@1.0.0"] = json!({"integrity":artifact,"dependencies":{"bridge":"1.0.0"}});
        pkg["bridge@2.0.0"] = bridge_record("2.0.0", "2.0.0");
        pkg["engine@1.0.0"] = json!({"integrity":artifact});
        pkg["widget@1.0.0"]["snapshots"]
            .as_array_mut()
            .unwrap()
            .push(binding("2.0.0", "2.0.0"));
    }
    if nested {
        // The widget only forwards engine. A descendant of that provider
        // has the binding which both live source paths satisfied.
        let versions: &[&str] = if old { &["1.0.0", "2.0.0"] } else { &["2.0.0"] };
        pkg["probe@1.0.0"] = json!({"integrity":artifact,"peerDependencies":{"service":"^2"},
                "snapshots":versions.iter().map(|v|json!({"peerDependencies":{"service":{"version":v}}})).collect::<Vec<_>>()});
        for &v in versions {
            pkg[format!("service@{v}")] = json!({"integrity":artifact});
            pkg[format!("engine@{v}")]["dependencies"]["probe"] =
                json!({"version":"1.0.0","with":{"service":v}});
        }
    }
    if inherited_path {
        // Only this forwarded path observed the satisfied binding in both
        // sources. The regular entry in the old installation used engine 1.
        pkg[format!("entry@{entry}")]["dependencies"]["bridge"] = "1.0.0".into();
        manifest["dependencies"]["observer"] = entry.into();
        pkg[format!("observer@{entry}")] = json!({"integrity":artifact,"peerDependencies":{"bridge":{
            "below":true,"version":if old {"2.0.0"}else{"1.0.0"}
        }}});
    }
    let doc = json!({"lockfileVersion":"13.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "projects":{".":manifest},"packages":pkg});
    (doc, manifest)
}

#[test]
fn a_v13_below_pin_and_an_ordinary_edge_do_not_claim_a_direct_peer_requirement() {
    for (below, inherited_path, nested) in [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (true, false, true),
    ] {
        let (base, before) = v13_workspace("1.0.0", "1.0.0", below, inherited_path, nested);
        let (installed, after) = v13_workspace("2.0.0", "2.0.0", below, inherited_path, nested);
        let out = converge(
            &parse(base),
            &parse(installed),
            &[change(".", &before, &after)],
            Default::default(),
        )
        .unwrap();
        let d = out.project().unwrap();
        let entry = &d["snapshots"]["entry@2.0.0"];
        let bridge = &d["snapshots"][format!(
            "bridge@{}",
            entry["dependencies"]["bridge"].as_str().unwrap()
        )];
        if nested {
            let selected = bridge["dependencies"]["widget"].as_str().unwrap();
            assert!(selected.contains("(engine@2.0.0)"), "{selected}");
            continue;
        }
        let widget = &d["snapshots"][format!(
            "widget@{}",
            bridge["dependencies"]["widget"].as_str().unwrap()
        )];
        assert_eq!(
            widget["dependencies"]["engine"],
            if below { "1.0.0" } else { "2.0.0" }
        );
    }
}

#[test]
fn an_unrelated_roots_satisfied_peer_cannot_veto_a_historical_binding() {
    let (base, before) = workspace(false, "1.0.0");
    let (native, after) = workspace(true, "2.0.0");
    let elsewhere = |lock: &Lockfile| {
        let mut doc = lock.project().unwrap().clone();
        doc["importers"]["independent"] = json!({"dependencies":{"widget":{
            "specifier":"1","version":"1.0.0(engine@2.0.0)"}}});
        doc["packages"]["engine@2.0.0"] = json!({"resolution":{"integrity":"sha512-test"}});
        doc["snapshots"]["engine@2.0.0"] = json!({});
        doc["snapshots"]["widget@1.0.0(engine@2.0.0)"] = json!({"dependencies":{"engine":"2.0.0"}});
        parse(doc)
    };
    let out = converge(
        &elsewhere(&base),
        &elsewhere(&native),
        &[change(".", &before, &after)],
        Default::default(),
    )
    .unwrap();
    let d = out.project().unwrap();
    assert_eq!(
        d["snapshots"]["bridge@1.0.0(tag@1.0.0)(widget@1.0.0)"]["dependencies"]["widget"],
        "1.0.0(engine@1.0.0)"
    );
    assert_eq!(
        d["importers"]["independent"]["dependencies"]["widget"]["version"],
        "1.0.0(engine@2.0.0)"
    );
}

#[test]
fn hashed_provider_instances_preserve_the_live_required_peer() {
    use sha2::{Digest, Sha256};
    let hashed = |lock: &Lockfile| {
        let mut doc = lock.project().unwrap().clone();
        for engine in ["1.0.0", "2.0.0"] {
            let pin = format!("1.0.0(engine@{engine})");
            let Some(body) = doc["snapshots"]
                .as_object_mut()
                .unwrap()
                .remove(&format!("widget@{pin}"))
            else {
                continue;
            };
            let signature = format!("{:x}", Sha256::digest(format!("engine@{engine}")));
            let opaque = format!("1.0.0({})", &signature[..32]);
            for row in doc["snapshots"].as_object_mut().unwrap().values_mut() {
                if row["dependencies"]["widget"] == pin.as_str() {
                    row["dependencies"]["widget"] = opaque.as_str().into();
                }
            }
            doc["snapshots"][format!("widget@{opaque}")] = body;
        }
        parse(doc)
    };
    let (old, before) = workspace(false, "2.0.0");
    let (new, after) = workspace(true, "2.0.0");
    let out = converge(
        &hashed(&old),
        &hashed(&new),
        &[change(".", &before, &after)],
        Default::default(),
    )
    .unwrap();
    let doc = out.project().unwrap();
    let chosen =
        doc["snapshots"]["bridge@1.0.0(tag@1.0.0)(widget@1.0.0)"]["dependencies"]["widget"]
            .as_str()
            .unwrap();
    assert_eq!(
        doc["snapshots"][format!("widget@{chosen}")]["dependencies"]["engine"],
        "2.0.0"
    );
}

#[test]
fn a_different_publication_on_the_original_path_does_not_witness_the_contract() {
    let (base, before) = workspace(false, "2.0.0");
    let (native, after) = workspace(true, "2.0.0");
    let mut old = base.project().unwrap().clone();
    let body = old["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("widget@1.0.0(engine@2.0.0)")
        .unwrap();
    old["snapshots"]["widget@2.0.0(engine@2.0.0)"] = body;
    old["packages"]["widget@2.0.0"] = json!({"resolution":{"integrity":"sha512-another-release"},"peerDependencies":{"engine":"^2"}});
    let mut bridge = old["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("bridge@2.0.0(tag@1.0.0)(widget@1.0.0)")
        .unwrap();
    bridge["dependencies"]["widget"] = "2.0.0(engine@2.0.0)".into();
    old["packages"]["bridge@2.0.0"]["peerDependencies"]["widget"] = "2".into();
    old["snapshots"]["bridge@2.0.0(tag@1.0.0)(widget@2.0.0)"] = bridge;
    old["snapshots"]["entry@1.0.0"]["dependencies"]["bridge"] =
        "2.0.0(tag@1.0.0)(widget@2.0.0)".into();
    let out = converge(
        &parse(old),
        &native,
        &[change(".", &before, &after)],
        Default::default(),
    )
    .unwrap();
    assert_eq!(
        out.project().unwrap()["snapshots"]["bridge@1.0.0(tag@1.0.0)(widget@1.0.0)"]["dependencies"]
            ["widget"],
        "1.0.0(engine@1.0.0)"
    );
}

#[test]
fn an_unbound_source_is_not_a_witness_for_a_satisfied_binding() {
    let (base, before) = workspace(false, "2.0.0");
    let (native, after) = workspace(true, "2.0.0");
    let mut old = base.project().unwrap().clone();
    old["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("widget@1.0.0(engine@2.0.0)");
    old["snapshots"]["widget@1.0.0"] = json!({});
    old["snapshots"]["bridge@2.0.0(tag@1.0.0)(widget@1.0.0)"]["dependencies"]["widget"] =
        "1.0.0".into();
    let out = converge(
        &parse(old),
        &native,
        &[change(".", &before, &after)],
        Default::default(),
    )
    .unwrap();
    assert_eq!(
        out.project().unwrap()["snapshots"]["bridge@1.0.0(tag@1.0.0)(widget@1.0.0)"]["dependencies"]
            ["widget"],
        "1.0.0(engine@1.0.0)"
    );
}

#[test]
fn linked_peer_versions_are_checked_against_the_workspace_manifests() {
    let local = |lock: &Lockfile, directory: bool| {
        let mut d = lock.project().unwrap().clone();
        for v in ["1.0.0", "2.0.0"] {
            d["importers"][format!("engines/{v}")] = json!({});
            let source = format!("1.0.0(engine@{v})");
            let dir = format!("engines/{v}");
            let reference = if directory {
                format!("file:{dir}")
            } else {
                format!("link:{dir}")
            };
            let Some(mut widget) = d["snapshots"]
                .as_object_mut()
                .unwrap()
                .remove(&format!("widget@{source}"))
            else {
                continue;
            };
            d["packages"]
                .as_object_mut()
                .unwrap()
                .remove(&format!("engine@{v}"));
            d["snapshots"]
                .as_object_mut()
                .unwrap()
                .remove(&format!("engine@{v}"));
            widget["dependencies"]["engine"] = reference.as_str().into();
            let pin = if directory {
                d["packages"][format!("engine@{reference}")] =
                    json!({"resolution":{"directory":dir,"type":"directory"}});
                d["snapshots"][format!("engine@{reference}")] = json!({});
                format!("1.0.0(engine@{reference})")
            } else {
                format!("1.0.0(engine@engines+{v})")
            };
            for row in d["snapshots"].as_object_mut().unwrap().values_mut() {
                if row["dependencies"]["widget"] == source.as_str() {
                    row["dependencies"]["widget"] = pin.as_str().into();
                }
            }
            d["snapshots"][format!("widget@{pin}")] = widget;
        }
        parse(d)
    };
    let (base, before) = workspace(false, "2.0.0");
    let (installed, after) = workspace(true, "2.0.0");
    let one = json!({"name":"engine","version":"1.0.0"});
    let two = json!({"name":"engine","version":"2.0.0"});
    let changes = [
        change(".", &before, &after),
        change("engines/1.0.0", &one, &one),
        change("engines/2.0.0", &two, &two),
    ];
    for (directory, expected) in [(false, "link:engines/2.0.0"), (true, "file:engines/2.0.0")] {
        let base = local(&base, directory);
        let installed = local(&installed, directory);
        let out = converge(&base, &installed, &changes, Default::default()).unwrap();
        let mut reordered = changes;
        reordered.reverse();
        let other = converge(&base, &installed, &reordered, Default::default()).unwrap();
        assert!(out.documents_equal(&other));
        let doc = out.project().unwrap();
        let selected =
            doc["snapshots"]["bridge@1.0.0(tag@1.0.0)(widget@1.0.0)"]["dependencies"]["widget"]
                .as_str()
                .unwrap();
        assert_eq!(
            doc["snapshots"][format!("widget@{selected}")]["dependencies"]["engine"],
            expected
        );
    }
}

#[test]
fn an_unbound_archived_widget_cannot_replace_a_bound_required_peer_on_the_live_path() {
    let (base, before) = workspace(false, "2.0.0");
    let (native, after) = workspace(true, "2.0.0");
    let mut old = base.project().unwrap().clone();
    old["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("widget@1.0.0(engine@1.0.0)");
    old["snapshots"]["widget@1.0.0"] = json!({});
    old["snapshots"]["bridge@1.0.0(tag@1.0.0)(widget@1.0.0)"]["dependencies"]["widget"] =
        "1.0.0".into();
    let output = converge(
        &parse(old),
        &native,
        &[change(".", &before, &after)],
        Default::default(),
    )
    .unwrap();
    let doc = output.project().unwrap();
    assert_eq!(
        doc["snapshots"]["bridge@1.0.0(tag@1.0.0)(widget@1.0.0)"]["dependencies"]["widget"],
        "1.0.0(engine@2.0.0)"
    );
}
