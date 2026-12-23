mod file_source;
mod linked_engine;
mod local_provider;

use super::{change, parse};
use locksmith::{Lockfile, converge};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Guard {
    ExistingHost,
    AddedHost,
    SharedConsumer,
    SharedSuite,
    OrdinarySibling,
    TwoFreeRoots,
}

fn branch(guard: Guard, feature_host: Option<&str>) -> (Lockfile, BTreeMap<String, Value>) {
    let mut importers = json!({".":{},"stable":{},"guard":{},"feature":{},"mirror":{}});
    let mut manifests = BTreeMap::new();
    let mut snapshots = json!({});
    let mut root = |id: &str, dep: &str, spec: &str, raw: &str| {
        importers[id]["dependencies"][dep] = json!({"specifier":spec,"version":raw});
    };
    let bound = |host: &str| format!("1.0.0(host@{host})");
    let old = "1.0.0";
    let new = "2.0.0";
    let suite = |host: &str, snapshots: &mut Value| {
        let pin = bound(host);
        snapshots[format!("suite@{pin}")] =
            json!({"dependencies":{"alpha":pin,"bravo":pin},"transitivePeerDependencies":["host"]});
    };
    root("stable", "host", old, old);
    for name in ["alpha", "bravo"] {
        root("stable", name, old, &bound(old));
        snapshots[format!("{name}@{}", bound(old))] = json!({"dependencies":{"host":old}});
    }
    snapshots["host@1.0.0"] = json!({});
    if guard != Guard::OrdinarySibling && (guard != Guard::AddedHost || feature_host.is_some()) {
        root("guard", "host", new, new);
        snapshots["host@2.0.0"] = json!({});
    }
    if matches!(guard, Guard::SharedConsumer | Guard::SharedSuite) {
        snapshots[format!("alpha@{}", bound(new))] = json!({"dependencies":{"host":new}});
        if guard == Guard::SharedConsumer {
            root("guard", "alpha", old, &bound(new));
        } else {
            root("guard", "suite", old, &bound(new));
            snapshots[format!("bravo@{}", bound(new))] = json!({"dependencies":{"host":new}});
            suite(new, &mut snapshots);
        }
    }
    if let Some(host) = feature_host {
        root("feature", "suite", old, &bound(host));
        snapshots[format!("host@{host}")] = json!({});
        for name in ["alpha", "bravo"] {
            snapshots[format!("{name}@{}", bound(host))] = json!({"dependencies":{"host":host}});
        }
        suite(host, &mut snapshots);
        if guard == Guard::TwoFreeRoots {
            root("mirror", "suite", old, &bound(host));
        }
        if guard == Guard::OrdinarySibling {
            root("feature", "pinned", old, old);
            snapshots["host@2.0.0"] = json!({});
            snapshots[format!("alpha@{}", bound(new))] = json!({"dependencies":{"host":new}});
            snapshots["pinned@1.0.0"] = json!({"dependencies":{"alpha":bound(new),"host":new}});
        }
    }
    for (id, record) in importers.as_object().unwrap() {
        let mut manifest = json!({});
        for (dep, pin) in record["dependencies"].as_object().into_iter().flatten() {
            manifest["dependencies"][dep] = pin["specifier"].clone();
        }
        manifests.insert(id.clone(), manifest);
    }
    let mut packages = json!({});
    for key in snapshots.as_object().unwrap().keys() {
        let pkg = key.split('(').next().unwrap();
        packages[pkg] = json!({"resolution":{"integrity":format!("sha512-{pkg}")}});
        if matches!(pkg, "alpha@1.0.0" | "bravo@1.0.0") {
            packages[pkg]["peerDependencies"] = json!({"host":"*"});
        }
    }
    (
        parse(
            json!({"lockfileVersion":"9.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
        "importers":importers,"packages":packages,"snapshots":snapshots}),
        ),
        manifests,
    )
}

#[test]
fn automatic_peers_reuse_existing_consumers_while_explicit_paths_keep_their_instances() {
    for guard in [
        Guard::ExistingHost,
        Guard::AddedHost,
        Guard::SharedConsumer,
        Guard::SharedSuite,
        Guard::OrdinarySibling,
        Guard::TwoFreeRoots,
    ] {
        let (target, before) = branch(guard, None);
        let (candidate, after) = branch(guard, Some("2.0.0"));
        let expected = if guard == Guard::SharedSuite {
            &candidate
        } else {
            &branch(guard, Some("1.0.0")).0
        };
        let changes: Vec<_> = after
            .iter()
            .filter(|(id, value)| before[*id] != **value)
            .map(|(id, value)| change(id, &before[id], value))
            .collect();
        let out = converge(&target, &candidate, &changes, Default::default()).unwrap();
        out.validate(Default::default()).unwrap();
        assert!(
            out.documents_equal(expected),
            "{guard:?}: {}",
            out.project().unwrap()
        );
        let again = converge(&target, &out, &changes, Default::default()).unwrap();
        assert!(again.documents_equal(&out));
    }
}

#[test]
fn scoped_reuse_preserves_v13_direct_and_below_selections_through_serialization() {
    let branch = |feature: Option<&str>, outer: bool| {
        let mut doc = json!({"lockfileVersion":"13.0",
        "projects":{
            ".":{},"stable":{"dependencies":{"host":"1.0.0","alpha":"1.0.0","bravo":"1.0.0"}},
            "guard":{"dependencies":{"host":"2.0.0"}},"feature":{}
        },
        "packages":{
            "host@1.0.0":{"integrity":"sha512-host1"},"host@2.0.0":{"integrity":"sha512-host2"}
        }});
        for name in ["alpha", "bravo"] {
            let pkg = format!("{name}@1.0.0");
            let direct = |host| json!({"peerDependencies":{"host":{"version":host}}});
            let instances = if feature == Some("2.0.0") || (outer && name == "alpha") {
                vec![direct("1.0.0"), direct("2.0.0")]
            } else {
                vec![direct("1.0.0")]
            };
            doc["packages"][pkg] = json!({"integrity":format!("sha512-{name}"),
                "peerDependencies":{"host":"*"},"snapshots":instances});
        }
        if outer {
            doc["projects"]["feature"]["dependencies"]["alpha"] =
                json!({"specifier":"1.0.0","with":{"host":"2.0.0"}});
        }
        if let Some(host) = feature {
            doc["projects"]["feature"]["dependencies"]["suite"] = "1.0.0".into();
            doc["packages"]["reader@1.0.0"] = json!({"integrity":"sha512-reader",
                "peerDependencies":{"alpha":{"specifier":"*","version":"1.0.0"}}});
            doc["packages"]["suite@1.0.0"] = json!({"integrity":"sha512-suite",
                "dependencies":{"alpha":"1.0.0","bravo":"1.0.0","reader":"1.0.0"},
                "peerDependencies":{"host":{"version":host,"below":true}}});
        }
        parse(doc)
    };
    for outer in [false, true] {
        let before = if outer {
            json!({"dependencies":{"alpha":"1.0.0"}})
        } else {
            json!({})
        };
        let mut after = before.clone();
        after["dependencies"]["suite"] = "1.0.0".into();
        let changes = [change("feature", &before, &after)];
        let target = branch(None, outer);
        let installed = branch(Some("2.0.0"), outer);
        let expected = branch(Some(if outer { "2.0.0" } else { "1.0.0" }), outer);
        let out = converge(&target, &installed, &changes, Default::default()).unwrap();
        assert!(
            out.documents_equal(&expected),
            "outer={outer}: {}",
            out.project().unwrap()
        );
        let rendered = out.to_yaml(Default::default()).unwrap();
        let parsed = Lockfile::parse(&rendered).unwrap();
        parsed.validate(Default::default()).unwrap();
        assert!(parsed.documents_equal(&expected));
        assert!(
            converge(&target, &parsed, &changes, Default::default())
                .unwrap()
                .documents_equal(&parsed)
        );
    }
}

#[test]
fn a_new_dependency_cycle_moves_as_one_component_with_its_peer_consumers() {
    let branch = |host: Option<&str>, same_children: bool| {
        let (lock, manifests) = branch(Guard::ExistingHost, host);
        let mut doc = lock.project().unwrap().clone();
        let stable = "alpha@1.0.0(host@1.0.0)";
        doc["packages"]["leaf@1.0.0"] = json!({"resolution":{"integrity":"sha512-leaf1"}});
        doc["snapshots"]["leaf@1.0.0"] = json!({});
        doc["snapshots"][stable]["dependencies"]["leaf"] = "1.0.0".into();
        if let Some(host) = host {
            let pin = format!("1.0.0(host@{host})");
            doc["snapshots"][format!("suite@{pin}")]["dependencies"]["relay"] = json!(pin);
            doc["packages"]["relay@1.0.0"] = json!({"resolution":{"integrity":"sha512-relay"}});
            doc["snapshots"][format!("relay@{pin}")] = json!({
                "dependencies":{"suite":pin,"alpha":pin},"transitivePeerDependencies":["host"]
            });
            let leaf = if same_children { "1.0.0" } else { "2.0.0" };
            doc["snapshots"][format!("alpha@{pin}")]["dependencies"]["leaf"] = leaf.into();
            if !same_children {
                doc["packages"]["leaf@2.0.0"] = json!({"resolution":{"integrity":"sha512-leaf2"}});
                doc["snapshots"]["leaf@2.0.0"] = json!({});
            }
        }
        (parse(doc), manifests)
    };
    let (target, before) = branch(None, true);
    for same_children in [true, false] {
        let (candidate, after) = branch(Some("2.0.0"), same_children);
        let expected = if same_children {
            branch(Some("1.0.0"), true).0
        } else {
            candidate.clone()
        };
        let out = converge(
            &target,
            &candidate,
            &[change("feature", &before["feature"], &after["feature"])],
            Default::default(),
        )
        .unwrap();
        out.validate(Default::default()).unwrap();
        assert!(
            out.documents_equal(&expected),
            "same children = {same_children}; {}",
            out.project().unwrap()
        );
    }
}

#[test]
fn an_inherited_host_cannot_authorize_rebinding_a_child_from_a_different_host() {
    let (base, _) = branch(Guard::ExistingHost, None);
    let (original, _) = branch(Guard::ExistingHost, Some("2.0.0"));
    let mut doc = original.project().unwrap().clone();
    // The parent already records the proposed destination through bravo,
    // while alpha still loads the other host in this merged graph.
    let rows = doc["snapshots"].as_object_mut().unwrap();
    let mut suite = rows.remove("suite@1.0.0(host@2.0.0)").unwrap();
    suite["dependencies"]["bravo"] = "1.0.0(host@1.0.0)".into();
    rows.insert("suite@1.0.0(host@1.0.0)".into(), suite);
    rows.remove("bravo@1.0.0(host@2.0.0)").unwrap();
    doc["importers"]["feature"]["dependencies"]["suite"]["version"] = "1.0.0(host@1.0.0)".into();
    let installed = parse(doc);
    installed.validate(Default::default()).unwrap();
    let after = json!({"dependencies":{"suite":"1.0.0"}});
    let output = converge(
        &base,
        &installed,
        &[change("feature", &json!({}), &after)],
        Default::default(),
    )
    .unwrap();
    assert!(output.documents_equal(&installed));
}

#[test]
fn a_scoped_fold_preserves_both_sides_of_nested_peer_cycles() {
    let base = Lockfile::parse(include_str!("../fixtures/scoped-peer-cycles/base.yaml")).unwrap();
    let installed =
        Lockfile::parse(include_str!("../fixtures/scoped-peer-cycles/donor.yaml")).unwrap();
    let after = json!({"dependencies":{"clock":"1.0.0","engine":"1.0.0","suite":"1.0.0"}});
    let output = converge(
        &base,
        &installed,
        &[change("feature", &json!({}), &after)],
        Default::default(),
    )
    .unwrap();
    output.validate(Default::default()).unwrap();
    let doc = output.project().unwrap();
    let deps = |name: &str, pin: &Value| {
        &doc["snapshots"][format!("{name}@{}", pin.as_str().unwrap())]["dependencies"]
    };
    let feature = &doc["importers"]["feature"]["dependencies"];
    let pin = &feature["suite"]["version"];
    let suite = deps("suite", pin);
    let widget = deps("widget", &suite["widget"]);
    let renderer = deps("renderer", &suite["renderer"]);
    let frame = deps("frame", &suite["frame"]);
    assert_eq!(&frame["suite"], pin);
    assert_eq!(renderer["widget"], suite["widget"]);
    assert_eq!(widget["renderer"], suite["renderer"]);
    assert_eq!(widget["host"], deps("alpha", &suite["alpha"])["host"]);
    assert_eq!(widget["engine"], feature["engine"]["version"]);
}

#[test]
fn distinct_hashed_suites_cannot_collapse_their_different_ordinary_dependencies() {
    let base = Lockfile::parse(include_str!("../fixtures/scoped-mixed-hashes/base.yaml")).unwrap();
    // pnpm 9.15 and 12.29 used different hashes for the long host suffix.
    // Merging the branch lockfiles preserves each suite's installed color.
    let installed =
        Lockfile::parse(include_str!("../fixtures/scoped-mixed-hashes/merged.yaml")).unwrap();
    let config = locksmith::WorkspaceConfig::from_pnpm_version(
        &json!({"peersSuffixMaxLength":12}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    let before = json!({});
    let left = json!({"dependencies":{"suite":"1.0.0","color":"1.0.0"}});
    let right = json!({"dependencies":{"suite":"1.0.0","color":"2.0.0"}});
    let output = converge(
        &base,
        &installed,
        &[
            change("left", &before, &left),
            change("right", &before, &right),
        ],
        locksmith::ConvergeOptions {
            configuration: Some(&config),
            ..Default::default()
        },
    )
    .unwrap();
    output.validate(Default::default()).unwrap();
    let doc = output.project().unwrap();
    for (id, color) in [("left", "1.0.0"), ("right", "2.0.0")] {
        let suite = doc["importers"][id]["dependencies"]["suite"]["version"]
            .as_str()
            .unwrap();
        assert_eq!(
            doc["snapshots"][format!("suite@{suite}")]["dependencies"]["color"],
            color
        );
    }
}

#[test]
fn reusing_a_host_preserves_the_concrete_renderer_of_a_peer_cycle() {
    let before = json!({"dependencies":{"clock":"1.0.0","engine":"1.0.0","renderer":"1.0.0"}});
    let mut after = before.clone();
    after["dependencies"]["suite"] = "1.0.0".into();
    for (native, cyclic) in [
        (
            include_str!("../fixtures/scoped-host-cycle/acyclic.yaml"),
            false,
        ),
        (
            include_str!("../fixtures/scoped-host-cycle/cyclic.yaml"),
            true,
        ),
    ] {
        let installed = Lockfile::parse(native).unwrap();
        // Adding suite produced just two new snapshots and its package.
        let mut baseline = installed.project().unwrap().clone();
        let feature = baseline["importers"]["feature"]["dependencies"]
            .as_object_mut()
            .unwrap();
        let pin = feature.remove("suite").unwrap();
        let rows = baseline["snapshots"].as_object_mut().unwrap();
        let suite = rows
            .remove(&format!("suite@{}", pin["version"].as_str().unwrap()))
            .unwrap();
        rows.remove(&format!(
            "alpha@{}",
            suite["dependencies"]["alpha"].as_str().unwrap()
        ))
        .unwrap();
        baseline["packages"]
            .as_object_mut()
            .unwrap()
            .remove("suite@1.0.0")
            .unwrap();
        let output = converge(
            &parse(baseline),
            &installed,
            &[change("feature", &before, &after)],
            Default::default(),
        )
        .unwrap();
        output.validate(Default::default()).unwrap();
        let doc = output.project().unwrap();
        let deps = |name: &str, pin: &Value| {
            &doc["snapshots"][format!("{name}@{}", pin.as_str().unwrap())]["dependencies"]
        };
        let feature = &doc["importers"]["feature"]["dependencies"];
        let alpha = &deps("suite", &feature["suite"]["version"])["alpha"];
        let host = &deps("alpha", alpha)["host"];
        let renderer = &deps("host", host)["renderer"];
        assert_eq!(renderer, &feature["renderer"]["version"]);
        if cyclic {
            assert_eq!(&deps("renderer", renderer)["host"], host);
        } else {
            assert_eq!(
                host,
                &doc["importers"]["stable"]["dependencies"]["host"]["version"]
            );
        }
    }
}

#[test]
fn unreachable_target_consumers_do_not_select_an_automatic_peer() {
    let (target, before) = branch(Guard::ExistingHost, None);
    let (candidate, after) = branch(Guard::ExistingHost, Some("2.0.0"));
    let remove_stable = |lock: &Lockfile| {
        let mut doc = lock.project().unwrap().clone();
        doc["importers"]["stable"] = json!({});
        parse(doc)
    };
    let installed = remove_stable(&candidate);
    let orphaned = remove_stable(&target);
    let empty = json!({});
    for (base, stable_manifest) in [(&target, &before["stable"]), (&orphaned, &empty)] {
        let changes = [
            change("feature", &before["feature"], &after["feature"]),
            change("stable", stable_manifest, &empty),
        ];
        for no_orphans in [false, true] {
            let out = converge(
                base,
                &installed,
                &changes,
                locksmith::ConvergeOptions {
                    no_orphans,
                    ..Default::default()
                },
            )
            .unwrap();
            let doc = out.project().unwrap();
            assert_eq!(
                doc["importers"]["feature"]["dependencies"]["suite"]["version"],
                "1.0.0(host@2.0.0)"
            );
            assert_eq!(
                doc["snapshots"]["alpha@1.0.0(host@2.0.0)"]["dependencies"]["host"],
                "2.0.0"
            );
        }
    }
}

#[test]
fn a_peer_consumer_stays_bound_to_the_instance_supplied_by_its_sibling() {
    let (target, before) = branch(Guard::ExistingHost, None);
    let (candidate, _) = branch(Guard::ExistingHost, Some("2.0.0"));
    let peer = "1.0.0(host@2.0.0)";
    let reader = format!("1.0.0(alpha@{peer})");
    for provider_scope in [None, Some("feature"), Some(".")] {
        let mut doc = candidate.project().unwrap().clone();
        doc["packages"]["reader@1.0.0"] =
            json!({"resolution":{"integrity":"sha512-reader"},"peerDependencies":{"alpha":"*"}});
        doc["snapshots"][format!("reader@{reader}")] = json!({"dependencies":{"alpha":peer}});
        let mut after = before.clone();
        if let Some(id) = provider_scope {
            doc["packages"]
                .as_object_mut()
                .unwrap()
                .remove("suite@1.0.0");
            doc["snapshots"]
                .as_object_mut()
                .unwrap()
                .remove(&format!("suite@{peer}"));
            doc["importers"]["feature"] = json!({});
            doc["importers"][id]["dependencies"] = json!({
                "alpha":{"specifier":"1.0.0","version":peer},
                "bravo":{"specifier":"1.0.0","version":peer}
            });
            doc["importers"]["feature"]["dependencies"]["reader"] =
                json!({"specifier":"1.0.0","version":reader});
            after.get_mut(id).unwrap()["dependencies"] = json!({"alpha":"1.0.0","bravo":"1.0.0"});
            after.get_mut("feature").unwrap()["dependencies"]["reader"] = "1.0.0".into();
        } else {
            doc["snapshots"][format!("suite@{peer}")]["dependencies"]["reader"] = json!(reader);
            after.insert("feature".into(), json!({"dependencies":{"suite":"1.0.0"}}));
        }
        let changes: Vec<_> = after
            .iter()
            .filter(|(id, value)| before[*id] != **value)
            .map(|(id, value)| change(id, &before[id], value))
            .collect();
        let input = parse(doc);
        input.validate(Default::default()).unwrap();
        let out = converge(&target, &input, &changes, Default::default()).unwrap();
        let out = out.project().unwrap();
        let feature = &out["importers"]["feature"]["dependencies"];
        let (supplied, read) = if let Some(id) = provider_scope {
            let root = &out["importers"][id]["dependencies"];
            assert_eq!(root["bravo"]["version"], "1.0.0(host@1.0.0)");
            (&root["alpha"]["version"], &feature["reader"]["version"])
        } else {
            assert_eq!(feature["suite"]["version"], "1.0.0(host@1.0.0)");
            assert_eq!(out["snapshots"].as_object().unwrap().len(), 6);
            let suite = format!("suite@{}", feature["suite"]["version"].as_str().unwrap());
            (
                &out["snapshots"][&suite]["dependencies"]["alpha"],
                &out["snapshots"][&suite]["dependencies"]["reader"],
            )
        };
        let reader = format!("reader@{}", read.as_str().unwrap());
        assert_eq!(
            supplied, &out["snapshots"][reader]["dependencies"]["alpha"],
            "provider scope = {provider_scope:?}"
        );
    }
}

#[test]
fn a_sibling_receiving_two_moving_providers_keeps_both_instances_consistent() {
    let (base, before) = branch(Guard::ExistingHost, None);
    let (installed, after) = branch(Guard::ExistingHost, Some("2.0.0"));
    let host = "1.0.0(host@2.0.0)";
    let viewer = format!("1.0.0(bravo@{host})");
    let gamma = format!("1.0.0(alpha@{host})(viewer@{viewer})");
    let mut doc = installed.project().unwrap().clone();
    doc["packages"]["viewer@1.0.0"] =
        json!({"resolution":{"integrity":"sha512-viewer"},"peerDependencies":{"bravo":"*"}});
    doc["packages"]["gamma@1.0.0"] = json!({"resolution":{"integrity":"sha512-gamma"},"peerDependencies":{"alpha":"*","viewer":"*"}});
    doc["snapshots"][format!("viewer@{viewer}")] = json!({"dependencies":{"bravo":host}});
    doc["snapshots"][format!("gamma@{gamma}")] =
        json!({"dependencies":{"alpha":host,"viewer":viewer}});
    let suite = &mut doc["snapshots"][format!("suite@{host}")]["dependencies"];
    suite["viewer"] = viewer.into();
    suite["gamma"] = gamma.into();
    let output = converge(
        &base,
        &parse(doc),
        &[change("feature", &before["feature"], &after["feature"])],
        Default::default(),
    )
    .unwrap();
    output.validate(Default::default()).unwrap();
    let doc = output.project().unwrap();
    let deps = |name: &str, pin: &Value| {
        &doc["snapshots"][format!("{name}@{}", pin.as_str().unwrap())]["dependencies"]
    };
    let suite = deps(
        "suite",
        &doc["importers"]["feature"]["dependencies"]["suite"]["version"],
    );
    let viewer = deps("viewer", &suite["viewer"]);
    let gamma = deps("gamma", &suite["gamma"]);
    assert_eq!(viewer["bravo"], suite["bravo"]);
    assert_eq!(gamma["alpha"], suite["alpha"]);
    assert_eq!(gamma["viewer"], suite["viewer"]);
}

#[test]
fn a_shared_flat_reader_keeps_the_provider_selected_by_its_explicit_workspace() {
    let make = |added: bool| {
        let (lock, mut manifests) = branch(Guard::ExistingHost, added.then_some("2.0.0"));
        let mut doc = lock.project().unwrap().clone();
        doc["settings"]["dedupePeers"] = true.into();
        if added {
            let alpha = "1.0.0(host@2.0.0)";
            // alpha has the same release in both contexts. A flat reader key
            // can represent only one concrete alpha edge shared by its callers.
            let reader = "1.0.0(alpha@1.0.0)";
            doc["packages"]["reader@1.0.0"] = json!({
                "resolution":{"integrity":"sha512-reader"},"peerDependencies":{"alpha":"*"}
            });
            doc["snapshots"][format!("reader@{reader}")] = json!({"dependencies":{"alpha":alpha}});
            doc["snapshots"][format!("suite@{alpha}")]["dependencies"]["reader"] = reader.into();
            for (name, pin) in [("alpha", alpha), ("reader", reader)] {
                doc["importers"]["guard"]["dependencies"][name] =
                    json!({"specifier":"1.0.0","version":pin});
                manifests.get_mut("guard").unwrap()["dependencies"][name] = "1.0.0".into();
            }
        }
        (parse(doc), manifests)
    };
    let (base, before) = make(false);
    let (installed, after) = make(true);
    let changes = ["feature", "guard"].map(|id| change(id, &before[id], &after[id]));
    let out = converge(&base, &installed, &changes, Default::default()).unwrap();
    let graph = out.project().unwrap();
    let guard = &graph["importers"]["guard"]["dependencies"];
    let guard_reader = guard["reader"]["version"].as_str().unwrap();
    let guard_alpha = guard["alpha"]["version"].as_str().unwrap();
    assert_eq!(guard_alpha, "1.0.0(host@2.0.0)");
    assert_eq!(
        graph["snapshots"][format!("reader@{guard_reader}")]["dependencies"]["alpha"],
        guard_alpha
    );
    let suite = graph["importers"]["feature"]["dependencies"]["suite"]["version"]
        .as_str()
        .unwrap();
    let children = &graph["snapshots"][format!("suite@{suite}")]["dependencies"];
    let reader = children["reader"].as_str().unwrap();
    assert_eq!(
        graph["snapshots"][format!("reader@{reader}")]["dependencies"]["alpha"],
        children["alpha"].as_str().unwrap()
    );
}

#[test]
fn a_registry_peer_reuses_only_a_registry_host_with_a_compatible_optional_engine() {
    let linked = "1.0.0(host@packages+host)";
    for (stable_host, optional_engine, expected) in [
        ("1.0.0", false, "1.0.0"),
        ("1.0.0", true, "2.0.0"),
        ("file:host.tgz", false, "2.0.0"),
    ] {
        let stable_alpha = format!("1.0.0(host@{stable_host})");
        let stable_spec = if stable_host.starts_with("file:") {
            "file:../host.tgz"
        } else {
            stable_host
        };
        let make = |added| {
            let mut projects = json!({
                "packages/host":{},"feature":{},
                "linked":{"dependencies":{"alpha":{"specifier":"1.0.0","version":linked},"host":{"specifier":"workspace:*","version":"link:../packages/host"}}},
                "stable":{"dependencies":{"alpha":{"specifier":"1.0.0","version":stable_alpha},"host":{"specifier":stable_spec,"version":stable_host}}},
                "guard":{"dependencies":{"host":{"specifier":"2.0.0","version":"2.0.0"}}}
            });
            let mut records = json!({
                format!("alpha@{linked}"):{"dependencies":{"host":"link:packages/host"}},
                format!("alpha@{stable_alpha}"):{"dependencies":{"host":stable_host}},
                format!("host@{stable_host}"):{},"host@2.0.0":{}
            });
            if added {
                projects["feature"]["dependencies"] = json!({
                    "alpha":{"specifier":"1.0.0","version":"1.0.0(host@2.0.0)"},
                    "engine":{"specifier":"3.0.0","version":"3.0.0"}
                });
                records["alpha@1.0.0(host@2.0.0)"] = json!({"dependencies":{"host":"2.0.0"}});
                records["engine@3.0.0"] = json!({});
            }
            let mut doc = super::lock(projects, records).project().unwrap().clone();
            doc["packages"]["alpha@1.0.0"]["peerDependencies"] = json!({"host":"*"});
            if stable_host.starts_with("file:") {
                let host = &mut doc["packages"][format!("host@{stable_host}")];
                host["version"] = "1.0.0".into();
                host["resolution"]["tarball"] = stable_host.into();
            }
            if optional_engine {
                doc["packages"]["host@1.0.0"]["peerDependencies"] = json!({"engine":"^3"});
                doc["packages"]["host@1.0.0"]["peerDependenciesMeta"] =
                    json!({"engine":{"optional":true}});
            }
            parse(doc)
        };
        let adds = json!({"dependencies":{"alpha":"1.0.0","engine":"3.0.0"}});
        let out = converge(
            &make(false),
            &make(true),
            &[change("feature", &json!({}), &adds)],
            Default::default(),
        )
        .unwrap();
        let doc = out.project().unwrap();
        assert_eq!(
            doc["snapshots"][format!("alpha@{linked}")]["dependencies"]["host"],
            "link:packages/host"
        );
        let alpha = doc["importers"]["feature"]["dependencies"]["alpha"]["version"]
            .as_str()
            .unwrap();
        assert_eq!(
            doc["snapshots"][format!("alpha@{alpha}")]["dependencies"]["host"],
            expected
        );
    }
}

#[test]
fn a_scoped_provider_reuses_the_restricted_host_only_on_a_supported_node_release() {
    for (node, expected) in [("22.16.0", "1.0.0"), ("18.20.0", "2.0.0")] {
        let make = |host| {
            let (input, mut manifests) = branch(Guard::ExistingHost, host);
            let mut doc = input.project().unwrap().clone();
            doc["packages"]["host@1.0.0"]["engines"] = json!({"node":">=20"});
            manifests.get_mut(".").unwrap()["engines"] = json!({"node":">=20"});
            manifests.get_mut("feature").unwrap()["engines"] = json!({"node":node});
            (parse(doc), manifests)
        };
        let (target, before) = make(None);
        let (candidate, after) = make(Some("2.0.0"));
        let changes: Vec<_> = after
            .iter()
            .map(|(id, manifest)| change(id, &before[id], manifest))
            .collect();
        let converged = converge(&target, &candidate, &changes, Default::default()).unwrap();
        let graph = converged.project().unwrap();
        let suite = graph["importers"]["feature"]["dependencies"]["suite"]["version"]
            .as_str()
            .unwrap();
        let selected = &graph["snapshots"][format!("suite@{suite}")]["dependencies"];
        for name in ["alpha", "bravo"] {
            let child = selected[name].as_str().unwrap();
            assert_eq!(
                graph["snapshots"][format!("{name}@{child}")]["dependencies"]["host"],
                expected
            );
        }
        assert_eq!(
            graph["importers"]["guard"]["dependencies"]["host"]["version"],
            "2.0.0"
        );
    }
}

#[test]
fn a_directory_dependency_preserves_the_host_it_provides_to_its_children() {
    let (base, before) = branch(Guard::ExistingHost, None);
    let (installed, _) = branch(Guard::ExistingHost, Some("2.0.0"));
    let mut doc = installed.project().unwrap().clone();
    let reference = "file:vendor/suite(host@2.0.0)";
    let declaration = "file:../vendor/suite";
    doc["importers"]["feature"]["dependencies"]["suite"] =
        json!({"specifier":declaration,"version":reference});
    let packages = doc["packages"].as_object_mut().unwrap();
    packages.remove("suite@1.0.0");
    packages.insert("suite@file:vendor/suite".into(),json!({"resolution":{"type":"directory","directory":"vendor/suite"},"peerDependencies":{"host":"^2"}}));
    let snapshots = doc["snapshots"].as_object_mut().unwrap();
    let mut suite = snapshots.remove("suite@1.0.0(host@2.0.0)").unwrap();
    suite
        .as_object_mut()
        .unwrap()
        .remove("transitivePeerDependencies");
    suite["dependencies"]["host"] = "2.0.0".into();
    snapshots.insert(format!("suite@{reference}"), suite);
    let native = parse(doc);
    let after = json!({"dependencies":{"suite":declaration}});
    let output = converge(
        &base,
        &native,
        &[change("feature", &before["feature"], &after)],
        Default::default(),
    )
    .unwrap();
    // An alpha / bravo from stable is bound to host@1. Neither can satisfy
    // the directory's own host@^2 contract in the feature workspace.
    assert!(output.documents_equal(&native));
}

#[test]
fn a_new_sibling_peer_keeps_the_existing_importer_instance_of_the_same_release() {
    use locksmith::{MergeContext, MergeTarget, WorkspaceConfig, merge};
    let (base, mut before) = branch(Guard::ExistingHost, None);
    let (installed, mut manifests) = branch(Guard::ExistingHost, Some("2.0.0"));
    let peer = "1.0.0(host@2.0.0)";
    let add_outer = |lock: &Lockfile, mirror_host: Option<&str>| {
        let mut doc = lock.project().unwrap().clone();
        doc["packages"]["delta@1.0.0"] =
            json!({"resolution":{"integrity":"sha512-delta"},"peerDependencies":{"host":"*"}});
        doc["snapshots"]["delta@1.0.0(host@1.0.0)"] = json!({"dependencies":{"host":"1.0.0"}});
        doc["importers"]["stable"]["dependencies"]["delta"] =
            json!({"specifier":"1.0.0","version":"1.0.0(host@1.0.0)"});
        if let Some(host) = mirror_host {
            let pin = format!("1.0.0(host@{host})");
            doc["importers"]["mirror"]["dependencies"]["delta"] =
                json!({"specifier":"1.0.0","version":pin});
            doc["snapshots"][format!("delta@{pin}")] = json!({"dependencies":{"host":host}});
        }
        doc["importers"]["feature"]["dependencies"]["alpha"] =
            json!({"specifier":"1.0.0","version":peer});
        doc["snapshots"][format!("alpha@{peer}")] = json!({"dependencies":{"host":"2.0.0"}});
        if doc["packages"].get("suite@1.0.0").is_some() {
            let reader = format!("1.0.0(alpha@{peer})");
            doc["packages"]["reader@1.0.0"] = json!({"resolution":{"integrity":"sha512-reader"},"peerDependencies":{"alpha":"*"}});
            doc["snapshots"][format!("reader@{reader}")] = json!({"dependencies":{"alpha":peer}});
            doc["snapshots"][format!("suite@{peer}")]["dependencies"]["reader"] = reader.into();
        }
        parse(doc)
    };
    let target = add_outer(&base, None);
    let candidate = add_outer(&installed, Some("2.0.0"));
    let expected = add_outer(&installed, Some("1.0.0"));
    manifests.get_mut("mirror").unwrap()["dependencies"]["delta"] = "1.0.0".into();
    for m in [&mut before, &mut manifests] {
        m.get_mut("stable").unwrap()["dependencies"]["delta"] = "1.0.0".into();
        m.get_mut("feature").unwrap()["dependencies"]["alpha"] = "1.0.0".into();
    }
    let changes = ["feature", "mirror"].map(|id| change(id, &before[id], &manifests[id]));
    let cfg = WorkspaceConfig::default();
    let context = MergeContext {
        target: MergeTarget::Ours,
        manifests: &manifests,
        configurations: [&cfg; 3],
        configuration: &cfg,
        patches: &BTreeMap::new(),
        registry: None,
    };
    for out in [
        converge(&target, &candidate, &changes, Default::default()).unwrap(),
        merge(&target, &target, &candidate, Some(&context)).unwrap(),
    ] {
        out.validate(Default::default()).unwrap();
        assert!(out.documents_equal(&expected), "{}", out.project().unwrap());
    }
}

#[test]
fn a_read_package_install_must_witness_the_projected_importer_instance() {
    use locksmith::{ConvergeOptions, FileRoots, WorkspaceConfig, converge_in_with_read_package};
    let config = WorkspaceConfig::default();
    let suite = "suite@1.0.0(host@1.0.0)";
    let (old_suite, _) = branch(Guard::ExistingHost, Some("1.0.0"));
    for observed in [false, true] {
        let make = |feature| {
            let (lock, mut manifests) = branch(Guard::ExistingHost, feature);
            let mut doc = lock.project().unwrap().clone();
            doc["importers"]["stable"]["dependencies"]["charlie"] =
                json!({"specifier":"1.0.0","version":"1.0.0(host@1.0.0)"});
            manifests.get_mut("stable").unwrap()["dependencies"]["charlie"] = "1.0.0".into();
            doc["packages"]["charlie@1.0.0"] = json!({"resolution":{"integrity":"sha512-charlie"},"peerDependencies":{"host":"*"}});
            doc["snapshots"]["charlie@1.0.0(host@1.0.0)"] =
                json!({"dependencies":{"host":"1.0.0"}});
            if feature.is_some() {
                doc["importers"]["mirror"]["dependencies"]["charlie"] =
                    json!({"specifier":"1.0.0","version":"1.0.0(host@2.0.0)"});
                manifests.get_mut("mirror").unwrap()["dependencies"]["charlie"] = "1.0.0".into();
                doc["snapshots"]["charlie@1.0.0(host@2.0.0)"] =
                    json!({"dependencies":{"host":"2.0.0"}});
            }
            if !observed {
                return (parse(doc), manifests);
            }
            // The tools project keeps its baseline suite@0.5. The original
            // install can still witness the newer suite's host@1 assignment
            // after that instance drops out of the intermediate graph.
            doc["packages"]["suite@0.5.0"] = json!({"resolution":{"integrity":"sha512-old-suite"}});
            doc["snapshots"]["suite@0.5.0"] = json!({});
            doc["importers"]["pinned"] =
                json!({"dependencies":{"suite":{"specifier":"0.5.0","version":"0.5.0"}}});
            doc["importers"]["tools"] = json!({"dependencies":{"suite":{"specifier":"*","version":if feature.is_some(){"1.0.0(host@1.0.0)"}else{"0.5.0"}}}});
            manifests.insert("pinned".into(), json!({"dependencies":{"suite":"0.5.0"}}));
            manifests.insert("tools".into(), json!({"dependencies":{"suite":"*"}}));
            if feature.is_some() {
                doc["snapshots"][suite] = old_suite.project().unwrap()["snapshots"][suite].clone();
            }
            (parse(doc), manifests)
        };
        let (base, before) = make(None);
        let (native, after) = make(Some("2.0.0"));
        let changes = [
            change("feature", &before["feature"], &after["feature"]),
            change("mirror", &before["mirror"], &after["mirror"]),
        ];
        let resolve = |installed| {
            converge_in_with_read_package(
                FileRoots {
                    lockfile_dir: std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
                    home_dir: None,
                },
                &base,
                installed,
                &changes,
                ConvergeOptions {
                    configuration: Some(&config),
                    ..Default::default()
                },
            )
            .unwrap()
        };
        let out = resolve(&native);
        assert_eq!(
            out.project().unwrap()["importers"]["feature"]["dependencies"]["suite"]["version"],
            if observed {
                "1.0.0(host@1.0.0)"
            } else {
                "1.0.0(host@2.0.0)"
            }
        );
        assert_eq!(
            out.project().unwrap()["importers"]["mirror"]["dependencies"]["charlie"]["version"],
            "1.0.0(host@1.0.0)"
        );
        if observed {
            assert_eq!(
                out.project().unwrap()["importers"]["tools"]["dependencies"]["suite"]["version"],
                "0.5.0"
            );
        }
        config
            .verify_converged_publications(&out, &base, &native, None)
            .unwrap();
        assert!(resolve(&out).documents_equal(&out));
    }
}
