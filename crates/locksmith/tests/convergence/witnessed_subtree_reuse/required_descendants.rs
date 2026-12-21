use super::{ADDED, BASE, installed_workspaces, json, lock, manifest, parse, pin};
use locksmith::{Lockfile, MergeContext, MergeTarget, WorkspaceConfig, inspect, merge};
use serde_json::Value;
use std::collections::BTreeMap;

mod file_providers;
mod linked_projects;

// Each host release supplies engine as an ordinary sibling of widget@1.
// Widget requires engine ^1. The stable anchor pins host ^1, while the
// adopter's new plugin admits both host releases.
fn graph(stable: bool, adopter: Option<(&str, &str, &str)>, stable_engine: &str) -> Value {
    let mut importers = json!({".":{}, "apps/stable":{}, "apps/new":{}});
    let mut snapshots = json!({});
    for (id, consumer, assignment) in [
        (
            "apps/stable",
            "anchor",
            stable.then_some((BASE, BASE, stable_engine)),
        ),
        ("apps/new", "plugin", adopter),
    ] {
        let Some((release, host, engine)) = assignment else {
            continue;
        };
        let entry = format!("{release}(host@{host})");
        let widget = format!("{BASE}(engine@{engine})");
        importers[id]["dependencies"][consumer] = pin(release, &entry);
        snapshots[format!("{consumer}@{entry}")] = json!({"dependencies":{"host":host}});
        snapshots[format!("host@{host}")] =
            json!({"dependencies":{"widget":widget,"engine":engine}});
        snapshots[format!("widget@{widget}")] = json!({"dependencies":{"engine":engine}});
        snapshots[format!("engine@{engine}")] = json!({});
    }
    let mut doc = lock(importers, snapshots).project().unwrap().clone();
    doc["settings"] =
        json!({"autoInstallPeers":true, "dedupePeers":true, "excludeLinksFromLockfile":false});
    if stable || adopter.is_some() {
        doc["packages"]["widget@1.0.0"]["peerDependencies"] = json!({"engine":"^1"});
    }
    if stable {
        doc["packages"]["anchor@1.0.0"]["peerDependencies"] = json!({"host":"^1"});
    }
    if let Some((release, _, _)) = adopter {
        let host_range = if release == "0.9.0" { "^1" } else { "*" };
        doc["packages"][format!("plugin@{release}")]["peerDependencies"] =
            json!({"host":host_range});
    }
    doc
}

fn widget_engine_users(lock: &Lockfile) -> Vec<String> {
    inspect(lock, &Default::default(), None)
        .unwrap()
        .peers
        .into_iter()
        .filter(|group| {
            group.requirement.requester == "widget@1.0.0" && group.requirement.peer == "engine"
        })
        .flat_map(|group| group.reachable_workspaces)
        .collect()
}

fn loaded<'a>(doc: &'a Value, importer: &str, path: &[&str]) -> Option<&'a str> {
    let (&first, rest) = path.split_first().unwrap();
    let mut name = first;
    let mut pin = doc["importers"][importer]["dependencies"][first]["version"].as_str()?;
    for &child in rest {
        pin = doc["snapshots"][format!("{name}@{pin}")]["dependencies"][child].as_str()?;
        name = child;
    }
    Some(pin)
}

fn check_paths(result: &Lockfile, stable_engine: &str, adopter_host: &str, adopter_engine: &str) {
    let doc = result.project().unwrap();
    for (id, consumer, expected_host, expected_engine) in [
        ("apps/stable", "anchor", BASE, stable_engine),
        ("apps/new", "plugin", adopter_host, adopter_engine),
    ] {
        assert_eq!(
            loaded(doc, id, &[consumer, "host"]),
            Some(expected_host),
            "{id}"
        );
        let widget_engine = loaded(doc, id, &[consumer, "host", "widget", "engine"]);
        assert_eq!(
            widget_engine,
            loaded(doc, id, &[consumer, "host", "engine"])
        );
        assert_eq!(widget_engine, Some(expected_engine), "{id}");
    }
}

fn check_convergence(
    stable_engine: &str,
    adopter_host: &str,
    adopter_engine: &str,
    affected: &[&str],
) {
    let target = graph(true, None, stable_engine);
    let installed = graph(true, Some((BASE, ADDED, BASE)), stable_engine);
    assert_eq!(widget_engine_users(&parse(target.clone())), affected);
    assert_eq!(widget_engine_users(&parse(installed.clone())), affected);
    let converged = installed_workspaces(&target, &installed, &["apps/new"]);
    assert_eq!(widget_engine_users(&converged), affected);
    check_paths(&converged, stable_engine, adopter_host, adopter_engine);
}

fn check_merge(
    make: impl Fn(bool, Option<(&'static str, &'static str, &'static str)>) -> Value,
    stable_engine: &str,
    adopter_host: &str,
    adopter_engine: &str,
    affected: &[&str],
) {
    let installed = make(true, Some((BASE, ADDED, BASE)));
    let manifests: BTreeMap<_, _> = [".", "apps/stable", "apps/new"]
        .into_iter()
        .map(|id| (id.to_owned(), manifest(&installed, id)))
        .collect();
    let config = WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
    let ancestor = parse(make(false, None));
    let preferred = parse(make(true, None));
    let incoming = parse(make(false, Some((BASE, ADDED, BASE))));
    for (ours, theirs, target) in [
        (&preferred, &incoming, MergeTarget::Ours),
        (&incoming, &preferred, MergeTarget::Theirs),
    ] {
        let context = MergeContext {
            target,
            manifests: &manifests,
            configuration: &config,
            configurations: [&config; 3],
            patches: &BTreeMap::new(),
            registry: None,
        };
        let merged = merge(&ancestor, ours, theirs, Some(&context)).unwrap();
        merged.validate(Default::default()).unwrap();
        assert_eq!(widget_engine_users(&merged), affected);
        check_paths(&merged, stable_engine, adopter_host, adopter_engine);
        let (ours, theirs) = match target {
            MergeTarget::Ours => (&preferred, &merged),
            MergeTarget::Theirs => (&merged, &preferred),
        };
        assert!(
            merge(&ancestor, ours, theirs, Some(&context))
                .unwrap()
                .documents_equal(&merged)
        );
    }
}

#[test]
fn an_existing_required_peer_warning_must_not_spread_to_a_new_adopter() {
    check_convergence(ADDED, ADDED, BASE, &["apps/stable"]);
}

#[test]
fn a_warning_on_another_path_in_the_same_importer_cannot_witness_the_new_plugin() {
    let mut target = graph(true, None, ADDED);
    let mut installed = graph(true, Some((BASE, ADDED, BASE)), ADDED);
    for doc in [&mut target, &mut installed] {
        doc["importers"]["apps/new"]["dependencies"]["toolbox"] = pin(BASE, BASE);
        doc["packages"]["toolbox@1.0.0"] = json!({"resolution":{"integrity":"sha512-toolbox"}});
        doc["snapshots"]["toolbox@1.0.0"] =
            json!({"dependencies":{"engine":ADDED,"widget":"1.0.0(engine@2.0.0)"}});
    }
    // Toolbox already reaches the invalid widget, so the same project list
    // would be reported even if the plugin also acquired that binding.
    let affected = ["apps/new", "apps/stable"];
    assert_eq!(widget_engine_users(&parse(installed.clone())), affected);
    let result = installed_workspaces(&target, &installed, &["apps/new"]);
    assert_eq!(widget_engine_users(&result), affected);
    let doc = result.project().unwrap();
    assert_eq!(
        loaded(doc, "apps/new", &["toolbox", "widget", "engine"]),
        Some(ADDED)
    );
    assert_eq!(
        loaded(doc, "apps/new", &["plugin", "host", "widget", "engine"]),
        Some(BASE)
    );
}

#[test]
fn a_contextual_merge_must_not_spread_the_targets_required_peer_warning_to_the_other_branch() {
    check_merge(
        |s, a| graph(s, a, ADDED),
        ADDED,
        ADDED,
        BASE,
        &["apps/stable"],
    );
}

#[test]
fn an_installed_optional_peer_must_keep_satisfying_its_range_for_a_new_adopter() {
    let make = |stable, adopter| {
        let mut doc = graph(stable, adopter, ADDED);
        if let Some(widget) = doc["packages"].get_mut("widget@1.0.0") {
            widget["peerDependenciesMeta"] = json!({"engine":{"optional":true}});
        }
        doc
    };
    let installed = make(true, Some((BASE, ADDED, BASE)));
    let result = installed_workspaces(&make(true, None), &installed, &["apps/new"]);
    assert_eq!(widget_engine_users(&result), ["apps/stable"]);
    check_paths(&result, ADDED, ADDED, BASE);
    check_merge(make, ADDED, ADDED, BASE, &["apps/stable"]);
}

#[test]
fn a_new_adopter_can_reuse_the_whole_host_when_its_widget_keeps_a_compatible_engine() {
    check_convergence("1.1.0", BASE, "1.1.0", &[]);
    check_merge(|s, a| graph(s, a, "1.1.0"), "1.1.0", BASE, "1.1.0", &[]);
}

#[test]
fn an_upgraded_plugin_can_reuse_the_host_when_the_same_widget_peer_was_already_unmet_on_its_path() {
    let target = graph(true, Some(("0.9.0", BASE, ADDED)), ADDED);
    let installed = graph(true, Some((BASE, ADDED, ADDED)), ADDED);
    let affected = ["apps/new", "apps/stable"];
    for doc in [&target, &installed] {
        assert_eq!(widget_engine_users(&parse(doc.clone())), affected);
        assert_eq!(
            loaded(doc, "apps/new", &["plugin", "host", "widget", "engine"]),
            Some(ADDED)
        );
    }
    let result = installed_workspaces(&target, &installed, &["apps/new"]);
    assert_eq!(widget_engine_users(&result), affected);
    check_paths(&result, ADDED, BASE, ADDED);
    assert_eq!(
        result.project(),
        Some(&graph(true, Some((BASE, BASE, ADDED)), ADDED))
    );
}

#[test]
fn adopting_a_hosts_peer_provider_must_not_remove_a_required_engine_from_its_widget() {
    // In group@1, widget (^1) and other (^2) cannot agree on an automatic
    // engine. Group@2 supplies a compatible ordinary engine to its widget.
    let make = |added: bool| {
        let mut roots = json!({".":{}, "apps/new":{}, "apps/stable":{"dependencies":{
            "anchor":pin(BASE,"1.0.0(host@1.0.0)")
        }}});
        let mut snapshots = json!({
            "anchor@1.0.0(host@1.0.0)":{"dependencies":{"host":"1.0.0(group@1.0.0)"}},
            "host@1.0.0(group@1.0.0)":{"dependencies":{"group":BASE}},
            "group@1.0.0":{"dependencies":{"other":BASE,"widget":BASE},"transitivePeerDependencies":["engine"]},
            "other@1.0.0":{},"widget@1.0.0":{}
        });
        if added {
            roots["apps/new"]["dependencies"]["plugin"] = pin(BASE, "1.0.0(host@2.0.0)");
            snapshots["plugin@1.0.0(host@2.0.0)"] =
                json!({"dependencies":{"host":"2.0.0(group@2.0.0)"}});
            snapshots["host@2.0.0(group@2.0.0)"] = json!({"dependencies":{"group":ADDED}});
            snapshots["group@2.0.0"] =
                json!({"dependencies":{"widget":"1.0.0(engine@1.0.0)","engine":BASE}});
            snapshots["widget@1.0.0(engine@1.0.0)"] = json!({"dependencies":{"engine":BASE}});
            snapshots["engine@1.0.0"] = json!({});
        }
        let mut doc = lock(roots, snapshots).project().unwrap().clone();
        doc["settings"] =
            json!({"autoInstallPeers":true,"dedupePeers":true,"excludeLinksFromLockfile":false});
        for (pkg, name, range) in [
            ("anchor@1.0.0", "host", "^1"),
            ("host@1.0.0", "group", "^1"),
            ("other@1.0.0", "engine", "^2"),
            ("widget@1.0.0", "engine", "^1"),
        ] {
            doc["packages"][pkg]["peerDependencies"] = json!({name:range});
        }
        if added {
            doc["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"host":"*"});
            doc["packages"]["host@2.0.0"]["peerDependencies"] = json!({"group":"^2"});
        }
        doc
    };
    let target = make(false);
    let installed = make(true);
    assert_eq!(
        widget_engine_users(&parse(installed.clone())),
        ["apps/stable"]
    );
    let out = installed_workspaces(&target, &installed, &["apps/new"]);
    assert_eq!(widget_engine_users(&out), ["apps/stable"]);
    let doc = out.project().unwrap();
    assert_eq!(
        loaded(doc, "apps/stable", &["anchor", "host", "group", "widget"]),
        Some(BASE)
    );
    assert_eq!(
        loaded(
            doc,
            "apps/stable",
            &["anchor", "host", "group", "widget", "engine"]
        ),
        None
    );
    let widget_engine = loaded(
        doc,
        "apps/new",
        &["plugin", "host", "group", "widget", "engine"],
    );
    assert_eq!(widget_engine, Some(BASE));
    assert_eq!(
        widget_engine,
        loaded(doc, "apps/new", &["plugin", "host", "group", "engine"])
    );
}
