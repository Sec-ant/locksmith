//! Selection among complete witnessed alternatives, exercised through the public API.
use super::{change, parse};
use locksmith::{
    ConvergeOptions, ConvergeStrategy, Convergence, DecisionKind, Lockfile, ManifestChange,
};
use serde_json::{Value, json};

fn package(doc: &mut Value, key: &str, body: Value) {
    let release = key.split('(').next().unwrap();
    doc["packages"][release]["resolution"]["integrity"] = format!("sha512-{release}").into();
    doc["snapshots"][key] = body;
}

fn app(spec: &str) -> Value {
    json!({"dependencies":{"host":spec,"wrapper":"1.0.0"}})
}

fn widget_graph(chosen: Option<&str>) -> Value {
    let mut doc = json!({"lockfileVersion":"9.0","importers":{".":{}}});
    for (id, range, host) in [
        (
            "a",
            if chosen.is_some() { "^1.0.0" } else { "0.9.0" },
            chosen.unwrap_or("0.9.0"),
        ),
        ("b", "^1.0.0", "1.0.0"),
        ("c", "1.1.0", "1.1.0"),
    ] {
        let instance = format!("1.0.0(host@{host})");
        doc["importers"][id] = json!({"dependencies":{
            "host":{"specifier":range,"version":host},
            "wrapper":{"specifier":"1.0.0","version":instance}
        }});
        package(&mut doc, &format!("host@{host}"), json!({}));
        package(
            &mut doc,
            &format!("plugin@{instance}"),
            json!({"dependencies":{"host":host}}),
        );
        package(
            &mut doc,
            &format!("wrapper@{instance}"),
            json!({
                "dependencies":{"plugin":instance},
                "transitivePeerDependencies":["host"]
            }),
        );
    }
    doc["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"host":"*"});
    doc
}

fn stable<'a>(
    base: &'a Lockfile,
    installed: &'a Lockfile,
    edits: &'a [ManifestChange<'a>],
) -> Convergence<'a> {
    Convergence::new(
        base,
        installed,
        edits,
        ConvergeOptions {
            no_orphans: true,
            ..Default::default()
        },
    )
    .strategy(ConvergeStrategy::Stable)
}

fn target<'a>(lock: &'a Lockfile, id: &str, name: &str) -> &'a str {
    lock.project().unwrap()["importers"][id]["dependencies"][name]["version"]
        .as_str()
        .unwrap()
}

#[test]
fn equal_evidence_selects_one_host_and_its_complete_consumer_chain() {
    let before = app("0.9.0");
    let after = app("^1.0.0");
    let edits = [change("a", &before, &after)];
    let base = parse(widget_graph(None));
    let expected = parse(widget_graph(Some("1.1.0")));
    for chosen in ["1.0.0", "1.1.0"] {
        let installed = parse(widget_graph(Some(chosen)));
        let normal = Convergence::new(&base, &installed, &edits, Default::default())
            .plan()
            .unwrap();
        assert_eq!(target(&normal.lockfile, "a", "host"), chosen);
        let result = stable(&base, &installed, &edits).plan().unwrap();
        assert!(result.lockfile.documents_equal(&expected));
        for plan in [&normal, &result] {
            let choice = plan
                .report
                .groups
                .iter()
                .flat_map(|g| &g.decisions)
                .find(|d| d.kind == DecisionKind::Choice)
                .expect("the old release is excluded but two compatible hosts are witnessed");
            assert_eq!(choice.alternatives, ["host@1.0.0", "host@1.1.0"]);
        }
        let yaml = result.lockfile.to_yaml(Default::default()).unwrap();
        let next = stable(&base, &Lockfile::parse(&yaml).unwrap(), &edits)
            .resolve()
            .unwrap();
        assert_eq!(next.to_yaml(Default::default()).unwrap(), yaml);
        assert!(
            stable(&base, &installed, &edits)
                .keep_installed("a", "host")
                .resolve()
                .unwrap()
                .documents_equal(&installed)
        );
        assert!(
            stable(&base, &installed, &edits)
                .keep_installed("a", "wrapper")
                .resolve()
                .unwrap()
                .documents_equal(&installed)
        );
    }
}

#[test]
fn replacement_needs_a_witness_for_the_actual_consumer_and_its_children() {
    let before = app("0.9.0");
    let after = app("^1.0.0");
    let edits = [change("a", &before, &after)];
    for guard in ["range", "ordinary", "platform", "unwitnessed"] {
        let make = |chosen| {
            let mut doc = widget_graph(chosen);
            match guard {
                "range" => {
                    doc["packages"]["plugin@1.0.0"]["peerDependencies"]["host"] = "<1.1".into()
                }
                "ordinary" => {
                    for host in ["0.9.0", "1.0.0", "1.1.0"] {
                        let key = format!("plugin@1.0.0(host@{host})");
                        if let Some(record) = doc["snapshots"].get_mut(&key) {
                            let leaf = if host == "1.1.0" { "1.1.0" } else { "1.0.0" };
                            record["dependencies"]["leaf"] = leaf.into();
                            package(&mut doc, &format!("leaf@{leaf}"), json!({}));
                        }
                    }
                }
                "platform" => doc["packages"]["host@1.1.0"]["os"] = json!(["darwin"]),
                "unwitnessed" => {
                    doc["importers"]["c"]["dependencies"]
                        .as_object_mut()
                        .unwrap()
                        .remove("wrapper");
                    for name in ["wrapper", "plugin"] {
                        doc["snapshots"]
                            .as_object_mut()
                            .unwrap()
                            .remove(&format!("{name}@1.0.0(host@1.1.0)"));
                    }
                }
                _ => unreachable!(),
            }
            parse(doc)
        };
        let base = make(None);
        let installed = make(Some("1.0.0"));
        let result = stable(&base, &installed, &edits).plan().unwrap();
        assert_eq!(target(&result.lockfile, "a", "host"), "1.0.0", "{guard}");
        assert_eq!(
            target(&result.lockfile, "a", "wrapper"),
            "1.0.0(host@1.0.0)",
            "{guard}"
        );
    }
}

fn ordinary(spec: &str, selected: &str, witnesses: &[&str], with_child: bool) -> (Lockfile, Value) {
    let manifest = json!({"dependencies":{"runtime":spec}});
    let mut doc = json!({"lockfileVersion":"9.0","importers":{"app":{"dependencies":{
        "runtime":{"specifier":spec,"version":selected}
    }}}});
    for (i, version) in witnesses.iter().enumerate() {
        doc["importers"][format!("witness-{i}")]["dependencies"]["runtime"] =
            json!({"specifier":version,"version":version});
    }
    for version in witnesses.iter().copied().chain([selected]) {
        let mut body = json!({});
        if with_child {
            let child = if version == "1.9.0" { "2.0.0" } else { "1.0.0" };
            body = json!({"dependencies":{"engine":child}});
            package(&mut doc, &format!("engine@{child}"), json!({}));
        }
        let key = format!("runtime@{version}");
        package(&mut doc, &key, body);
        doc["time"][key] = format!("published-{version}").into();
    }
    (parse(doc), manifest)
}

#[test]
fn costs_compare_baseline_edges_then_new_live_instances_before_version_order() {
    for (witnesses, range, installed, expected, child) in [
        // The new release preserves the previous child; its extra snapshot costs less than moving that child.
        (&["1.9.0"][..], "^1", "1.0.0", "1.0.0", true),
        (&["1.0.0"][..], "^1", "1.9.0", "1.0.0", false),
        (&["1.9.0", "1.10.0"][..], "^1", "1.9.0", "1.10.0", false),
        (
            &["1.0.0", "2.0.0-rc.1"][..],
            "^1 || 2.0.0-rc.1",
            "2.0.0-rc.1",
            "1.0.0",
            false,
        ),
        (
            &["1.0.0+z", "1.0.0+a"][..],
            "^1",
            "1.0.0+z",
            "1.0.0+a",
            false,
        ),
    ] {
        let (base, before) = ordinary("0.9.0", "0.9.0", witnesses, child);
        let (candidate, after) = ordinary(range, installed, witnesses, child);
        let edits = [change("app", &before, &after)];
        let plan = stable(&base, &candidate, &edits).plan().unwrap();
        assert_eq!(
            target(&plan.lockfile, "app", "runtime"),
            expected,
            "{range}, {installed}, {witnesses:?}"
        );
        let doc = plan.lockfile.project().unwrap();
        assert_eq!(
            doc["time"][format!("runtime@{expected}")],
            format!("published-{expected}")
        );
        if child {
            assert_eq!(
                doc["snapshots"]["runtime@1.0.0"]["dependencies"]["engine"],
                "1.0.0"
            );
        }
        if installed != expected && !witnesses.contains(&installed) {
            assert!(doc["time"].get(format!("runtime@{installed}")).is_none());
            assert!(
                doc["snapshots"]
                    .get(format!("runtime@{installed}"))
                    .is_none()
            );
        }
        let repeated = stable(&base, &plan.lockfile, &edits).resolve().unwrap();
        assert!(repeated.documents_equal(&plan.lockfile));
    }
}

#[test]
fn two_providers_move_together_only_to_a_witnessed_peer_pair() {
    let make = |pins: Option<[&str; 2]>| {
        let mut doc = json!({"lockfileVersion":"9.0","importers":{}});
        let range = if pins.is_some() { "^1" } else { "0.9.0" };
        let app = json!({"dependencies":{"foo":range,"bar":range,"plugin":"1.0.0"}});
        for (id, [foo, bar]) in [
            ("app", pins.unwrap_or(["0.9.0"; 2])),
            ("one", ["1.0.0", "1.1.0"]),
            ("two", ["1.1.0", "1.0.0"]),
        ] {
            let instance = format!("1.0.0(bar@{bar})(foo@{foo})");
            for (name, version) in [("foo", foo), ("bar", bar)] {
                doc["importers"][id]["dependencies"][name] =
                    json!({"specifier": if id == "app" {range} else {version},"version":version});
                package(&mut doc, &format!("{name}@{version}"), json!({}));
            }
            doc["importers"][id]["dependencies"]["plugin"] =
                json!({"specifier":"1.0.0","version":instance});
            package(
                &mut doc,
                &format!("plugin@{instance}"),
                json!({"dependencies":{"foo":foo,"bar":bar}}),
            );
        }
        doc["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"foo":"*","bar":"*"});
        (parse(doc), app)
    };
    let (base, before) = make(None);
    for source in [["1.0.0", "1.1.0"], ["1.1.0", "1.0.0"]] {
        let (candidate, after) = make(Some(source));
        let plan = stable(&base, &candidate, &[change("app", &before, &after)])
            .plan()
            .unwrap();
        // 'bar' is the first edited alias, so it wins the version tie.
        assert_eq!(target(&plan.lockfile, "app", "bar"), "1.1.0");
        assert_eq!(target(&plan.lockfile, "app", "foo"), "1.0.0");
        assert_eq!(
            target(&plan.lockfile, "app", "plugin"),
            "1.0.0(bar@1.1.0)(foo@1.0.0)"
        );
        assert!(
            plan.lockfile
                .documents_equal(&make(Some(["1.0.0", "1.1.0"])).0)
        );
    }
}

#[test]
fn a_budget_exhausted_component_cannot_publish_a_partial_winner() {
    let make = |installed: bool| {
        let mut doc = json!({"lockfileVersion":"9.0","importers":{"app":{}}});
        let mut app = json!({});
        for i in 0..16 {
            let alias = format!("runtime-{i}");
            let target = if !installed {
                "0.9.0"
            } else if i % 2 == 0 {
                "1.0.0"
            } else {
                "1.1.0"
            };
            let instance = format!("runtime@{target}");
            let spec = if installed {
                "npm:runtime@^1"
            } else {
                "npm:runtime@0.9.0"
            };
            app["dependencies"][&alias] = spec.into();
            doc["importers"]["app"]["dependencies"][alias] =
                json!({"specifier":spec,"version":instance});
            package(&mut doc, &instance, json!({}));
        }
        (parse(doc), app)
    };
    let (baseline, before) = make(false);
    let (candidate, after) = make(true);
    let plan = stable(&baseline, &candidate, &[change("app", &before, &after)])
        .plan()
        .unwrap();
    assert!(plan.lockfile.documents_equal(&candidate));
    let limited: Vec<_> = plan
        .report
        .groups
        .iter()
        .flat_map(|g| &g.decisions)
        .filter(|d| d.limited)
        .collect();
    assert_eq!(limited.len(), 16);
    assert!(
        limited
            .iter()
            .all(|d| d.kind == DecisionKind::Unresolved && d.reason.contains("budget"))
    );
}

#[test]
fn a_local_provider_and_its_bound_optional_peer_do_not_follow_an_outer_move() {
    let make = |host: &str| {
        let spec = if host == "0.9.0" { host } else { "^1" };
        let app = json!({"dependencies":{"host":spec,"suite":"1.0.0"}});
        let mut doc = json!({"lockfileVersion":"9.0","importers":{
            "app":{"dependencies":{
                "host":{"specifier":spec,"version":host},
                "suite":{"specifier":"1.0.0","version":"1.0.0"}
            }},
            "other":{"dependencies":{"host":{"specifier":"1.1.0","version":"1.1.0"}}}
        }});
        for version in [host, "1.1.0", "2.0.0"] {
            package(&mut doc, &format!("host@{version}"), json!({}));
        }
        package(
            &mut doc,
            "suite@1.0.0",
            json!({"dependencies":{
                "host":"2.0.0","plugin":"1.0.0(host@2.0.0)"
            }}),
        );
        package(
            &mut doc,
            "plugin@1.0.0(host@2.0.0)",
            json!({"optionalDependencies":{"host":"2.0.0"}}),
        );
        doc["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"host":"*"});
        doc["packages"]["plugin@1.0.0"]["peerDependenciesMeta"] = json!({"host":{"optional":true}});
        (parse(doc), app)
    };
    let (base, before) = make("0.9.0");
    let (installed, after) = make("1.0.0");
    let edits = [change("app", &before, &after)];
    let result = stable(&base, &installed, &edits).resolve().unwrap();
    assert!(result.documents_equal(&make("1.1.0").0));
}

#[test]
fn a_new_root_provider_preserves_the_unedited_projects_previous_automatic_binding() {
    let mut base = widget_graph(Some("1.0.0"));
    base["importers"]["a"]["dependencies"]
        .as_object_mut()
        .unwrap()
        .remove("host");
    let mut installed = widget_graph(Some("1.1.0"));
    installed["importers"]["a"]["dependencies"]
        .as_object_mut()
        .unwrap()
        .remove("host");
    installed["importers"]["."]["dependencies"]["host"] =
        json!({"specifier":"^1","version":"1.1.0"});
    let before = json!({});
    let after = json!({"dependencies":{"host":"^1"}});
    let edits = [change(".", &before, &after)];
    let cfg = locksmith::WorkspaceConfig::default();
    let (base, installed) = (parse(base), parse(installed));
    let result = Convergence::new(
        &base,
        &installed,
        &edits,
        ConvergeOptions {
            configuration: Some(&cfg),
            no_orphans: true,
            ..Default::default()
        },
    )
    .strategy(ConvergeStrategy::Stable)
    .plan()
    .unwrap();
    assert_eq!(target(&result.lockfile, ".", "host"), "1.0.0");
    assert_eq!(
        target(&result.lockfile, "a", "wrapper"),
        "1.0.0(host@1.0.0)"
    );
    assert_eq!(
        target(&result.lockfile, "c", "wrapper"),
        "1.0.0(host@1.1.0)"
    );
}

#[test]
fn a_same_version_host_with_a_different_concrete_renderer_cannot_witness_a_replacement() {
    let make = |chosen, extra| {
        let mut doc = json!({"lockfileVersion":"9.0","importers":{".":{}}});
        let range = if chosen == "0.9.0" { chosen } else { "^1" };
        let app = json!({"dependencies":{"host":range, "renderer":"1.0.0"}});
        let mut sites = vec![
            ("a", chosen, "1.0.0"),
            ("b", "1.0.0", "1.0.0"),
            ("c", "1.1.0", "2.0.0"),
        ];
        if extra {
            sites.push(("d", "1.1.0", "1.0.0"));
        }
        for (id, release, renderer) in sites {
            let reference = format!("{release}(renderer@{renderer})");
            doc["importers"][id] = json!({"dependencies":{
                "host":{"specifier":if id=="a" {range} else {release},"version":reference},
                "renderer":{"specifier":renderer,"version":renderer}
            }});
            package(&mut doc, &format!("renderer@{renderer}"), json!({}));
            package(
                &mut doc,
                &format!("host@{reference}"),
                json!({"dependencies":{"renderer":renderer}}),
            );
            doc["packages"][format!("host@{release}")]["peerDependencies"] =
                json!({"renderer":"*"});
        }
        (parse(doc), app)
    };
    for (extra, selected) in [(false, "1.0.0"), (true, "1.1.0")] {
        let (base, before) = make("0.9.0", extra);
        let (installed, after) = make("1.0.0", extra);
        let plan = stable(&base, &installed, &[change("a", &before, &after)])
            .plan()
            .unwrap();
        assert_eq!(
            target(&plan.lockfile, "a", "host"),
            format!("{selected}(renderer@1.0.0)")
        );
        assert_eq!(target(&plan.lockfile, "c", "host"), "1.1.0(renderer@2.0.0)");
        assert!(
            !plan
                .report
                .groups
                .iter()
                .flat_map(|g| &g.decisions)
                .flat_map(|d| &d.alternatives)
                .any(|k| k == "host@1.1.0(renderer@2.0.0)")
        );
    }
}

#[test]
fn an_automatic_peer_of_a_peer_changes_only_its_provider_context() {
    let make = |chosen| {
        let mut doc = widget_graph(chosen);
        for version in ["0.9.0", "1.0.0", "1.1.0"] {
            let plugin = format!("1.0.0(host@{version})");
            if let Some(body) = doc["snapshots"]
                .as_object_mut()
                .unwrap()
                .remove(&format!("wrapper@{plugin}"))
            {
                doc["snapshots"][format!("wrapper@1.0.0(plugin@{plugin})")] =
                    json!({"dependencies":body["dependencies"]});
            }
            for id in ["a", "b", "c"] {
                let entry = &mut doc["importers"][id]["dependencies"]["wrapper"];
                if entry["version"] == plugin {
                    entry["version"] = format!("1.0.0(plugin@{plugin})").into();
                }
            }
        }
        doc["packages"]["wrapper@1.0.0"]["peerDependencies"] = json!({"plugin":"*"});
        parse(doc)
    };
    let (before, after) = (app("0.9.0"), app("^1.0.0"));
    let (base, installed) = (make(None), make(Some("1.0.0")));
    let result = stable(&base, &installed, &[change("a", &before, &after)])
        .resolve()
        .unwrap();
    assert!(result.documents_equal(&make(Some("1.1.0"))));
}

#[test]
fn opaque_or_stale_instances_and_different_artifacts_are_not_reusable() {
    let (before, after) = (app("0.9.0"), app("^1.0.0"));
    let edits = [change("a", &before, &after)];
    for guard in ["no-integrity", "stale", "repacked", "unverified-input"] {
        let make = |chosen| {
            let mut doc = widget_graph(chosen);
            match guard {
                "unverified-input" => {
                    doc["packages"]["host@1.0.0"]["resolution"] =
                        json!({"tarball":"https://example.test/native.tgz"});
                }
                "no-integrity" => {
                    doc["packages"]["host@1.1.0"]["resolution"] =
                        json!({"tarball":"https://example.test/host.tgz"})
                }
                "stale" => {
                    doc["snapshots"]["plugin@1.0.0(host@1.1.0)"]["dependencies"]["host"] =
                        "1.0.0".into()
                }
                "repacked" if chosen.is_some() => {
                    doc["packages"]["host@1.1.0"]["resolution"]["integrity"] =
                        "sha512-repacked".into()
                }
                _ => (),
            }
            parse(doc)
        };
        let (base, installed) = (make(None), make(Some("1.0.0")));
        let plan = stable(&base, &installed, &edits).plan().unwrap();
        assert_eq!(target(&plan.lockfile, "a", "host"), "1.0.0", "{guard}");
        assert!(
            plan.report
                .groups
                .iter()
                .flat_map(|g| &g.decisions)
                .all(|d| d.kind != DecisionKind::Choice),
            "{guard}"
        );
    }
}

#[test]
fn a_registry_alternative_cannot_move_an_independent_automatic_peer() {
    let make = |chosen| {
        let mut doc = json!({"lockfileVersion":"9.0","importers":{}});
        let spec = if chosen == "0.9.0" { chosen } else { "^1" };
        let app = json!({"dependencies":{"runtime":spec}});
        for (id, version) in [("app", chosen), ("next", "1.1.0")] {
            let host = if id == "app" { "1.0.0" } else { "2.0.0" };
            let pin = format!("{version}(host@{host})");
            doc["importers"][id]["dependencies"]["runtime"] =
                json!({"specifier": if id=="app" {spec} else {version}, "version":pin});
            package(
                &mut doc,
                &format!("runtime@{pin}"),
                json!({"dependencies":{"host":host}}),
            );
            doc["packages"][format!("runtime@{version}")]["peerDependencies"] = json!({"host":"*"});
            package(&mut doc, &format!("host@{host}"), json!({}));
        }
        (parse(doc), app)
    };
    let (base, before) = make("0.9.0");
    let (installed, after) = make("1.0.0");
    let result = stable(&base, &installed, &[change("app", &before, &after)])
        .resolve()
        .unwrap();
    assert!(result.documents_equal(&installed));
}

#[test]
fn a_matching_peer_name_can_also_be_an_ordinary_fallback() {
    let make = |chosen| {
        let mut doc = widget_graph(chosen);
        for id in ["a", "b", "c"] {
            let entries = doc["importers"][id]["dependencies"]
                .as_object_mut()
                .unwrap();
            let mut plugin = entries.remove("wrapper").unwrap();
            if id == "c" {
                plugin["version"] = "1.0.0".into();
            }
            entries.insert("plugin".into(), plugin);
        }
        doc["snapshots"]
            .as_object_mut()
            .unwrap()
            .retain(|k, _| !k.starts_with("wrapper@"));
        doc["packages"]
            .as_object_mut()
            .unwrap()
            .remove("wrapper@1.0.0");
        doc["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove("plugin@1.0.0(host@1.1.0)");
        package(
            &mut doc,
            "plugin@1.0.0",
            json!({"dependencies":{"host":"1.1.0"}}),
        );
        let spec = chosen.map_or("0.9.0", |_| "^1.0.0");
        (
            parse(doc),
            json!({"dependencies":{"host":spec,"plugin":"1.0.0"}}),
        )
    };
    let (base, before) = make(None);
    let (installed, after) = make(Some("1.0.0"));
    let result = stable(&base, &installed, &[change("a", &before, &after)])
        .resolve()
        .unwrap();
    assert_eq!(target(&result, "a", "host"), "1.0.0");
    assert_eq!(target(&result, "a", "plugin"), "1.0.0(host@1.0.0)");
    assert_eq!(target(&result, "c", "plugin"), "1.0.0");
}

#[test]
fn replacing_a_root_cannot_assign_two_versions_to_one_aliased_provider() {
    let make = |chosen| {
        let range = if chosen == "0.9.0" { chosen } else { "^1" };
        let mut doc = json!({"lockfileVersion":"9.0","importers":{
           "app":{"dependencies":{
             "alias":{"specifier":"npm:real@1.0.0","version":"real@1.0.0"},
             "runtime":{"specifier":range,"version":chosen}
           }},
           "other":{"dependencies":{
             "alias":{"specifier":"npm:real@1.0.0","version":"real@1.0.0"},
             "real":{"specifier":"1.1.0","version":"1.1.0"},
             "runtime":{"specifier":"1.1.0","version":"1.1.0(real@1.0.0)(real@1.1.0)"}
           }}
        }});
        package(&mut doc, "real@1.0.0", json!({}));
        package(&mut doc, "real@1.1.0", json!({}));
        package(&mut doc, &format!("runtime@{chosen}"), json!({}));
        package(
            &mut doc,
            "runtime@1.1.0(real@1.0.0)(real@1.1.0)",
            json!({"dependencies":{
                "alias":"real@1.0.0","real":"1.1.0"
            }}),
        );
        doc["packages"]["runtime@1.1.0"]["peerDependencies"] = json!({"alias":"*","real":"*"});
        (
            parse(doc),
            json!({"dependencies":{"alias":"npm:real@1.0.0","runtime":range}}),
        )
    };
    let (base, before) = make("0.9.0");
    let (installed, after) = make("1.0.0");
    let result = stable(&base, &installed, &[change("app", &before, &after)])
        .resolve()
        .unwrap();
    assert_eq!(target(&result, "app", "runtime"), "1.0.0");
    assert_eq!(target(&result, "app", "alias"), "real@1.0.0");
}

#[test]
fn opaque_lock_references_are_not_registry_candidates() {
    let remote = "github.com/org/dep/1234567";
    let spec = "git+https://github.com/org/dep.git#1234567";
    let base = parse(json!({"lockfileVersion":"9.0","importers":{".":{}}}));
    let installed = parse(
        json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{
        "dep":{"specifier":spec,"version":remote}
    }}},"packages":{remote:{"resolution":{"repo":"https://github.com/org/dep.git","type":"git","commit":"1234567"}}},
    "snapshots":{remote:{}}}),
    );
    let before = json!({});
    let after = json!({"dependencies":{"dep":spec}});
    let result = stable(&base, &installed, &[change(".", &before, &after)])
        .resolve()
        .unwrap();
    assert!(result.documents_equal(&installed));
}

#[test]
fn alternative_releases_may_retire_a_child_but_preserving_it_costs_less() {
    let (base, before) = ordinary("0.9.0", "0.9.0", &["1.0.0", "1.1.0"], true);
    let (candidate, after) = ordinary("^1", "1.1.0", &["1.0.0", "1.1.0"], true);
    let retire_child = |lock: Lockfile| {
        let mut doc = lock.project().unwrap().clone();
        doc["snapshots"]["runtime@1.1.0"] = json!({});
        parse(doc)
    };
    let (base, candidate) = (retire_child(base), retire_child(candidate));
    let result = stable(&base, &candidate, &[change("app", &before, &after)])
        .resolve()
        .unwrap();
    assert_eq!(target(&result, "app", "runtime"), "1.0.0");
}

#[test]
fn an_unbound_optional_peer_is_not_a_witness_under_a_visible_provider() {
    for transitive in [false, true] {
        for supplied in [false, true] {
            let make = |selected| {
                let mut doc = json!({"lockfileVersion":"9.0",
                    "settings":{"autoInstallPeers":false,"dedupePeers":true,"excludeLinksFromLockfile":false},
                    "importers":{".":{}}});
                let spec = if selected == "0.9.0" {
                    selected
                } else {
                    "^1.0.0"
                };
                let mut app = json!({"dependencies":{"addon":spec}});
                for (id, v) in [("a", selected), ("b", "1.0.0"), ("c", "1.1.0")] {
                    doc["importers"][id]["dependencies"]["addon"] = json!({
                        "specifier":if id=="a" {spec} else {v}, "version":v
                    });
                    package(&mut doc, &format!("addon@{v}"), json!({}));
                }
                if supplied {
                    app["dependencies"]["engine"] = "1.0.0".into();
                    doc["importers"]["a"]["dependencies"]["engine"] =
                        json!({"specifier":"1.0.0","version":"1.0.0"});
                    package(&mut doc, "engine@1.0.0", json!({}));
                }
                let reader = if transitive {
                    doc["snapshots"]["addon@1.1.0"] = json!({
                        "dependencies":{"reader":"1.0.0"},"transitivePeerDependencies":["engine"]
                    });
                    package(&mut doc, "reader@1.0.0", json!({}));
                    "reader@1.0.0"
                } else {
                    "addon@1.1.0"
                };
                doc["packages"][reader]["peerDependencies"] = json!({"engine":"*"});
                doc["packages"][reader]["peerDependenciesMeta"] =
                    json!({"engine":{"optional":true}});
                (parse(doc), app)
            };
            let (base, before) = make("0.9.0");
            let (installed, after) = make("1.0.0");
            let result = stable(&base, &installed, &[change("a", &before, &after)])
                .plan()
                .unwrap();
            assert_eq!(
                target(&result.lockfile, "a", "addon"),
                if supplied { "1.0.0" } else { "1.1.0" },
                "transitive={transitive}, supplied={supplied}"
            );
        }
    }
}

#[test]
fn a_new_workspace_can_select_a_consumer_before_its_provider() {
    let mut before = widget_graph(Some("1.0.0"));
    before["importers"].as_object_mut().unwrap().remove("a");
    let rename = |mut doc: Value| {
        for entry in doc["importers"].as_object_mut().unwrap().values_mut() {
            if let Some(deps) = entry.get_mut("dependencies").and_then(Value::as_object_mut) {
                let wrapper = deps.remove("wrapper").unwrap();
                deps.insert("adapter".into(), wrapper);
            }
        }
        for field in ["packages", "snapshots"] {
            let entries = doc[field].as_object_mut().unwrap();
            *entries = std::mem::take(entries)
                .into_iter()
                .map(|(key, body)| (key.replace("wrapper@", "adapter@"), body))
                .collect();
        }
        parse(doc)
    };
    let after = json!({"dependencies":{"host":"^1.0.0","adapter":"1.0.0"}});
    let edits = [ManifestChange {
        importer: "a",
        before: None,
        after: Some(&after),
    }];
    let base = rename(before);
    let candidate = rename(widget_graph(Some("1.0.0")));
    let result = stable(&base, &candidate, &edits).resolve().unwrap();
    assert!(result.documents_equal(&rename(widget_graph(Some("1.1.0")))));
}

#[test]
fn two_independent_bindings_in_one_unedited_project_are_one_impact() {
    let make = |requested: Option<&str>, fixed_change: bool| {
        let mut doc = json!({"lockfileVersion":"9.0","importers":{".":{}}});
        let mut manifest = json!({});
        for (host, plugin, site) in [("host-a", "plugin-a", "y"), ("host-b", "plugin-b", "z")] {
            if let Some(v) = requested {
                manifest["dependencies"][host] = "^1".into();
                doc["importers"]["."]["dependencies"][host] = json!({"specifier":"^1","version":v});
            }
            for (id, version) in [
                ("x", requested.unwrap_or("1.1.0")),
                (site, requested.unwrap_or("1.0.0")),
                ("high", "1.1.0"),
                ("low", "1.0.0"),
            ] {
                let reference = format!("1.0.0({host}@{version})");
                if matches!(id, "high" | "low") {
                    doc["importers"][id]["dependencies"][host] =
                        json!({"specifier":version,"version":version});
                }
                doc["importers"][id]["dependencies"][plugin] =
                    json!({"specifier":"1.0.0","version":reference});
                package(&mut doc, &format!("{host}@{version}"), json!({}));
                package(
                    &mut doc,
                    &format!("{plugin}@{reference}"),
                    json!({"dependencies":{host:version}}),
                );
                doc["packages"][format!("{plugin}@1.0.0")]["peerDependencies"] = json!({host:"*"});
            }
        }
        if fixed_change {
            // A second mandatory peer binds in y and z regardless of the choice
            // of hosts. Their fixed changes must not be charged a second time.
            let engine = if requested.is_some() {
                "2.0.0"
            } else {
                "1.0.0"
            };
            manifest["dependencies"]["engine"] = engine.into();
            doc["importers"]["."]["dependencies"]["engine"] =
                json!({"specifier":engine,"version":engine});
            package(&mut doc, &format!("engine@{engine}"), json!({}));
            let consumer = format!("1.0.0(engine@{engine})");
            for id in ["y", "z"] {
                doc["importers"][id]["dependencies"]["tool"] =
                    json!({"specifier":"1.0.0","version":consumer});
            }
            package(
                &mut doc,
                &format!("tool@{consumer}"),
                json!({"dependencies":{"engine":engine}}),
            );
            doc["packages"]["tool@1.0.0"]["peerDependencies"] = json!({"engine":"*"});
        }
        (parse(doc), manifest)
    };
    for fixed in [false, true] {
        let (base, before) = make(None, fixed);
        for selected in ["1.0.0", "1.1.0"] {
            let (candidate, after) = make(Some(selected), fixed);
            let result = stable(&base, &candidate, &[change(".", &before, &after)])
                .plan()
                .unwrap();
            let expected = if fixed { "1.1.0" } else { "1.0.0" };
            assert!(
                result
                    .lockfile
                    .documents_equal(&make(Some(expected), fixed).0),
                "{fixed}, {selected}: {:#?}",
                result.report
            );
        }
    }
}

#[test]
fn a_v13_forwarder_and_its_sole_previous_provider_can_retire_together() {
    let make = |installed| {
        let v = if installed { "1.0.0" } else { "0.9.0" };
        let spec = if installed { "^1" } else { v };
        let host = if installed {
            json!({"specifier":spec,"version":v})
        } else {
            json!(v)
        };
        let wrapper = |version| {
            json!({"peerDependencies":{"host":{"version":version,"below":true}},
            "dependencies":{"plugin":{"version":"1.0.0","with":{"host":version}}}})
        };
        let plugin = |version| json!({"peerDependencies":{"host":{"version":version}}});
        let doc = json!({
            "lockfileVersion":"13.0",
            "projects":{
                ".":{},
                "app":{"dependencies":{"host":host,"wrapper":"1.0.0"}},
                "other":{"dependencies":{"host":"1.1.0","wrapper":"1.0.0"}}
            },
            "packages":{
                format!("host@{v}"):{"integrity":format!("sha512-host-{v}")},
                "host@1.1.0":{"integrity":"sha512-new"},
                "wrapper@1.0.0":{"integrity":"sha512-wrapper",
                    "snapshots":[wrapper(v),wrapper("1.1.0")]},
                "plugin@1.0.0":{"integrity":"sha512-plugin",
                    "peerDependencies":{"host":"*"},
                    "snapshots":[plugin(v),plugin("1.1.0")]}
            }
        });
        (parse(doc), app(spec))
    };
    let (base, before) = make(false);
    let (candidate, after) = make(true);
    let edits = [change("app", &before, &after)];
    let plan = stable(&base, &candidate, &edits).plan().unwrap();
    assert_eq!(target(&plan.lockfile, "app", "host"), "1.1.0");
    assert_eq!(
        target(&plan.lockfile, "app", "wrapper"),
        target(&plan.lockfile, "other", "wrapper")
    );
    let output = plan.lockfile.to_yaml(Default::default()).unwrap();
    let parsed = Lockfile::parse(&output).unwrap();
    assert!(plan.lockfile.documents_equal(&parsed));
    assert!(
        parsed.project().unwrap()["packages"]
            .get("host@1.0.0")
            .is_none()
    );
    assert!(
        stable(&base, &parsed, &edits)
            .resolve()
            .unwrap()
            .documents_equal(&parsed)
    );
}

#[test]
fn historical_v13_orphan_bindings_do_not_constrain_a_live_range() {
    let make = |selected| {
        let range = if selected == "0.9.0" { selected } else { "^1" };
        let doc = json!({
            "lockfileVersion":"13.0",
            "projects":{
                ".":{},
                "app":{"dependencies":{"host":{"specifier":range,"version":selected}}},
                "witness":{"dependencies":{"host":"1.1.0"}}
            },
            "packages":{
                format!("host@{selected}"):{"integrity":format!("sha512-{selected}")},
                "host@1.1.0":{"integrity":"sha512-fixed"},
                "old@1.0.0":{"integrity":"sha512-old"},
                "wrapper@1.0.0":{"integrity":"sha512-wrapper","dependencies":{"plugin":"1.0.0"},
                    "peerDependencies":{"old":{"version":"1.0.0","below":true}}},
                "plugin@1.0.0":{"integrity":"sha512-plugin",
                    "peerDependencies":{"old":{"specifier":"*","version":"1.0.0"}}}
            }
        });
        (parse(doc), json!({"dependencies":{"host":range}}))
    };
    let (base, before) = make("0.9.0");
    let (installed, after) = make("1.0.0");
    let edits = [change("app", &before, &after)];
    let selected = Convergence::new(&base, &installed, &edits, Default::default())
        .strategy(ConvergeStrategy::Stable)
        .resolve()
        .unwrap();
    assert_eq!(target(&selected, "app", "host"), "1.1.0");
    let parsed = Lockfile::parse(&selected.to_yaml(Default::default()).unwrap()).unwrap();
    assert!(selected.documents_equal(&parsed));
    assert_eq!(
        parsed.project().unwrap()["snapshots"]["plugin@1.0.0(old@1.0.0)"]["dependencies"]["old"],
        "1.0.0"
    );
}

#[test]
fn stable_does_not_extend_another_projects_peer_violation_to_the_edited_project() {
    let make = |selected: &str| {
        let spec = if selected == "0.9.0" {
            selected
        } else {
            "^1.0.0"
        };
        let manifest = json!({"dependencies":{"host":spec,"plugin":"1.0.0"}});
        let mut doc = json!({"lockfileVersion":"9.0","importers":{".":{}}});
        for (id, version) in [("a", selected), ("b", "1.1.0"), ("c", "1.0.0")] {
            let pin = format!("1.0.0(host@{version})");
            doc["importers"][id]["dependencies"] = json!({
                "host":{"specifier":if id=="a" {spec} else {version},"version":version},
                "plugin":{"specifier":"1.0.0","version":pin}
            });
            package(&mut doc, &format!("host@{version}"), json!({}));
            package(
                &mut doc,
                &format!("plugin@{pin}"),
                json!({"dependencies":{"host":version}}),
            );
        }
        doc["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"host":"0.9.0 || 1.0.0"});
        (parse(doc), manifest)
    };
    let (base, before) = make("0.9.0");
    for policy in [
        json!({}),
        json!({"allowAny":["host"]}),
        json!({"allowedVersions":{"plugin@1>host":"1.1.0"}}),
    ] {
        let config = locksmith::WorkspaceConfig::from_pnpm_version(
            &json!({"peerDependencyRules":policy}),
            &"12.30.1".parse().unwrap(),
        )
        .unwrap();
        let options = ConvergeOptions {
            configuration: Some(&config),
            no_orphans: true,
            ..Default::default()
        };
        let expected = if policy == json!({}) {
            "1.0.0"
        } else {
            "1.1.0"
        };
        for installed in ["1.1.0", "1.0.0"] {
            let (candidate, after) = make(installed);
            let edits = [change("a", &before, &after)];
            let request = || Convergence::new(&base, &candidate, &edits, options);
            assert_eq!(
                target(&request().plan().unwrap().lockfile, "a", "host"),
                installed
            );
            let plan = request().strategy(ConvergeStrategy::Stable).plan().unwrap();
            assert_eq!(
                target(&plan.lockfile, "a", "host"),
                expected,
                "{installed} {policy}"
            );
            let report = locksmith::inspect(&plan.lockfile, &config.peer_rules, None).unwrap();
            if policy == json!({}) {
                assert_eq!(report.peers[0].reachable_workspaces, ["b"]);
            } else {
                assert!(
                    locksmith::inspect_peers(&plan.lockfile, &config.peer_rules, None).is_empty()
                );
            }
            assert!(plan.lockfile.documents_equal(&make(expected).0));
        }
    }
}

#[test]
fn the_corresponding_path_can_retain_an_old_issue_without_adding_a_new_one() {
    let make = |selected| {
        let mut doc = widget_graph(selected);
        doc["packages"]["plugin@1.0.0"]["peerDependencies"] =
            json!({"host":"0.9.0 || 1.0.0","legacy":"^2"});
        // Both aliases load the same requester. The old warning belongs to
        // its path and the host upgrade need not add another violation.
        for (key, snapshot) in doc["snapshots"].as_object_mut().unwrap() {
            if let Some(pin) = key.strip_prefix("wrapper@") {
                snapshot["dependencies"]["compat"] = format!("plugin@{pin}").into();
            }
        }
        parse(doc)
    };
    let (base, installed) = (make(None), make(Some("1.1.0")));
    let (before, after) = (app("0.9.0"), app("^1.0.0"));
    let edits = [change("a", &before, &after)];
    let plan = stable(&base, &installed, &edits).plan().unwrap();
    assert!(plan.lockfile.documents_equal(&make(Some("1.0.0"))));
    let inspection = locksmith::inspect(&plan.lockfile, &Default::default(), None).unwrap();
    let owners = |peer| {
        inspection
            .peers
            .iter()
            .filter(|g| g.requirement.peer == peer)
            .flat_map(|g| &g.reachable_workspaces)
            .map(String::as_str)
            .collect::<std::collections::BTreeSet<_>>()
    };
    assert_eq!(owners("host"), ["c"].into());
    assert_eq!(owners("legacy"), ["a", "b", "c"].into());
    assert!(
        plan.report
            .groups
            .iter()
            .flat_map(|g| &g.decisions)
            .any(|d| d.kind == DecisionKind::Choice && d.reason.contains("peer"))
    );
}

#[test]
fn a_preserved_orphan_subtree_keeps_its_provider_without_pinning_a_live_range() {
    // Giving the higher release only to the orphan also checks that a
    // preserved record is not free to introduce on a new workspace path.
    for (forwarded, live) in [("1.0.0", "1.1.0"), ("1.1.0", "1.0.0")] {
        let make = |edited| {
            let range = if edited { "^1" } else { "0.9.0" };
            let selected = if edited { forwarded } else { "0.9.0" };
            let mut doc = json!({
                "lockfileVersion":"13.0",
                "projects":{
                    ".":{},
                    "app":{"dependencies":{"host":{"specifier":range,"version":selected}}},
                    "witness":{"dependencies":{"host":live}}
                },
                "packages":{
                    "wrapper@1.0.0":{"integrity":"sha512-wrapper","dependencies":{"plugin":"1.0.0"},
                        "peerDependencies":{"host":{"version":forwarded,"below":true}}},
                    "plugin@1.0.0":{"integrity":"sha512-plugin",
                        "peerDependencies":{"host":{"specifier":"*","version":forwarded}}}
                }
            });
            for release in [selected, live, forwarded] {
                doc["packages"][format!("host@{release}")] =
                    json!({"integrity":format!("sha512-{release}")});
            }
            (parse(doc), json!({"dependencies":{"host":range}}))
        };
        let (base, before) = make(false);
        let (installed, after) = make(true);
        let edits = [change("app", &before, &after)];
        for no_orphans in [false, true] {
            let options = ConvergeOptions {
                no_orphans,
                ..Default::default()
            };
            let request = |source| {
                Convergence::new(&base, source, &edits, options).strategy(ConvergeStrategy::Stable)
            };
            let plan = request(&installed).plan().unwrap();
            assert_eq!(
                target(&plan.lockfile, "app", "host"),
                live,
                "no_orphans={no_orphans}"
            );
            assert!(
                plan.report
                    .groups
                    .iter()
                    .flat_map(|g| &g.decisions)
                    .any(|decision| decision.kind == DecisionKind::Choice && !decision.limited)
            );
            let yaml = plan.lockfile.to_yaml(Default::default()).unwrap();
            let parsed = Lockfile::parse(&yaml).unwrap();
            assert!(parsed.documents_equal(&plan.lockfile));
            let doc = parsed.project().unwrap();
            for release in [
                "wrapper@1.0.0",
                "plugin@1.0.0",
                &format!("host@{forwarded}"),
            ] {
                assert_eq!(
                    doc["packages"].get(release).is_some(),
                    !no_orphans,
                    "{release}"
                );
            }
            assert!(request(&parsed).resolve().unwrap().documents_equal(&parsed));
        }
    }
}

#[test]
fn a_retained_forwarder_can_need_an_instance_outside_its_ordinary_subtree() {
    // The orphan bridge forwards widget(engine 1), but its ordinary child
    // reads widget(engine 2). Only app can keep the former instance alive.
    let make = |version: &str| {
        let range = if version == "0.9.0" { version } else { "^1" };
        let app = json!({"dependencies":{"widget":range,"engine":"1.0.0"}});
        let mut doc = json!({
            "lockfileVersion":"13.0",
            "settings":{"dedupePeers":true},
            "projects":{
                ".":{},
                "app":{"dependencies":{"widget":{"specifier":range,"version":version},"engine":"1.0.0"}},
                "witness":{"dependencies":{"widget":"1.1.0","engine":"1.0.0"}},
                "other":{"dependencies":{"widget":"1.0.0","engine":"2.0.0"}}
            },
            "packages":{
                "engine@1.0.0":{"integrity":"sha512-one"},
                "engine@2.0.0":{"integrity":"sha512-two"},
                "bridge@1.0.0":{"integrity":"sha512-bridge","dependencies":{"reader":"1.0.0"},
                    "peerDependencies":{"widget":{"version":"1.0.0","below":true,"with":{"engine":"1.0.0"}}}},
                "reader@1.0.0":{"integrity":"sha512-reader",
                    "peerDependencies":{"widget":{"specifier":"1.0.0","version":"1.0.0","with":{"engine":"2.0.0"}}}},
                "widget@1.0.0":{"integrity":"sha512-widget","peerDependencies":{"engine":"*"},
                    "snapshots":[
                        {"peerDependencies":{"engine":{"version":"1.0.0"}}},
                        {"peerDependencies":{"engine":{"version":"2.0.0"}}}
                    ]},
                "widget@1.1.0":{"integrity":"sha512-new",
                    "peerDependencies":{"engine":{"specifier":"*","version":"1.0.0"}}}
            }
        });
        if version == "0.9.0" {
            doc["packages"]["widget@0.9.0"] = json!({"integrity":"sha512-old",
                "peerDependencies":{"engine":{"specifier":"*","version":"1.0.0"}}});
        }
        (parse(doc), app)
    };
    let (base, before) = make("0.9.0");
    for (no_orphans, current, expected) in [
        (false, "1.0.0", "1.0.0"),
        (true, "1.0.0", "1.1.0"),
        // With no live path in the input, the forwarded instance is itself
        // a preserved orphan and does not require app to start loading it.
        (false, "1.1.0", "1.1.0"),
    ] {
        let (installed, after) = make(current);
        let edits = [change("app", &before, &after)];
        let result = Convergence::new(
            &base,
            &installed,
            &edits,
            ConvergeOptions {
                no_orphans,
                ..Default::default()
            },
        )
        .strategy(ConvergeStrategy::Stable)
        .resolve()
        .unwrap();
        assert_eq!(
            target(&result, "app", "widget"),
            format!("{expected}(engine@1.0.0)")
        );
        let parsed = Lockfile::parse(&result.to_yaml(Default::default()).unwrap()).unwrap();
        assert!(parsed.documents_equal(&result));
        assert_eq!(
            parsed.project().unwrap()["packages"]
                .get("bridge@1.0.0")
                .is_some(),
            !no_orphans
        );
    }
}
