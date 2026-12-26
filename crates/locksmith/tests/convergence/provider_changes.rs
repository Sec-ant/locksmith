mod catalog_adapter;
use super::{change, lock, parse};
use locksmith::{LockfileError, converge};
use serde_json::json;

mod auto_peers;
mod coupled_bindings;
mod cyclic_scope;
mod forwarded_peers;
mod hashed_cycle_reader;
mod migration_siblings;
mod outer_renderer;
mod platform;
mod projected_reader;
mod recorded_cycle;
mod sibling_providers;

#[test]
fn a_raised_peer_minimum_keeps_only_the_required_provider_upgrade() {
    for (nested, inherited) in [(false, false), (true, false), (true, true)] {
        let project = if inherited { "app" } else { "." };
        let root = if nested { "renderer" } else { "react-dom" };
        let manifest = |version: &str| {
            let mut deps = json!({root:version,"other":"^1.0.0"});
            if !inherited {
                deps["react"] = "^18.0.0".into();
            }
            json!({"dependencies": deps})
        };
        let make = |version: &str, range: &str, other: &str| {
            let reference = format!("{version}(react@{version})");
            let mut doc = lock(
                json!({".":{"dependencies":{
                    "react":{"specifier":"^18.0.0","version":version},
                    root:{"specifier":version,"version":reference},
                    "other":{"specifier":"^1.0.0","version":other}
                }}}),
                json!({
                    format!("react@{version}"): {},
                    format!("react-dom@{reference}"): {"dependencies":{"react":version}},
                    format!("other@{other}"): {}
                }),
            )
            .project()
            .unwrap()
            .clone();
            if inherited {
                let consumer = doc["importers"]["."]["dependencies"]
                    .as_object_mut()
                    .unwrap();
                let react = consumer.remove("react").unwrap();
                doc["importers"]["app"] = doc["importers"]["."].take();
                doc["importers"]["."] = json!({"dependencies":{"react":react}});
            }
            doc["packages"][format!("react-dom@{version}")]["peerDependencies"] =
                json!({"react":range});
            if nested {
                doc["packages"][format!("renderer@{version}")] =
                    json!({"resolution":{"integrity":"sha512-renderer"}});
                doc["snapshots"][format!("renderer@{reference}")] = json!({"dependencies":{"react-dom":reference},"transitivePeerDependencies":["react"]});
            }
            parse(doc)
        };
        let before = manifest("18.2.0");
        let after = manifest("18.3.1");
        let baseline = make("18.2.0", "^18.2.0", "1.0.0");
        let changes = [change(project, &before, &after)];
        for (range, allowed, expected) in [
            ("^18.3.1", false, "18.3.1"),
            ("^18.2.0", false, "18.2.0"),
            ("^18.3.1", true, "18.2.0"),
        ] {
            let installed = make("18.3.1", range, "1.1.0");
            let config = locksmith::WorkspaceConfig::from_pnpm_version(
                &json!({
                    "peerDependencyRules":{"allowAny":if allowed {vec!["react"]} else {vec![]}}
                }),
                &"12.30.1".parse().unwrap(),
            )
            .unwrap();
            let options = locksmith::ConvergeOptions {
                configuration: Some(&config),
                ..Default::default()
            };
            let result = converge(&baseline, &installed, &changes, options).unwrap();
            let output = result.project().unwrap();
            assert_eq!(
                output["importers"]["."]["dependencies"]["react"]["version"], expected,
                "{root} {range}"
            );
            assert_eq!(
                output["importers"][project]["dependencies"]["other"]["version"],
                "1.0.0"
            );
            let consumer = format!("react-dom@18.3.1(react@{expected})");
            assert_eq!(
                output["snapshots"][consumer]["dependencies"]["react"],
                expected
            );
            let repeated = converge(&baseline, &result, &changes, options).unwrap();
            assert_eq!(repeated.project().unwrap(), output);
        }
    }
}

#[test]
fn convergence_minimizes_provider_changes_across_two_consumers() {
    let versions = ["1.0.0", "2.0.0"];
    let assignments = versions.map(|a| versions.map(|b| [a, b])).concat();
    let apps = ["a", "b"];
    let manifest = |range: &str| json!({"dependencies":{"host":range, "widget":"1.0.0"}});
    let make = |ranges: [&str; 2], pins: [&str; 2]| {
        let mut importers = json!({});
        let mut snapshots = json!({});
        let mut packages = json!({"widget@1.0.0":{
            "resolution":{"integrity":"sha512-widget"}, "peerDependencies":{"host":"*"}
        }});
        for ((app, range), host) in apps.into_iter().zip(ranges).zip(pins) {
            let widget = format!("1.0.0(host@{host})");
            importers[app] = json!({"dependencies":{
                "host":{"specifier":range,"version":host}, "widget":{"specifier":"1.0.0","version":widget}
            }});
            packages[format!("host@{host}")] =
                json!({"resolution":{"integrity":format!("sha512-host-{host}")}});
            snapshots[format!("host@{host}")] = json!({});
            snapshots[format!("widget@{widget}")] = json!({"dependencies":{"host":host}});
        }
        parse(
            json!({"lockfileVersion":"9.0","importers":importers,"packages":packages,"snapshots":snapshots}),
        )
    };
    let before = manifest("*");
    for &original in &assignments {
        let base = make(["*"; 2], original);
        for a in ["*", versions[0], versions[1]] {
            for b in ["*", versions[0], versions[1]] {
                let ranges = [a, b];
                let allowed: Vec<_> = assignments
                    .iter()
                    .copied()
                    .filter(|pins| {
                        ranges
                            .iter()
                            .zip(pins)
                            .all(|(&range, &pin)| range == "*" || range == pin)
                    })
                    .collect();
                let edits = |pins: &[&str; 2]| {
                    pins.iter()
                        .zip(original)
                        .filter(|(new, old)| **new != *old)
                        .count()
                };
                let minimum = allowed.iter().map(edits).min().unwrap();
                let after = ranges.map(manifest);
                let changes = [
                    change("a", &before, &after[0]),
                    change("b", &before, &after[1]),
                ];
                for &installed in &allowed {
                    let donor = make(ranges, installed);
                    let result = converge(&base, &donor, &changes, Default::default()).unwrap();
                    let doc = result.project().unwrap();
                    let selected = apps.map(|app| {
                        let deps = &doc["importers"][app]["dependencies"];
                        let host = deps["host"]["version"].as_str().unwrap();
                        let widget = deps["widget"]["version"].as_str().unwrap();
                        assert_eq!(widget, format!("1.0.0(host@{host})"));
                        assert_eq!(
                            doc["snapshots"][format!("widget@{widget}")]["dependencies"]["host"],
                            host
                        );
                        host
                    });
                    assert!(allowed.contains(&selected));
                    assert_eq!(
                        edits(&selected),
                        minimum,
                        "{original:?} {ranges:?} {installed:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn adding_a_consumer_preserves_unaffected_peer_bindings_below_a_shared_release() {
    let parent = json!({"dependencies":{"parent":{"specifier":"1.0.0","version":"1.0.0"}}});
    let make = |installed: bool| {
        let mut snapshots = json!({
            "parent@1.0.0":{"dependencies":{"adapter":"1.0.0"}},
            "adapter@1.0.0":{}
        });
        if installed {
            snapshots["parent@1.0.0"]["dependencies"]["adapter"] = "1.0.0(extra@1.0.0)".into();
            snapshots["adapter@1.0.0(extra@1.0.0)"] =
                json!({"optionalDependencies":{"extra":"1.0.0"}});
            snapshots["extra@1.0.0"] = json!({});
        }
        let added = if installed { parent.clone() } else { json!({}) };
        let mut doc = lock(json!({"stable":parent,"added":added}), snapshots)
            .project()
            .unwrap()
            .clone();
        doc["packages"]["adapter@1.0.0"]["peerDependencies"] = json!({"extra":"^1"});
        doc["packages"]["adapter@1.0.0"]["peerDependenciesMeta"] =
            json!({"extra":{"optional":true}});
        parse(doc)
    };
    let result = converge(
        &make(false),
        &make(true),
        &[change(
            "added",
            &json!({}),
            &json!({"dependencies":{"parent":"1.0.0"}}),
        )],
        locksmith::ConvergeOptions::default(),
    )
    .unwrap();
    result
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    let doc = result.project().unwrap();
    assert_eq!(doc["importers"]["added"], parent);
    assert_eq!(
        doc["snapshots"]["parent@1.0.0"]["dependencies"]["adapter"],
        "1.0.0"
    );
}

#[test]
fn a_new_consumer_keeps_the_shared_tools_compatible_reader_and_its_server_feature() {
    let tools = json!({"dependencies":{"tools":{"specifier":"1.0.0","version":"1.0.0"}}});
    let make = |installed: bool| {
        let engine = if installed { "1.0.0" } else { "2.0.0" };
        let reader = format!("1.0.0(engine@{engine})");
        let server = if installed {
            "1.0.0(feature@1.0.0)"
        } else {
            "1.0.0"
        };
        let added = if installed { tools.clone() } else { json!({}) };
        let mut graph = lock(
            json!({"stable":tools,"added":added}),
            json!({
                "tools@1.0.0":{"dependencies":{"reader":reader,"server":server}},
                (format!("reader@{reader}")):{"optionalDependencies":{"engine":engine}},
                (format!("engine@{engine}")):{},
                (format!("server@{server}")):{}
            }),
        )
        .project()
        .unwrap()
        .clone();
        graph["packages"]["reader@1.0.0"]["peerDependencies"] = json!({"engine":"^1"});
        graph["packages"]["reader@1.0.0"]["peerDependenciesMeta"] =
            json!({"engine":{"optional":true}});
        graph["packages"]["server@1.0.0"]["peerDependencies"] = json!({"feature":"^1"});
        graph["packages"]["server@1.0.0"]["peerDependenciesMeta"] =
            json!({"feature":{"optional":true}});
        if installed {
            graph["packages"]["feature@1.0.0"] =
                json!({"resolution":{"integrity":"sha512-feature"}});
            graph["snapshots"]["feature@1.0.0"] = json!({});
            graph["snapshots"][format!("server@{server}")]["optionalDependencies"] =
                json!({"feature":"1.0.0"});
        }
        parse(graph)
    };
    let (baseline, installed) = (make(false), make(true));
    let before = json!({});
    let after = json!({"dependencies":{"tools":"1.0.0"}});
    let changes = [change("added", &before, &after)];
    let output = converge(&baseline, &installed, &changes, Default::default()).unwrap();
    output.validate(Default::default()).unwrap();
    let project = output.project().unwrap();
    for id in ["stable", "added"] {
        assert_eq!(project["importers"][id], tools);
    }
    let children = &project["snapshots"]["tools@1.0.0"]["dependencies"];
    for (name, peer) in [("reader", "engine"), ("server", "feature")] {
        let selected = children[name].as_str().unwrap();
        assert_eq!(
            project["snapshots"][format!("{name}@{selected}")]["optionalDependencies"][peer],
            "1.0.0"
        );
    }
    assert!(
        converge(&baseline, &output, &changes, Default::default())
            .unwrap()
            .documents_equal(&output)
    );
}

#[test]
fn each_importer_changes_only_the_peer_it_provides() {
    let adapter = |host: &str, extra: bool| {
        format!(
            "1.0.0{}(host@{host})",
            if extra { "(extra@3.0.0)" } else { "" }
        )
    };
    let pin =
        |specifier: &str, version: &str| json!({ "specifier": specifier, "version": version });
    let make = |installed: bool| {
        let old = adapter("1.0.0", installed);
        let new = adapter(if installed { "2.0.0" } else { "1.0.0" }, installed);
        let importers = json!({
            "stable": {"dependencies": {
                "edited": pin("workspace:*", "link:../edited"),
                "host": pin("1.0.0","1.0.0"),
                "adapter": pin("1.0.0",&old)
            }},
            "edited": {"dependencies": {
                "host": if installed {pin("2.0.0","2.0.0")} else {pin("1.0.0","1.0.0")},
                "adapter": pin("1.0.0",&new)
            }}
        });
        let mut snapshots = json!({"host@1.0.0":{}});
        if installed {
            snapshots["host@2.0.0"] = json!({});
            snapshots["extra@3.0.0"] = json!({});
        }
        for (key, host) in [
            (old, "1.0.0"),
            (new, if installed { "2.0.0" } else { "1.0.0" }),
        ] {
            let mut record = json!({"dependencies":{"host":host}});
            if installed {
                record["optionalDependencies"] = json!({"extra":"3.0.0"});
            }
            snapshots[format!("adapter@{key}")] = record;
        }
        let lock = lock(importers, snapshots);
        let mut doc = lock.project().unwrap().clone();
        doc["packages"]["adapter@1.0.0"]["peerDependencies"] = json!({"host":"*", "extra":"^3"});
        doc["packages"]["adapter@1.0.0"]["peerDependenciesMeta"] =
            json!({"extra":{"optional":true}});
        parse(doc)
    };
    let base = make(false);
    let updated = make(true);
    let before = json!({"name":"edited","dependencies":{"host":"1.0.0","adapter":"1.0.0"}});
    let after = json!({"name":"edited","dependencies":{"host":"2.0.0","adapter":"1.0.0"}});
    let out = converge(
        &base,
        &updated,
        &[change("edited", &before, &after)],
        Default::default(),
    )
    .unwrap();
    out.validate(locksmith::ValidateOptions::default()).unwrap();
    let doc = out.project().unwrap();
    assert_eq!(
        doc["importers"]["stable"],
        base.project().unwrap()["importers"]["stable"]
    );
    assert_eq!(
        doc["importers"]["edited"]["dependencies"]["adapter"]["version"],
        adapter("2.0.0", false)
    );
    assert_eq!(
        doc["snapshots"][format!("adapter@{}", adapter("2.0.0", false))],
        json!({"dependencies":{"host":"2.0.0"}})
    );
    assert!(doc["packages"].get("extra@3.0.0").is_none());
}

#[test]
fn shared_release_retains_its_locked_child_with_a_transitive_peer() {
    let dependency = json!({"helper":{"specifier":"1.0.0","version":"1.0.0(patch_hash=abc)"}});
    let make = |walker: &str, installed: bool| {
        let input = lock(
            json!({
                "stable":{"dependencies":dependency},
                "edited":if installed { json!({"dependencies":dependency}) } else {json!({})}
            }),
            json!({
                "helper@1.0.0(patch_hash=abc)":{"dependencies":{"walker":walker}},
                format!("walker@{walker}"):{"dependencies":{"debug":"1.0.0"},"transitivePeerDependencies":["color"]},
                "debug@1.0.0":{}
            }),
        );
        let mut doc = input.project().unwrap().clone();
        doc["patchedDependencies"] = json!({"helper@1.0.0":{"hash":"abc","path":"helper.patch"}});
        parse(doc)
    };
    let base = make("1.2.0", false);
    let installed = make("1.1.0", true);
    let result = converge(
        &base,
        &installed,
        &[change(
            "edited",
            &json!({}),
            &json!({"dependencies":{"helper":"1.0.0"}}),
        )],
        Default::default(),
    )
    .unwrap();
    result
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    assert_eq!(
        result.project().unwrap()["snapshots"],
        base.project().unwrap()["snapshots"]
    );
    assert_eq!(
        result.project().unwrap()["importers"]["edited"],
        json!({"dependencies":dependency})
    );
}

#[test]
fn adding_or_removing_a_root_provider_respects_workspace_inheritance() {
    let member = |version: &str| {
        json!({"dependencies":{
            "adapter":{"specifier":"1.0.0","version":version}
        }})
    };
    let make = |has_host: bool, inherits: bool| {
        let host = json!({"host":{"specifier":"2.0.0","version":"2.0.0"}});
        let bound = "1.0.0(host@2.0.0)";
        let mut snapshots = json!({"adapter@1.0.0":{}});
        if has_host {
            snapshots["host@2.0.0"] = json!({});
        }
        if has_host && inherits {
            snapshots = json!({
                "host@2.0.0":{},
                format!("adapter@{bound}"):{"optionalDependencies":{"host":"2.0.0"}}
            });
        }
        let input = lock(
            json!({
                ".":if has_host { json!({"dependencies":host}) } else { json!({}) },
                "app":member(if has_host && inherits { bound } else { "1.0.0" })
            }),
            snapshots,
        );
        let mut doc = input.project().unwrap().clone();
        doc["packages"]["adapter@1.0.0"]["peerDependencies"] = json!({"host":"^2"});
        doc["packages"]["adapter@1.0.0"]["peerDependenciesMeta"] =
            json!({"host":{"optional":true}});
        parse(doc)
    };
    let empty = json!({});
    let root = json!({"dependencies":{"host":"2.0.0"}});
    for inherits in [true, false] {
        let mut config = locksmith::WorkspaceConfig::default();
        config.resolution.workspace_root_peers = inherits;
        for (before, after, add) in [(&empty, &root, true), (&root, &empty, false)] {
            let installed = make(add, inherits);
            let result = converge(
                &make(!add, inherits),
                &installed,
                &[change(".", before, after)],
                locksmith::ConvergeOptions {
                    baseline_configuration: None,
                    configuration: Some(&config),
                    ..Default::default()
                },
            )
            .unwrap();
            assert_eq!(result.project(), installed.project());
        }
    }
}

#[test]
fn peer_provider_change_updates_transitive_peer_instances() {
    let make = |version: &str| {
        let plugin = format!("plugin@1.0.0(foo@{version})");
        let wrapper = format!("wrapper@1.0.0(foo@{version})");
        let l = lock(
            json!({"app":{"dependencies":{"foo":{"specifier":version,"version":version},"wrapper":{"specifier":"1.0.0","version":format!("1.0.0(foo@{version})")}}}}),
            json!({format!("foo@{version}"):{},plugin:{"dependencies":{"foo":version}},wrapper:{"dependencies":{"plugin":format!("1.0.0(foo@{version})")}}}),
        );
        let mut p = l.project().unwrap().clone();
        p["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"foo":"*"});
        parse(p)
    };
    let before = json!({"dependencies":{"foo":"1.0.0","wrapper":"1.0.0"}});
    let after = json!({"dependencies":{"foo":"2.0.0","wrapper":"1.0.0"}});
    let output = converge(
        &make("1.0.0"),
        &make("2.0.0"),
        &[change("app", &before, &after)],
        locksmith::ConvergeOptions::default(),
    )
    .unwrap();
    assert_eq!(
        output.project().unwrap()["importers"]["app"]["dependencies"]["wrapper"]["version"],
        "1.0.0(foo@2.0.0)"
    );
    assert!(
        output.project().unwrap()["snapshots"]
            .get("foo@1.0.0")
            .is_none()
    );
}

#[test]
fn auto_installed_peers_and_npm_alias_ranges_are_checked() {
    let before = json!({});
    let after =
        json!({"peerDependencies":{"foo":"^2"},"dependencies":{"alias":"npm:@scope/real@^3"}});
    let base = lock(json!({"app":{}}), json!({}));
    let donor = lock(
        json!({"app":{"dependencies":{"foo":{"specifier":"^2","version":"2.1.0"},"alias":{"specifier":"npm:@scope/real@^3","version":"@scope/real@3.2.0"}}}}),
        json!({"foo@2.1.0":{},"@scope/real@3.2.0":{}}),
    );
    assert_eq!(
        converge(
            &base,
            &donor,
            &[change("app", &before, &after)],
            locksmith::ConvergeOptions::default()
        )
        .unwrap()
        .project(),
        donor.project()
    );
    let mut bad = donor.project().unwrap().clone();
    bad["importers"]["app"]["dependencies"]["alias"]["version"] = json!("@scope/real@4.0.0");
    assert!(matches!(
        converge(
            &base,
            &parse(bad),
            &[change("app", &before, &after)],
            locksmith::ConvergeOptions::default()
        ),
        Err(LockfileError::ManifestMismatch { .. })
    ));
}

#[test]
fn unchanged_local_manifest_provides_auto_peer_context() {
    let make = |version: &str| {
        lock(
            json!({
                "app":{"dependencies":{"lib":{"specifier":"workspace:*","version":"link:../lib"},"foo":{"specifier":version,"version":version}}},
                "lib":{"dependencies":{"foo":{"specifier":"*","version":version}}},
                "consumer":{"dependencies":{"app":{"specifier":"workspace:*","version":"link:../app"},"foo":{"specifier":"*","version":version}}}
            }),
            json!({format!("foo@{version}"):{}}),
        )
    };
    let before = json!({"dependencies":{"lib":"workspace:*","foo":"1.0.0"}});
    let after = json!({"dependencies":{"lib":"workspace:*","foo":"2.0.0"}});
    let library = json!({"name":"lib","peerDependencies":{"foo":"*"}});
    let consumer = json!({"dependencies":{"app":"workspace:*"},"peerDependencies":{"foo":"*"}});
    let base = make("1.0.0");
    let candidate = make("2.0.0");
    assert!(
        matches!(converge(&base,&candidate,&[change("app",&before,&after)], locksmith::ConvergeOptions::default()),Err(LockfileError::ManifestMismatch{importer,..}) if importer=="lib")
    );
    let output = converge(
        &base,
        &candidate,
        &[
            change("app", &before, &after),
            change("lib", &library, &library),
            change("consumer", &consumer, &consumer),
        ],
        locksmith::ConvergeOptions::default(),
    )
    .unwrap();
    assert_eq!(
        output.project().unwrap()["importers"]["lib"]["dependencies"]["foo"]["version"],
        "2.0.0"
    );
    assert_eq!(
        output.project().unwrap()["importers"]["consumer"],
        base.project().unwrap()["importers"]["consumer"]
    );
}

#[test]
fn a_new_publish_directory_connects_an_unchanged_consumer_to_its_peer_provider() {
    let make = |version: &str, published: bool| {
        let mut importers = json!({
            "apps/app":{"dependencies":{
                "bridge":{"specifier":"workspace:*","version":"link:../bridge"},
                "foo":{"specifier":version,"version":version}
            }},
            "apps/bridge":{"dependencies":{
                "lib":{"specifier":"workspace:*","version":"link:../../packages/lib/dist"}
            }},
            "packages/lib":{"dependencies":{"foo":{"specifier":"*","version":version}}}
        });
        if published {
            importers["packages/lib"]["publishDirectory"] = json!("dist");
        }
        lock(importers, json!({format!("foo@{version}"): {}}))
    };
    let before = json!({"dependencies":{"bridge":"workspace:*","foo":"1.0.0"}});
    let after = json!({"dependencies":{"bridge":"workspace:*","foo":"2.0.0"}});
    let bridge = json!({"dependencies":{"lib":"workspace:*"}});
    let library_before = json!({"peerDependencies":{"foo":"*"}});
    let library_after =
        json!({"peerDependencies":{"foo":"*"},"publishConfig":{"directory":"dist"}});
    let base = make("1.0.0", false);
    let candidate = make("2.0.0", true);
    let result = converge(
        &base,
        &candidate,
        &[
            change("apps/app", &before, &after),
            change("apps/bridge", &bridge, &bridge),
            change("packages/lib", &library_before, &library_after),
        ],
        Default::default(),
    )
    .unwrap();
    assert_eq!(
        result.project().unwrap()["importers"]["packages/lib"]["dependencies"]["foo"]["version"],
        "2.0.0"
    );
    assert_eq!(
        result.project().unwrap()["importers"]["apps/bridge"],
        base.project().unwrap()["importers"]["apps/bridge"]
    );
}

#[test]
fn unrelated_peer_consumer_and_linked_members_keep_their_pins() {
    let make = |updated: bool| {
        let version = if updated { "2.0.0" } else { "1.0.0" };
        lock(
            json!({
                "app":{"dependencies":{"foo":{"specifier":version,"version":version}}},
                "other":{"dependencies":{"foo":{"specifier":"*","version":version}}},
                "linked":{"dependencies":{"static":{"specifier":"workspace:*","version":"link:../static"}}},
                "static":{}
            }),
            json!({format!("foo@{version}"): {}}),
        )
    };
    let base = make(false);
    let installed = make(true);
    let before = json!({"dependencies":{"foo":"1.0.0"}});
    let after = json!({"dependencies":{"foo":"2.0.0"}});
    let other = json!({"peerDependencies":{"foo":"*"}});
    let result = converge(
        &base,
        &installed,
        &[
            change("app", &before, &after),
            change("other", &other, &other),
        ],
        Default::default(),
    )
    .unwrap();
    let output = result.project().unwrap();
    for id in ["other", "linked", "static"] {
        assert_eq!(
            output["importers"][id],
            base.project().unwrap()["importers"][id]
        );
    }
    assert_eq!(
        output["importers"]["app"],
        installed.project().unwrap()["importers"]["app"]
    );
}

#[test]
fn an_affected_consumer_cannot_adopt_an_unchanged_manifest_specifier_drift() {
    let make = |specifier: &str| {
        lock(
            json!({
                "app":{"dependencies":{"lib":{"specifier":specifier,"version":"link:../lib"}}},
                "lib":{}
            }),
            json!({}),
        )
    };
    let before = json!({"version":"1.0.0"});
    let after = json!({"version":"2.0.0"});
    let error = converge(
        &make("workspace:*"),
        &make("workspace:^"),
        &[change("lib", &before, &after)],
        Default::default(),
    )
    .unwrap_err();
    assert!(
        matches!(error, LockfileError::ManifestMismatch{importer,message,..}
        if importer=="app" && message.contains("affected dependency lib changed without a manifest change"))
    );
}

#[test]
fn an_adopted_dependency_uses_the_retained_root_peer_scope() {
    // The selected edit replaces a package alias with its canonical name.
    // The unrelated root install introduced an optional peer; keep the
    // baseline root and the witness for the package without that peer.
    let make = |installed: bool| {
        let mut importers = json!({".":{},"app":{}});
        let mut snapshots = json!({});
        if installed {
            importers["."]["dependencies"] =
                json!({"host":{"specifier":"2.0.0","version":"2.0.0"}});
            importers["app"]["dependencies"] =
                json!({"widget":{"specifier":"1.0.0","version":"1.0.0(host@2.0.0)"}});
            snapshots["widget@1.0.0(host@2.0.0)"] =
                json!({"optionalDependencies":{"host":"2.0.0"}});
            snapshots["host@2.0.0"] = json!({});
        } else {
            importers["app"]["dependencies"] =
                json!({"legacy":{"specifier":"npm:widget@1.0.0","version":"widget@1.0.0"}});
            snapshots["widget@1.0.0"] = json!({});
        }
        let mut doc = lock(importers, snapshots).project().unwrap().clone();
        doc["packages"]["widget@1.0.0"]["peerDependencies"] = json!({"host":"*"});
        doc["packages"]["widget@1.0.0"]["peerDependenciesMeta"] = json!({"host":{"optional":true}});
        parse(doc)
    };
    let before = json!({"dependencies":{"legacy":"npm:widget@1.0.0"}});
    let after = json!({"dependencies":{"widget":"1.0.0"}});
    let result = converge(
        &make(false),
        &make(true),
        &[change("app", &before, &after)],
        Default::default(),
    )
    .unwrap();
    let output = result.project().unwrap();
    assert_eq!(output["importers"]["."], json!({}));
    assert_eq!(
        output["importers"]["app"]["dependencies"],
        json!({"widget":{"specifier":"1.0.0","version":"1.0.0"}})
    );
    assert_eq!(output["snapshots"], json!({"widget@1.0.0":{}}));
    result
        .validate(locksmith::ValidateOptions {
            no_orphans: true,
            ..Default::default()
        })
        .unwrap();
}

#[test]
fn a_changed_local_provider_rebinds_its_sibling_and_keeps_the_siblings_other_dependencies() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};
    use md5::{Digest, Md5};
    let make = |provider: &str, leaf: &str| {
        let ext = json!({"host@1":{"dependencies":{"renderer":provider}}});
        let cfg = WorkspaceConfig::from_pnpm(&json!({"packageExtensions":ext})).unwrap();
        let plugin = format!("1.0.0(renderer@{provider})");
        let data = lock(
            json!({".":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"}}}}),
            json!({"host@1.0.0":{"dependencies":{"renderer":provider,"plugin":plugin}},
                format!("plugin@{plugin}"):{"dependencies":{"renderer":provider,"leaf":leaf}},
                format!("renderer@{provider}"): {}, format!("leaf@{leaf}"): {}}),
        );
        let mut doc = data.project().unwrap().clone();
        doc["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"renderer":"^1"});
        doc["packageExtensionsChecksum"] = format!("{:x}", Md5::digest(ext.to_string())).into();
        (cfg, parse(doc))
    };
    let (old, base) = make("1.0.0", "1.0.0");
    let (new, fresh) = make("1.1.0", "1.2.0");
    let (_, expected) = make("1.1.0", "1.0.0");
    let opts = ConvergeOptions {
        baseline_configuration: Some(&old),
        configuration: Some(&new),
        ..Default::default()
    };
    let result = converge(&base, &fresh, &[], opts).unwrap();
    assert_eq!(result.project(), expected.project());
    assert_eq!(
        converge(&base, &result, &[], opts)
            .unwrap()
            .to_yaml(locksmith::FormatOptions::default())
            .unwrap(),
        result.to_yaml(locksmith::FormatOptions::default()).unwrap()
    );
}

fn shared_peer_installs() -> (
    locksmith::Lockfile,
    locksmith::Lockfile,
    locksmith::Lockfile,
    locksmith::WorkspaceConfig,
) {
    use locksmith::WorkspaceConfig;
    use md5::{Digest, Md5};

    let rules = json!({"adapter@1":{"dependencies":{"bridge":"1.0.0"}}});
    let after = WorkspaceConfig::from_pnpm(&json!({"packageExtensions":rules})).unwrap();
    let make = |installed: bool, leaf: &str, palette: &str| {
        let mut roots = json!({});
        let mut states = json!({});
        for (app, host) in [
            ("a", if installed { "1.1.0" } else { "1.0.0" }),
            ("b", "2.0.0"),
        ] {
            let contextual = format!("1.0.0(host@{host})");
            let adapter = if installed {
                contextual.as_str()
            } else {
                "1.0.0"
            };
            roots[app] = json!({"dependencies":{
                "parent":{"specifier":"1.0.0","version":contextual},
                "host":{"specifier":"*","version":host},
                "stable":{"specifier":"^1","version":leaf},
                "utility":{"specifier":"1.0.0","version":"1.0.0"}
            }});
            states[format!("parent@{contextual}")] = json!({"dependencies":{"adapter":adapter,"plugin":contextual},"transitivePeerDependencies":["host"]});
            states[format!("plugin@{contextual}")] = json!({"dependencies":{"host":host}});
            states[format!("host@{host}")] = json!({});
            states[format!("adapter@{adapter}")] = if installed {
                states[format!("bridge@{contextual}")] = json!({"dependencies":{"host":host}});
                json!({"dependencies":{"bridge":contextual},"transitivePeerDependencies":["host"]})
            } else {
                json!({})
            };
        }
        states["utility@1.0.0"] = json!({"dependencies":{"child":leaf}});
        for n in ["child", "stable"] {
            states[format!("{n}@{leaf}")] = json!({});
        }
        let reporter = format!("1.0.0(palette@{palette})");
        roots["tools"] =
            json!({"dependencies":{"reporter":{"specifier":"1.0.0","version":reporter}}});
        states[format!("reporter@{reporter}")] =
            json!({"dependencies":{"palette":palette,"utility":"1.0.0"}});
        states[format!("palette@{palette}")] = json!({});
        states[format!("stable@{leaf}")] = json!({"dependencies":{"nested":leaf}});
        states[format!("nested@{leaf}")] = json!({});
        let mut doc = lock(roots, states).project().unwrap().clone();
        doc["packages"]["reporter@1.0.0"]["peerDependencies"] = json!({"palette":"^1"});
        doc["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"host":"*"});
        if installed {
            doc["packageExtensionsChecksum"] =
                format!("{:x}", Md5::digest(rules.to_string())).into();
            doc["packages"]["bridge@1.0.0"]["peerDependencies"] = json!({"host":"*"});
        }
        parse(doc)
    };
    let base = make(false, "1.0.0", "1.0.0");
    let installed = make(true, "1.1.0", "1.1.0");
    (base, installed, make(true, "1.0.0", "1.0.0"), after)
}

#[test]
fn a_shared_peer_context_can_keep_the_installed_assignment_and_restore_independent_pins() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};
    let (base, installed, expected, after) = shared_peer_installs();
    let before = WorkspaceConfig::default();
    let options = ConvergeOptions {
        baseline_configuration: Some(&before),
        configuration: Some(&after),
        ..Default::default()
    };
    let result = converge(&base, &installed, &[], options).unwrap();
    assert_eq!(result.project(), expected.project());
    assert_eq!(
        converge(&base, &result, &[], options)
            .unwrap()
            .to_yaml(locksmith::FormatOptions::default())
            .unwrap(),
        result.to_yaml(locksmith::FormatOptions::default()).unwrap()
    );

    let mut invalid = installed.project().unwrap().clone();
    invalid["snapshots"]["adapter@1.0.0(host@2.0.0)"] =
        json!({"transitivePeerDependencies":["host"]});
    assert!(converge(&base, &parse(invalid), &[], options).is_err());
}

#[test]
fn a_package_extension_preserves_the_installed_reporter_when_its_artifact_changed() {
    use locksmith::{ConvergeOptions, Lockfile, WorkspaceConfig};
    let (base, installed, _, after) = shared_peer_installs();
    // Like a coverage plugin and test runner, one shared peer key can
    // refer to two concrete instances with different transitive providers.
    let with_coverage = |lock: &Lockfile, integrity: &str| {
        let mut doc = lock.project().unwrap().clone();
        let deps = &mut doc["importers"]["tools"]["dependencies"];
        let reporter = deps["reporter"]["version"].clone();
        deps["coverage"] = json!({"specifier":"1.0.0","version":"1.0.0(reporter@1.0.0)"});
        doc["packages"]["reporter@1.0.0"]["resolution"]["integrity"] = integrity.into();
        doc["packages"]["coverage@1.0.0"] = json!({"resolution":{"integrity":"sha512-coverage"},
            "peerDependencies":{"reporter":"1.0.0"}});
        doc["snapshots"]["coverage@1.0.0(reporter@1.0.0)"] =
            json!({"dependencies":{"reporter":reporter}});
        parse(doc)
    };
    let base = with_coverage(&base, "sha512-old");
    let installed = with_coverage(&installed, "sha512-new");
    let before = WorkspaceConfig::default();
    let options = ConvergeOptions {
        baseline_configuration: Some(&before),
        configuration: Some(&after),
        ..Default::default()
    };
    let result = converge(&base, &installed, &[], options).unwrap();
    let doc = result.project().unwrap();
    let native = installed.project().unwrap();
    assert_eq!(
        doc["importers"]["a"]["dependencies"]["stable"]["version"],
        base.project().unwrap()["importers"]["a"]["dependencies"]["stable"]["version"]
    );
    assert_eq!(
        doc["packages"]["reporter@1.0.0"],
        native["packages"]["reporter@1.0.0"]
    );
    let provider = &native["importers"]["tools"]["dependencies"]["reporter"]["version"];
    assert_eq!(
        &doc["importers"]["tools"]["dependencies"]["reporter"]["version"],
        provider
    );
    assert_eq!(
        &doc["snapshots"]["coverage@1.0.0(reporter@1.0.0)"]["dependencies"]["reporter"],
        provider
    );
    assert!(
        converge(&base, &result, &[], options)
            .unwrap()
            .documents_equal(&result)
    );
}

#[test]
fn restoring_a_deleted_dependency_keeps_the_installed_subtree() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};
    let (baseline, candidate, _, after) = shared_peer_installs();
    for (selector, rule, expected) in [
        ("nested@^1>restored", "-", "1.1.0"),
        ("nested@^2>restored", "-", "1.0.0"),
        ("nested@^1>restored", "1.0.0", "1.0.0"),
    ] {
        let overrides = json!({selector:rule});
        let before = WorkspaceConfig::from_pnpm(&json!({"overrides":overrides})).unwrap();
        let mut base = baseline.project().unwrap().clone();
        base["overrides"] = overrides;
        let mut installed = candidate.project().unwrap().clone();
        installed["snapshots"]["nested@1.1.0"]["dependencies"] = json!({"restored":"1.0.0"});
        installed["snapshots"]["restored@1.0.0"] = json!({});
        installed["packages"]["restored@1.0.0"] =
            json!({"resolution":{"integrity":"sha512-restored"}});
        let result = converge(
            &parse(base),
            &parse(installed),
            &[],
            ConvergeOptions {
                baseline_configuration: Some(&before),
                configuration: Some(&after),
                ..Default::default()
            },
        )
        .unwrap();
        let doc = result.project().unwrap();
        assert_eq!(
            doc["importers"]["a"]["dependencies"]["stable"]["version"], expected,
            "{selector}: {rule}"
        );
        assert_eq!(
            doc["snapshots"][format!("stable@{expected}")]["dependencies"]["nested"],
            expected
        );
        if expected == "1.1.0" {
            assert_eq!(
                doc["snapshots"]["nested@1.1.0"]["dependencies"]["restored"],
                "1.0.0"
            );
        }
    }
}

const FLAT_PLUGIN: &str = "plugin@1.0.0(runner@1.0.0)";

fn flat_peer_workspace(host: &str, group: &str) -> serde_json::Value {
    let runner = format!("1.0.0(host@{host})");
    let pin = |range: &str, version: &str| json!({"specifier":range, "version":version});
    let mut doc = lock(
        json!({
            "edited":{"dependencies":{
                "host":pin(host,host), "runner":pin("1.0.0",&runner),
                "plugin":pin("1.0.0","1.0.0(runner@1.0.0)")
            }},
            "retained":{"dependencies":{"plugin":pin("1.0.0","1.0.0(runner@1.0.0)")}}
        }),
        json!({
            FLAT_PLUGIN:{"dependencies":{"leaf":"1.0.0"}},
            format!("runner@{runner}"):{"dependencies":{"host":host}},
            format!("host@{host}"):{},"leaf@1.0.0":{}
        }),
    )
    .project()
    .unwrap()
    .clone();
    doc["snapshots"][FLAT_PLUGIN][group]["runner"] = runner.into();
    doc["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"runner":"^1"});
    if group == "optionalDependencies" {
        doc["packages"]["plugin@1.0.0"]["peerDependenciesMeta"] =
            json!({"runner":{"optional":true}});
    }
    doc["packages"]["runner@1.0.0"]["peerDependencies"] = json!({"host":"*"});
    doc
}

fn upgrade_flat_peer(
    group: &str,
    changed_artifacts: &[&str],
    refresh_leaf: bool,
) -> Result<locksmith::Lockfile, LockfileError> {
    let baseline = flat_peer_workspace("1.0.0", group);
    let mut installed = flat_peer_workspace("2.0.0", group);
    for package in changed_artifacts {
        installed["packages"][format!("{package}@1.0.0")]["resolution"]["integrity"] =
            "sha512-replaced".into();
    }
    if refresh_leaf {
        installed["snapshots"][FLAT_PLUGIN]["dependencies"]["leaf"] = "2.0.0".into();
        installed["snapshots"]["leaf@2.0.0"] = json!({});
        installed["packages"]["leaf@2.0.0"] = json!({"resolution":{"integrity":"sha512-new"}});
    }
    upgrade_host(baseline, installed)
}

fn upgrade_host(
    baseline: serde_json::Value,
    installed: serde_json::Value,
) -> Result<locksmith::Lockfile, LockfileError> {
    let manifest =
        |host: &str| json!({"dependencies":{"host":host, "runner":"1.0.0","plugin":"1.0.0"}});
    converge(
        &parse(baseline),
        &parse(installed),
        &[change("edited", &manifest("1.0.0"), &manifest("2.0.0"))],
        Default::default(),
    )
}

#[test]
fn shared_flat_peer_rebinds_only_when_the_consumer_and_provider_keep_their_artifacts() {
    for group in ["dependencies", "optionalDependencies"] {
        for replaced in [&[][..], &["plugin"], &["runner"], &["plugin", "runner"]] {
            for refresh_leaf in [false, true] {
                let result = upgrade_flat_peer(group, replaced, refresh_leaf);
                if !replaced.is_empty() {
                    assert!(
                        matches!(result, Err(LockfileError::Conflicts(_))),
                        "group={group}, replaced={replaced:?}, fresh leaf={refresh_leaf}: {result:?}"
                    );
                    continue;
                }
                let output = result.unwrap();
                output.validate(Default::default()).unwrap();
                let doc = output.project().unwrap();
                // The selected peer has the fresh host while the ordinary
                // child keeps its baseline pin. Compare complete records so
                // a duplicate or moved dependency group cannot pass.
                let expected = flat_peer_workspace("2.0.0", group);
                assert_eq!(doc["importers"], expected["importers"]);
                for (key, record) in expected["snapshots"].as_object().unwrap() {
                    assert_eq!(&doc["snapshots"][key], record, "snapshot {key}");
                }
                for (key, record) in expected["packages"].as_object().unwrap() {
                    assert_eq!(&doc["packages"][key], record, "package {key}");
                }
            }
        }
    }
}

#[test]
fn a_separate_provider_instance_cannot_witness_the_shared_snapshot() {
    let baseline = flat_peer_workspace("1.0.0", "dependencies");
    let mut installed = flat_peer_workspace("2.0.0", "dependencies");
    let separate = "1.0.0(runner@1.0.0(host@2.0.0))";
    installed["importers"]["edited"]["dependencies"]["plugin"]["version"] = separate.into();
    installed["snapshots"][format!("plugin@{separate}")] =
        installed["snapshots"][FLAT_PLUGIN].clone();
    for key in [FLAT_PLUGIN, "runner@1.0.0(host@1.0.0)", "host@1.0.0"] {
        installed["snapshots"][key] = baseline["snapshots"][key].clone();
    }
    installed["packages"]["host@1.0.0"] = baseline["packages"]["host@1.0.0"].clone();

    // The retained importer can keep the old shared instance or the install can
    // move it to the fully spelled instance too. Neither witnesses the new edge
    // under the shared key.
    for moved in [false, true] {
        if moved {
            installed["importers"]["retained"]["dependencies"]["plugin"]["version"] =
                separate.into();
            installed["snapshots"]
                .as_object_mut()
                .unwrap()
                .remove(FLAT_PLUGIN);
        }
        let result = upgrade_host(baseline.clone(), installed.clone());
        assert!(
            matches!(&result, Err(LockfileError::Conflicts(conflicts)) if conflicts.iter()
                .any(|c| c.path == ["snapshots", FLAT_PLUGIN])),
            "{result:?}"
        );
    }
}

#[test]
fn installed_fallback_preserves_the_restored_pins_shared_descendant_identity() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};
    let (baseline, candidate, _, after) = shared_peer_installs();
    let mut base = baseline.project().unwrap().clone();
    let mut installed = candidate.project().unwrap().clone();
    for (doc, version, child) in [
        (&mut base, "1.0.0", "nested@artifact@1.0.0"),
        (&mut installed, "1.1.0", "artifact@1.0.0"),
    ] {
        doc["importers"]["a"]["dependencies"]["ordinary"] =
            json!({"specifier":"^1","version":version});
        let key = format!("ordinary@{version}");
        doc["snapshots"][&key] = if version == "1.0.0" {
            json!({"dependencies":{"shared":"1.0.0"}})
        } else {
            json!({})
        };
        doc["snapshots"]["shared@1.0.0"] = json!({"dependencies":{"nested":"artifact@1.0.0"}});
        doc["snapshots"][child] = json!({});
        for release in [&key, "shared@1.0.0", child] {
            doc["packages"][release] = json!({"resolution":{"integrity":"sha512-test"}});
        }
    }

    let base = parse(base);
    let before = WorkspaceConfig::default();
    let run = |installed| {
        converge(
            &base,
            &parse(installed),
            &[],
            ConvergeOptions {
                baseline_configuration: Some(&before),
                configuration: Some(&after),
                no_orphans: true,
                ..Default::default()
            },
        )
        .unwrap()
    };

    let result = run(installed);
    let output = result.project().unwrap();
    assert_eq!(
        output["importers"]["a"]["dependencies"]["ordinary"]["version"],
        "1.0.0"
    );
    assert_eq!(
        output["snapshots"]["shared@1.0.0"]["dependencies"]["nested"],
        "artifact@1.0.0"
    );
    assert!(output["snapshots"].get("nested@artifact@1.0.0").is_some());
    assert!(output["snapshots"].get("artifact@1.0.0").is_none());
}

#[test]
fn installed_rule_verification_uses_the_version_of_the_adopted_archive() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};
    use md5::{Digest, Md5};

    let (baseline, candidate, _, _) = shared_peer_installs();
    let mut donor = candidate.project().unwrap().clone();
    let extensions = json!({
        "adapter@1":{"dependencies":{"bridge":"1.0.0"}},
        "archive@^1":{"peerDependencies":{"host":"*"}},
    });
    let after = WorkspaceConfig::from_pnpm(&json!({"packageExtensions":extensions})).unwrap();
    let before = WorkspaceConfig::default();
    donor["packageExtensionsChecksum"] =
        format!("{:x}", Md5::digest(extensions.to_string())).into();
    let locator = "file:vendor/archive.tgz";
    let key = "archive@file:vendor/archive.tgz";
    donor["importers"]["a"]["dependencies"]["archive"] =
        json!({"specifier":locator,"version":locator});
    donor["packages"][key] = json!({"version":"1.0.0","resolution":{
        "integrity":"sha512-test","tarball":locator,
    }});
    donor["snapshots"][key] = json!({});
    let authored = json!({"dependencies":{
        "parent":"1.0.0","host":"*","stable":"^1","utility":"1.0.0",
    }});
    let mut edited = authored.clone();
    edited["dependencies"]["archive"] = locator.into();
    let options = ConvergeOptions {
        baseline_configuration: Some(&before),
        configuration: Some(&after),
        no_orphans: true,
        ..Default::default()
    };
    let run = |donor| {
        converge(
            &baseline,
            &parse(donor),
            &[change("a", &authored, &edited)],
            options,
        )
    };
    let needs_peer = |result| {
        assert!(matches!(
            result,
            Err(LockfileError::ResolutionRequired { path, .. })
                if path == ["packages", key, "peerDependencies", "host"]
        ));
    };
    needs_peer(run(donor.clone()));

    let record_peer = |mut document: serde_json::Value, provider: &str, range: &str| {
        let bound = format!("{locator}(host@{provider})");
        document["importers"]["a"]["dependencies"]["archive"] =
            json!({"specifier":locator,"version":bound});
        document["packages"][key]["peerDependencies"] = json!({"host":range});
        document["snapshots"].as_object_mut().unwrap().remove(key);
        document["snapshots"][format!("archive@{bound}")] =
            json!({"dependencies":{"host":provider}});
        document
    };
    let baseline_with_archive = |version: &str, integrity: &str| {
        let mut document = baseline.project().unwrap().clone();
        document["packages"][key] = json!({"version":version,"resolution":{
            "integrity":integrity,"tarball":locator,
        }});
        parse(record_peer(document, "1.0.0", "^1"))
    };
    let prior = baseline_with_archive("2.0.0", "sha512-old");
    needs_peer(converge(&prior, &parse(donor.clone()), &[], options));

    let mut other_version = donor.clone();
    other_version["packages"][key]["version"] = "2.0.0".into();
    let accepted = run(other_version).unwrap();
    assert_eq!(
        accepted.project().unwrap()["packages"][key]["version"],
        "2.0.0"
    );

    let previously_declared = baseline_with_archive("1.0.0", "sha512-test");
    let candidate = record_peer(donor.clone(), "1.1.0", "^1");
    let accepted = converge(&previously_declared, &parse(candidate), &[], options).unwrap();
    assert_eq!(
        accepted.project().unwrap()["packages"][key]["peerDependencies"]["host"],
        "^1"
    );

    let mut invalid_extensions = extensions.clone();
    invalid_extensions["archive@^1"]["peerDependencies"] = false.into();
    let invalid_settings =
        WorkspaceConfig::from_pnpm(&json!({"packageExtensions":invalid_extensions})).unwrap();
    let mut bad_donor = donor.clone();
    bad_donor["packageExtensionsChecksum"] =
        format!("{:x}", Md5::digest(invalid_extensions.to_string())).into();
    let invalid_result = converge(
        &baseline,
        &parse(bad_donor),
        &[change("a", &authored, &edited)],
        ConvergeOptions {
            configuration: Some(&invalid_settings),
            ..options
        },
    );
    assert!(matches!(
        invalid_result,
        Err(LockfileError::ResolutionRequired { path, .. })
            if path == ["packageExtensions", key]
    ));
    let accepted = run(record_peer(donor, "1.1.0", "*")).unwrap();
    let snapshot = format!("archive@{locator}(host@1.1.0)");
    assert_eq!(
        accepted.project().unwrap()["snapshots"][snapshot]["dependencies"]["host"],
        "1.1.0"
    );
}

#[test]
fn installed_retry_preserves_only_witnessed_baseline_orphan_subtrees() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};
    let (original, candidate, _, after) = shared_peer_installs();
    let mut base = original.project().unwrap().clone();
    let independent = "unrelated@1.0.0";
    let ancestor = "orphan@1.0.0";
    let middle = "orphan-middle@1.0.0";
    let shared = "orphan-shared@1.0.0";
    let child = "orphan-child@1.0.0";
    for key in [independent, ancestor, middle, shared, child] {
        base["packages"][key] = json!({"resolution":{"integrity":format!("sha512-{key}")}});
        base["snapshots"][key] = json!({});
    }
    base["snapshots"][ancestor] = json!({"dependencies":{"orphan-middle":"1.0.0"}});
    base["snapshots"][middle] = json!({"dependencies":{"orphan-shared":"1.0.0"}});
    base["snapshots"][shared] =
        json!({"dependencies":{"orphan-child":"1.0.0","local":"link:local"}});
    base["snapshots"][shared]["transitivePeerDependencies"] = json!(["local"]);
    base["packages"][child]["peerDependencies"] = json!({"local":"*", "other":"*"});
    base["packages"][child]["peerDependenciesMeta"] =
        json!({"local":{"optional":true}, "other":{"optional":true}});
    let mut installed = candidate.project().unwrap().clone();
    for key in [shared, child] {
        installed["packages"][key] = base["packages"][key].clone();
        installed["snapshots"][key] = base["snapshots"][key].clone();
    }
    let before = WorkspaceConfig::default();
    let options = ConvergeOptions {
        baseline_configuration: Some(&before),
        configuration: Some(&after),
        ..Default::default()
    };
    let shared_body = &base["snapshots"][shared];
    let package = &base["packages"][child];
    let mut deprecated = package.clone();
    deprecated["deprecated"] = json!("superseded");
    let mut changed_integrity = package.clone();
    changed_integrity["resolution"]["integrity"] = json!("sha512-different");
    let mut full_reference = shared_body.clone();
    full_reference["dependencies"]["orphan-child"] = child.into();
    let mut different_link = shared_body.clone();
    different_link["dependencies"]["local"] = "link:other".into();
    let mut changed_transitive = shared_body.clone();
    changed_transitive["transitivePeerDependencies"] = json!(["other"]);
    let optional_group = json!({
        "optionalDependencies": shared_body["dependencies"],
        "transitivePeerDependencies": shared_body["transitivePeerDependencies"]
    });
    for (source, record, artifact, keep) in [
        ("unchanged", shared_body, package, true),
        ("new deprecation notice", shared_body, &deprecated, true),
        ("same resolved target", &full_reference, package, true),
        ("different artifact", shared_body, &changed_integrity, false),
        ("different dependency edges", &json!({}), package, false),
        ("different linked target", &different_link, package, false),
        (
            "changed transitive peer",
            &changed_transitive,
            package,
            false,
        ),
        (
            "different dependency group",
            &optional_group,
            package,
            false,
        ),
    ] {
        let mut donor = installed.clone();
        donor["snapshots"][shared] = record.clone();
        donor["packages"][child] = artifact.clone();
        let selected = converge(&parse(base.clone()), &parse(donor.clone()), &[], options).unwrap();
        let document = selected.project().unwrap();
        for key in [ancestor, middle] {
            assert_eq!(
                document["snapshots"].get(key).is_some(),
                keep,
                "{source}: {key}"
            );
        }
        assert_eq!(
            document["snapshots"][independent], base["snapshots"][independent],
            "{source}"
        );
        assert_eq!(
            document["snapshots"][shared], donor["snapshots"][shared],
            "{source}"
        );
        assert_eq!(
            document["packages"][child], donor["packages"][child],
            "{source}"
        );
    }
}

#[test]
fn new_subtree_reuses_only_an_unconstrained_automatic_peer() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};
    let mut config = WorkspaceConfig::default();
    config.resolution.lock.dedupe_peers = true;
    for (explicit, range, recorded, keep_installed) in [
        (false, ">=1", None, false),
        (true, ">=1", None, true),
        (false, "^2", None, true),
        (false, "<2.0.9007199254740991", Some("12.29.0"), true),
        (false, "<2.0.9007199254740991", Some("12.30.1"), false),
    ] {
        let before = json!({"dependencies":{"widget":"1.0.0"}});
        let mut after = before.clone();
        after["dependencies"]["bundle"] = "2.0.0".into();
        let base = json!({
            "lockfileVersion":"9.0","settings":{"autoInstallPeers":true,"dedupePeers":true,"excludeLinksFromLockfile":false},
            "importers":{".":{"dependencies":{"widget":{"specifier":"1.0.0","version":"1.0.0(host@1.0.0)"}}}},
            "packages":{"widget@1.0.0":{"resolution":{"integrity":"sha512-widget"},"peerDependencies":{"host":range}},
                        "host@1.0.0":{"resolution":{"integrity":"sha512-first"}}},
            "snapshots":{"widget@1.0.0(host@1.0.0)":{"dependencies":{"host":"1.0.0"}},"host@1.0.0":{}}
        });
        let mut installed = base.clone();
        let bundle = |host: &str| {
            if explicit {
                "2.0.0".to_owned()
            } else {
                format!("2.0.0(host@{host})")
            }
        };
        installed["importers"]["."]["dependencies"]["bundle"] =
            json!({"specifier":"2.0.0","version":bundle("2.0.0")});
        installed["packages"]["host@2.0.0"] = json!({"resolution":{"integrity":"sha512-second"}});
        installed["packages"]["bundle@2.0.0"] = json!({"resolution":{"integrity":"sha512-bundle"}});
        installed["snapshots"]["host@2.0.0"] = json!({});
        installed["snapshots"]["widget@1.0.0(host@2.0.0)"] =
            json!({"dependencies":{"host":"2.0.0"}});
        let mut subtree = json!({"dependencies":{"widget":"1.0.0(host@2.0.0)"}});
        if explicit {
            subtree["dependencies"]["host"] = "2.0.0".into();
        } else {
            subtree["transitivePeerDependencies"] = json!(["host"]);
        }
        installed["snapshots"][format!("bundle@{}", bundle("2.0.0"))] = subtree;
        let read = |doc: serde_json::Value| {
            let Some(version) = recorded else {
                return parse(doc);
            };
            let manager = format!("pnpm@{version}");
            let env = json!({"lockfileVersion":"9.0",
                "importers":{".":{"packageManagerDependencies":{"pnpm":{"specifier":version,"version":version}}}},
                "packages":{&manager:{"resolution":{}}},"snapshots":{&manager:{}}
            });
            locksmith::Lockfile::parse(&format!("---\n{env}\n---\n{doc}\n")).unwrap()
        };
        let result = converge(
            &read(base),
            &read(installed),
            &[change(".", &before, &after)],
            ConvergeOptions {
                configuration: recorded.is_none().then_some(&config),
                ..Default::default()
            },
        )
        .unwrap();
        let doc = result.project().unwrap();
        let host = if keep_installed { "2.0.0" } else { "1.0.0" };
        let bundle = bundle(host);
        assert_eq!(
            doc["importers"]["."]["dependencies"]["bundle"]["version"],
            bundle
        );
        assert_eq!(
            doc["snapshots"][format!("bundle@{bundle}")]["dependencies"]["widget"],
            format!("1.0.0(host@{host})")
        );
        assert_eq!(doc["packages"].get("host@2.0.0").is_some(), keep_installed);
    }
}
