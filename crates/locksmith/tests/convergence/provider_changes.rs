use super::{change, lock, parse};
use locksmith::{LockfileError, converge};
use serde_json::json;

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

#[test]
fn a_shared_peer_context_can_keep_the_installed_assignment_and_restore_independent_pins() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};
    use md5::{Digest, Md5};

    let rules = json!({"adapter@1":{"dependencies":{"bridge":"1.0.0"}}});
    let before = WorkspaceConfig::default();
    let after = WorkspaceConfig::from_pnpm(&json!({"packageExtensions":rules})).unwrap();
    let options = ConvergeOptions {
        baseline_configuration: Some(&before),
        configuration: Some(&after),
        ..Default::default()
    };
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
    let result = converge(&base, &installed, &[], options).unwrap();
    assert_eq!(result.project(), make(true, "1.0.0", "1.0.0").project());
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

fn file_alias_lock(widget: &str, alias: Option<&str>, peer: &str) -> locksmith::Lockfile {
    let widget_pin = format!("{widget}(@org/real@{peer})");
    let peer_key = format!("@org/real@{peer}");
    let mut doc = json!({
        "lockfileVersion":"9.0",
        "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
        "importers":{".":{"dependencies":{"widget":{"specifier":"^1","version":widget_pin}}}},
        "packages":{
            format!("widget@{widget}"):{"resolution":{"integrity":format!("sha512-widget-{widget}")},"peerDependencies":{"@org/real":"*"}},
            &peer_key:{"resolution":{"integrity":format!("sha512-registry-{peer}")}}
        },
        "snapshots":{format!("widget@{widget_pin}"):{"dependencies":{"@org/real":peer}},&peer_key:{}}
    });
    if let Some(alias) = alias {
        let key = format!("@org/real@{alias}");
        doc["importers"]["."]["dependencies"]["compat"] = json!({"specifier":alias,"version":key});
        doc["packages"][&key] = json!({"resolution":{"directory":alias.strip_prefix("file:").unwrap(),"type":"directory"}});
        doc["snapshots"][&key] = json!({});
    }
    parse(doc)
}

#[test]
fn a_file_alias_needs_a_locked_witness_to_replace_a_registry_peer() {
    let manifest = |alias: Option<&str>| {
        let mut root = json!({"dependencies":{"widget":"^1"}});
        if let Some(alias) = alias {
            root["dependencies"]["compat"] = json!(alias);
        }
        root
    };
    let old = "file:vendor/pkg@1.0.0";
    let new = "file:vendor/pkg@2.0.0";
    let after = manifest(Some(new));
    let base = file_alias_lock("1.0.0", None, "1.0.0");
    let added = manifest(None);
    let install = |base: &locksmith::Lockfile, candidate: &locksmith::Lockfile, before| {
        converge(
            base,
            candidate,
            &[change(".", before, &after)],
            Default::default(),
        )
    };
    // pnpm can bind the peer to a registry release even though the importer
    // selects a local directory. A refreshed widget cannot witness the older one.
    for peer in ["2.0.0", new] {
        let refreshed = file_alias_lock("1.1.0", Some(new), peer);
        assert!(matches!(
            install(&base, &refreshed, &added),
            Err(LockfileError::ResolutionRequired { .. })
        ));
        let witnessed = file_alias_lock("1.0.0", Some(new), peer);
        assert_eq!(
            install(&base, &witnessed, &added).unwrap().project(),
            witnessed.project()
        );
    }
    let original_file = file_alias_lock("1.0.0", Some(old), old);
    let before = manifest(Some(old));
    let refreshed = file_alias_lock("1.1.0", Some(new), new);
    assert_eq!(
        install(&original_file, &refreshed, &before)
            .unwrap()
            .project(),
        file_alias_lock("1.0.0", Some(new), new).project(),
    );
}

#[test]
fn deprecation_keeps_an_immutable_consumer_witness() {
    let directory = "file:vendor/host";
    let base = file_alias_lock("1.0.0", None, "1.0.0");
    let mut candidate = file_alias_lock("1.0.0", Some(directory), directory)
        .project()
        .unwrap()
        .clone();
    candidate["packages"]["widget@1.0.0"]["deprecated"] = "migrate to widget 2".into();
    let before = json!({"dependencies":{"widget":"^1"}});
    let after = json!({"dependencies":{"widget":"^1","compat":directory}});
    let install = |doc| {
        converge(
            &base,
            &parse(doc),
            &[change(".", &before, &after)],
            Default::default(),
        )
    };
    let result = install(candidate.clone()).unwrap();
    let doc = result.project().unwrap();
    assert_eq!(
        doc["importers"]["."]["dependencies"]["widget"]["version"],
        "1.0.0(@org/real@file:vendor/host)"
    );
    assert_eq!(
        doc["snapshots"]["widget@1.0.0(@org/real@file:vendor/host)"]["dependencies"]["@org/real"],
        directory
    );
    let mut changed_contract = candidate.clone();
    changed_contract["packages"]["widget@1.0.0"]["peerDependencies"]["@org/real"] = "^2".into();
    assert!(
        matches!(install(changed_contract), Err(LockfileError::ResolutionRequired { path, .. }) if path.last().is_some_and(|n| n == "widget"))
    );
    candidate["packages"]["widget@1.0.0"]["resolution"]["integrity"] = "sha512-republished".into();
    assert!(matches!(
        install(candidate),
        Err(LockfileError::ResolutionRequired { .. })
    ));
}

#[test]
fn an_identical_snapshot_key_with_different_ordinary_edges_cannot_witness_a_peer() {
    let directory = "file:vendor/host";
    let key = "widget@1.0.0(@org/real@1.0.0)";
    let base = file_alias_lock("1.0.0", None, "1.0.0");
    let mut candidate = file_alias_lock("1.0.0", Some(directory), "1.0.0")
        .project()
        .unwrap()
        .clone();
    candidate["packages"]["extra@1.0.0"] = json!({"resolution":{"integrity":"sha512-extra"}});
    candidate["snapshots"]["extra@1.0.0"] = json!({});
    candidate["snapshots"][key]["optionalDependencies"]["extra"] = "1.0.0".into();
    let result = converge(
        &base,
        &parse(candidate),
        &[change(
            ".",
            &json!({"dependencies":{"widget":"^1"}}),
            &json!({"dependencies":{"widget":"^1","compat":directory}}),
        )],
        Default::default(),
    );
    assert!(
        matches!(result, Err(LockfileError::ResolutionRequired { path, .. }) if path.last().is_some_and(|n| n == "widget"))
    );
}

#[test]
fn a_patched_consumer_keeps_its_patch_when_reusing_a_peer_witness() {
    let directory = "file:vendor/host";
    let make = |dir: Option<&str>, peer: &str, hash: &str| {
        let mut doc = file_alias_lock("1.0.0", dir, peer)
            .project()
            .unwrap()
            .clone();
        let version = format!("1.0.0(patch_hash={hash})(@org/real@{peer})");
        let snapshots = doc["snapshots"].as_object_mut().unwrap();
        let record = snapshots
            .remove(&format!("widget@1.0.0(@org/real@{peer})"))
            .unwrap();
        snapshots.insert(format!("widget@{version}"), record);
        doc["importers"]["."]["dependencies"]["widget"]["version"] = version.into();
        doc["patchedDependencies"] = json!({"widget@1.0.0":{"hash":hash,"path":"widget.patch"}});
        let lock = parse(doc);
        lock.validate(Default::default()).unwrap();
        lock
    };
    let base = make(None, "1.0.0", "abc");
    let before = json!({"dependencies":{"widget":"^1"}});
    let after = json!({"dependencies":{"widget":"^1","compat":directory}});
    let install = |hash| {
        converge(
            &base,
            &make(Some(directory), directory, hash),
            &[change(".", &before, &after)],
            Default::default(),
        )
    };
    let result = install("abc").unwrap();
    assert_eq!(
        result.project().unwrap()["importers"]["."]["dependencies"]["widget"]["version"],
        "1.0.0(patch_hash=abc)(@org/real@file:vendor/host)"
    );
    let incompatible = install("def");
    assert!(
        matches!(incompatible, Err(LockfileError::ResolutionRequired { path, .. }) if path == ["importers", ".", "dependencies", "widget"])
    );
}

#[test]
fn an_importer_alias_can_witness_only_one_compatible_consumer_instance() {
    let directory = "file:vendor/host";
    let expected_key = "widget@1.0.0(@org/real@file:vendor/host)";
    for (name, alias) in [("widget", "legacy-widget"), ("app-widget", "widget")] {
        let mut base = file_alias_lock("1.0.0", None, "1.0.0")
            .project()
            .unwrap()
            .clone();
        let mut candidate = file_alias_lock("1.1.0", Some(directory), directory)
            .project()
            .unwrap()
            .clone();
        let specifier = if name == "widget" {
            "^1"
        } else {
            "npm:widget@^1"
        };
        let alias_specifier = if alias == "widget" {
            "1.0.0"
        } else {
            "npm:widget@1.0.0"
        };
        let reference = |declaration, version: &str| {
            if declaration == "widget" {
                version.to_owned()
            } else {
                format!("widget@{version}")
            }
        };
        for doc in [&mut base, &mut candidate] {
            let deps = doc["importers"]["."]["dependencies"]
                .as_object_mut()
                .unwrap();
            let direct = deps.remove("widget").unwrap();
            deps.insert(name.into(), json!({"specifier":specifier,"version":reference(name, direct["version"].as_str().unwrap())}));
        }
        candidate["packages"]["widget@1.0.0"] = base["packages"]["widget@1.0.0"].clone();
        candidate["snapshots"][expected_key] = json!({"dependencies":{"@org/real":directory}});
        candidate["importers"]["."]["dependencies"][alias] = json!({"specifier":alias_specifier,"version":reference(alias, "1.0.0(@org/real@file:vendor/host)")});
        let base = parse(base);
        let before = json!({"dependencies":{name:specifier}});
        let after =
            json!({"dependencies":{name:specifier, alias:alias_specifier, "compat":directory}});
        let install = |doc, manifest| {
            converge(
                &base,
                &parse(doc),
                &[change(".", &before, manifest)],
                Default::default(),
            )
        };
        let result = install(candidate.clone(), &after).unwrap();
        let result = result.project().unwrap();
        for dependency in [name, alias] {
            assert_eq!(
                result["importers"]["."]["dependencies"][dependency]["version"],
                reference(dependency, "1.0.0(@org/real@file:vendor/host)")
            );
        }
        assert_eq!(
            result["snapshots"][expected_key]["dependencies"]["@org/real"],
            directory
        );

        // Two alias entries can witness the same snapshot. A different locked
        // peer assignment in the same importer makes the fallback ambiguous.
        let mut other = candidate.clone();
        let mut with_second = after.clone();
        with_second["dependencies"]["additional-widget"] = "npm:widget@1.0.0".into();
        let second = json!({"specifier":"npm:widget@1.0.0","version":expected_key});
        other["importers"]["."]["dependencies"]["additional-widget"] = second;
        assert!(install(other.clone(), &with_second).is_ok());
        let independent = "widget@1.0.0(@org/real@2.0.0)";
        other["importers"]["."]["dependencies"]["additional-widget"]["version"] =
            independent.into();
        other["packages"]["@org/real@2.0.0"] = json!({"resolution":{"integrity":"sha512-host-2"}});
        other["snapshots"]["@org/real@2.0.0"] = json!({});
        other["snapshots"][independent] = json!({"dependencies":{"@org/real":"2.0.0"}});
        for _ in 0..2 {
            assert!(
                matches!(install(other.clone(), &with_second), Err(LockfileError::ResolutionRequired { path, .. }) if path.last().is_some_and(|n| n == name))
            );
            // Reverse the witnesses' declaration order in the source lock.
            let deps = other["importers"]["."]["dependencies"]
                .as_object_mut()
                .unwrap();
            let entry = deps.shift_remove(alias).unwrap();
            deps.insert(alias.into(), entry);
        }
        // A direct declaration records the consumer's own choice, even when
        // aliases for that release use another peer under the same importer.
        let direct = reference(name, "1.0.0(@org/real@2.0.0)");
        other["importers"]["."]["dependencies"][name]["version"] = direct.clone().into();
        let result = install(other, &with_second).unwrap();
        assert_eq!(
            result.project().unwrap()["importers"]["."]["dependencies"][name]["version"],
            direct
        );

        let mut different = candidate.clone();
        different["packages"]["extra@1.0.0"] = json!({"resolution":{"integrity":"sha512-extra"}});
        different["snapshots"]["extra@1.0.0"] = json!({});
        different["snapshots"][expected_key]["dependencies"]["extra"] = "1.0.0".into();
        assert!(
            matches!(install(different, &after), Err(LockfileError::ResolutionRequired { path, .. }) if path.last().is_some_and(|n| n == name))
        );
    }
}
