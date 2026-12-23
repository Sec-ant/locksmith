use super::{ConvergeOptions, Lockfile, WorkspaceConfig, change, converge, parse, shared_reader};
use locksmith::LockfileError;
use serde_json::{Value, json};

#[test]
fn peer_recovery_drops_only_projected_undeclared_workspace_links() {
    let (baseline, before) = super::workspace("1.0.0", false);
    let (installed, after) = super::workspace("2.0.0", false);
    let mut base = baseline.project().unwrap().clone();
    let mut native = installed.project().unwrap().clone();
    for doc in [&mut base, &mut native] {
        doc["importers"]["client"] = json!({
            "dependencies": {"kept": {"specifier":"workspace:*","version":"link:../kept"}}
        });
        doc["importers"]["kept"] = json!({});
        doc["importers"]["tool"] = json!({});
    }
    let base = parse(base);
    let clean = parse(native.clone());
    native["importers"]["client"]["dependencies"]["tool"] =
        json!({"specifier":"workspace:*","version":"link:../tool"});
    let stale = parse(native.clone());
    // The same recovery must still reject an unproved, extra registry pin.
    native["importers"]["client"]["optionalDependencies"] =
        json!({"marker":{"specifier":"1.0.0","version":"1.0.0"}});
    let unproved = parse(native);
    let client = json!({"dependencies":{"kept":"workspace:*"}});
    let kept = json!({"name":"kept","version":"1.0.0"});
    let tool = json!({"name":"tool","version":"1.0.0"});
    let changes = [
        change(".", &before, &after),
        change("kept", &kept, &kept),
        change("tool", &tool, &tool),
        change("client", &client, &client),
    ];
    let config = WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
    for no_orphans in [false, true] {
        let options = ConvergeOptions {
            configuration: Some(&config),
            no_orphans,
            ..Default::default()
        };
        let expected = converge(&base, &clean, &changes, options).unwrap();
        let fixed = converge(&base, &stale, &changes, options).unwrap();
        assert!(fixed.documents_equal(&expected));
        assert!(
            converge(&base, &fixed, &changes, options)
                .unwrap()
                .documents_equal(&fixed)
        );
        assert!(matches!(
            converge(&base, &unproved, &changes, options),
            Err(LockfileError::ManifestMismatch { importer, side: "candidate", .. }) if importer == "client"
        ));
        assert!(converge(&base, &stale, &changes[..3], options).is_err());
    }
}

#[test]
fn a_broken_installed_only_orphan_does_not_block_recovery_of_the_live_peer_graph() {
    const SRI: &str = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let (base, before) = super::workspace("1.0.0", false);
    let (installed, after) = super::workspace("2.0.0", false);
    let mut original = base.project().unwrap().clone();
    original["packages"]["archived@1.0.0"] = json!({"resolution":{"integrity":SRI}});
    original["snapshots"]["archived@1.0.0"] = json!({});
    let mut broken = installed.project().unwrap().clone();
    for name in ["retired", "wrapper", "missing", "unbuilt"] {
        broken["packages"][format!("{name}@1.0.0")] = json!({"resolution":{"integrity":SRI}});
    }
    broken["snapshots"]["wrapper@1.0.0"] = json!({"dependencies":{"alias":"retired@1.0.0"}});
    broken["snapshots"]["retired@1.0.0"] = json!({
        "dependencies":{"unbuilt":"1.0.0"},
        "optionalDependencies":{"missing":"1.0.0"}
    });
    let candidate = parse(broken.clone());
    assert!(matches!(
        candidate.validate(Default::default()),
        Err(LockfileError::InvalidGraph(issues)) if issues.len() == 2
            && ["missing", "unbuilt"].iter().all(|name|
                issues.iter().any(|issue| issue.path == ["snapshots", "retired@1.0.0", *name]))
    ));
    let config = WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
    let changes = [change(".", &before, &after)];
    let base = parse(original.clone());
    for no_orphans in [false, true] {
        let options = ConvergeOptions {
            configuration: Some(&config),
            no_orphans,
            ..Default::default()
        };
        let expected = converge(&base, &installed, &changes, options).unwrap();
        let out = converge(&base, &candidate, &changes, options).unwrap();
        assert!(out.documents_equal(&expected));
        assert!(
            converge(&base, &out, &changes, options)
                .unwrap()
                .documents_equal(&out)
        );
        assert_eq!(
            out.project().unwrap()["snapshots"]
                .get("archived@1.0.0")
                .is_some(),
            !no_orphans
        );

        // A changed body for a baseline snapshot is still source evidence.
        let mut shared = original.clone();
        shared["packages"]["wrapper@1.0.0"] = broken["packages"]["wrapper@1.0.0"].clone();
        shared["snapshots"]["wrapper@1.0.0"] = json!({});
        let shared = parse(shared);
        shared.validate(Default::default()).unwrap();
        assert!(converge(&shared, &candidate, &changes, options).is_err());

        // Another physical instance can carry different evidence for the release.
        let mut different_source = original.clone();
        different_source["packages"]["wrapper@1.0.0"] = json!({"resolution":{"integrity":"sha256-LPJNul+wow4m6DsqxbninhsWHlwfp0JecwQzYpOLmCQ="}});
        different_source["snapshots"]["wrapper@1.0.0(host@1.0.0)"] =
            json!({"dependencies":{"host":"1.0.0"}});
        let different_source = parse(different_source);
        different_source.validate(Default::default()).unwrap();
        assert!(converge(&different_source, &candidate, &changes, options).is_err());

        let mut live = broken.clone();
        live["snapshots"]["bundle@2.0.0"]["optionalDependencies"]["wrapper"] = "1.0.0".into();
        assert!(converge(&base, &parse(live), &changes, options).is_err());
    }
}

fn with_added_group(
    locks: [&Lockfile; 2],
    config: &WorkspaceConfig,
) -> Result<Lockfile, LockfileError> {
    let empty = json!({});
    let added = json!({"dependencies":{"group":"1.0.0"}});
    converge(
        locks[0],
        locks[1],
        &[change("new", &empty, &added)],
        ConvergeOptions {
            configuration: Some(config),
            ..Default::default()
        },
    )
}

#[test]
fn peer_recovery_can_copy_a_missing_subtree_recorded_by_the_retained_graph() {
    let make = |version| {
        let (lock, root) = super::workspace(version, false);
        let mut doc = lock.project().unwrap().clone();
        let release = json!({"resolution":{"integrity":"sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU="}});
        let bundle = format!("builder@{version}");
        doc["packages"][&bundle] = release.clone();
        doc["importers"]["build"]["dependencies"]["builder"] =
            json!({"specifier":"*","version":version});
        let original = version == "1.0.0";
        doc["snapshots"][&bundle] = if original {
            json!({"dependencies":{"transform":"1.0.0"}})
        } else {
            json!({})
        };
        for name in ["transform", "loader", "helper", "utility", "engine"] {
            doc["packages"][format!("{name}@1.0.0")] = release.clone();
        }
        doc["packages"]["loader@1.0.0"]["peerDependencies"] = json!({"engine":"*"});
        doc["snapshots"]["transform@1.0.0"] =
            json!({"dependencies":{"loader":"1.0.0(engine@1.0.0)","engine":"1.0.0"}});
        doc["snapshots"]["loader@1.0.0(engine@1.0.0)"] =
            json!({"dependencies":{"helper":"1.0.0","engine":"1.0.0"}});
        doc["snapshots"]["engine@1.0.0"] = json!({});
        doc["snapshots"]["helper@1.0.0"] = json!({"dependencies":{"utility":"1.0.0"}});
        doc["snapshots"]["utility@1.0.0"] = json!({});
        (doc, root)
    };
    let (baseline, before) = make("1.0.0");
    let (complete, after) = make("2.0.0");
    let mut broken = complete.clone();
    for key in ["loader@1.0.0(engine@1.0.0)", "helper@1.0.0"] {
        broken["snapshots"].as_object_mut().unwrap().remove(key);
    }
    let base = parse(baseline);
    let changes = [change(".", &before, &after)];
    let config = WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
    for no_orphans in [false, true] {
        let options = ConvergeOptions {
            configuration: Some(&config),
            no_orphans,
            ..Default::default()
        };
        let expected = converge(&base, &parse(complete.clone()), &changes, options).unwrap();
        let result = converge(&base, &parse(broken.clone()), &changes, options).unwrap();
        assert!(result.documents_equal(&expected));
        assert!(
            converge(&base, &result, &changes, options)
                .unwrap()
                .documents_equal(&result)
        );

        let mut replaced = broken.clone();
        replaced["packages"]["utility@1.0.0"]["resolution"]["integrity"] =
            "sha256-LPJNul+wow4m6DsqxbninhsWHlwfp0JecwQzYpOLmCQ=".into();
        assert!(converge(&base, &parse(replaced), &changes, options).is_err());

        let mut repinned = complete.clone();
        repinned["snapshots"]["transform@1.0.0"]["dependencies"]["loader"] =
            "1.0.0(engine@9.0.0)".into();
        assert!(converge(&base, &parse(repinned), &changes, options).is_err());
    }
}

#[test]
fn the_installed_group_can_supply_a_missing_required_peer_below_an_intermediate_package() {
    let make = |native| {
        let version = if native { "2.0.0" } else { "1.0.0" };
        let lock = shared_reader(version, native, "sha512-reader");
        let mut doc = lock.project().unwrap().clone();
        let original = format!("1.0.0(host@{version})");
        let reader = if native { original.as_str() } else { "1.0.0" };
        if !native {
            doc["snapshots"]
                .as_object_mut()
                .unwrap()
                .remove(&format!("reader@{original}"));
            doc["snapshots"]["reader@1.0.0"] = json!({});
        }
        doc["importers"]["parser"] = json!({});
        doc["packages"]["bridge@1.0.0"] = json!({"resolution":{"integrity":"sha512-bridge"}});
        doc["snapshots"][format!("bridge@{reader}")] = json!({
            "dependencies":{"reader":reader, "parser":"link:parser"},"transitivePeerDependencies":["host"]
        });
        doc["snapshots"]["group@1.0.0"]["dependencies"] = json!({"bridge":reader,"host":version});
        parse(doc)
    };
    let result =
        with_added_group([&make(false), &make(true)], &WorkspaceConfig::default()).unwrap();
    let doc = result.project().unwrap();
    assert_eq!(
        doc["snapshots"]["group@1.0.0"]["dependencies"]["bridge"],
        "1.0.0(host@2.0.0)"
    );
    assert_eq!(
        doc["snapshots"]["reader@1.0.0(host@2.0.0)"]["dependencies"]["host"],
        "2.0.0"
    );
}

fn independent_view(native: bool, edit: impl FnOnce(&mut Value, &str)) -> Lockfile {
    let version = if native { "2.0.0" } else { "1.0.0" };
    let lock = shared_reader(version, native, "sha512-reader");
    let mut doc = lock.project().unwrap().clone();
    doc["importers"]["tools"] =
        json!({"dependencies":{"view":{"specifier":"*","version":version}}});
    doc["packages"][format!("view@{version}")] =
        json!({"resolution":{"integrity":format!("sha512-view-{version}")}});
    doc["snapshots"][format!("view@{version}")] = json!({});
    edit(&mut doc, version);
    parse(doc)
}

#[test]
fn retaining_an_independent_release_cannot_replace_its_required_peer_even_within_range() {
    let [base, native] = [false, true].map(|native| independent_view(native, |doc, version| {
        let reader = format!("1.0.0(palette@{version})");
        doc["snapshots"][format!("view@{version}")]["dependencies"] = json!({"renderer":reader});
        doc["packages"]["renderer@1.0.0"] = json!({"resolution":{"integrity":"sha512-renderer"},"peerDependencies":{"palette":"*"}});
        doc["snapshots"][format!("renderer@{reader}")] = json!({"dependencies":{"palette":version}});
        doc["packages"][format!("palette@{version}")] = json!({"resolution":{"integrity":format!("sha512-palette-{version}")}});
        doc["snapshots"][format!("palette@{version}")] = json!({});
    }));
    assert!(matches!(
        with_added_group([&base, &native], &WorkspaceConfig::default()),
        Err(LockfileError::Conflicts(_))
    ));
}

#[test]
fn recovering_a_group_cannot_replace_a_transitive_workspace_link_with_a_registry_package() {
    let [base, native] = [false, true].map(|native| {
        independent_view(native, |doc, version| {
            doc["importers"]["palette"] = json!({});
            let pin = if native { "link:palette" } else { "1.0.0" };
            doc["snapshots"][format!("view@{version}")]["dependencies"] = json!({"palette":pin});
            doc["packages"]["palette@1.0.0"] = json!({"resolution":{"integrity":"sha512-palette"}});
            doc["snapshots"]["palette@1.0.0"] = json!({});
        })
    });
    assert!(matches!(
        with_added_group([&base, &native], &WorkspaceConfig::default()),
        Err(LockfileError::Conflicts(_))
    ));
}

#[test]
fn an_unbound_optional_peer_or_an_additional_ordinary_branch_can_remain_independent() {
    for added_branch in [false, true] {
        let [base, native] = [false, true].map(|native| independent_view(native, |doc, version| {
            let renderer = if native || added_branch { "1.0.0" } else { "1.0.0(palette@1.0.0)" };
            if !native || !added_branch {
                doc["snapshots"][format!("view@{version}")]["dependencies"] = json!({"renderer":renderer});
            }
            doc["packages"]["renderer@1.0.0"] = json!({"resolution":{"integrity":"sha512-renderer"},
                "peerDependencies":{"palette":"*"},"peerDependenciesMeta":{"palette":{"optional":true}}});
            doc["snapshots"][format!("renderer@{renderer}")] = if !native && !added_branch {
                json!({"dependencies":{"palette":"1.0.0"}})
            } else { json!({}) };
            doc["packages"]["palette@1.0.0"] = json!({"resolution":{"integrity":"sha512-palette"}});
            doc["snapshots"]["palette@1.0.0"] = json!({});
        }));
        let restored = with_added_group([&base, &native], &WorkspaceConfig::default()).unwrap();
        assert_eq!(
            restored.project().unwrap()["importers"]["tools"]["dependencies"]["view"]["version"],
            "1.0.0"
        );
    }
}

#[test]
fn a_new_branch_cannot_introduce_an_unwitnessed_v13_inherited_peer() {
    let make = |native| {
        let version = if native { "2.0.0" } else { "1.0.0" };
        let chosen = json!({"dependencies":{"group":"1.0.0"}});
        parse(
            json!({"lockfileVersion":"13.0","settings":{"dedupePeers":true,"autoInstallPeers":true,"excludeLinksFromLockfile":false},
                "projects":{".":{},"stable":chosen,"new":if native {chosen.clone()} else {json!({})},
                    "tools":{"dependencies":{"view":{"specifier":"*","version":version}}}},
                "packages":{
                    "group@1.0.0":{"integrity":"sha512-group","dependencies":{"bridge":"1.0.0","host":version}},
                    "bridge@1.0.0":{"integrity":"sha512-bridge","dependencies":{"reader":"1.0.0"},"peerDependencies":{"host":{"version":version,"below":true}}},
                    "reader@1.0.0":{"integrity":"sha512-reader","peerDependencies":{"host":{"specifier":"^2","version":version}}},
                    format!("host@{version}"):{"integrity":"sha512-host"},
                    format!("view@{version}"): if native {json!({"integrity":"sha512-new"})} else {json!({"integrity":"sha512-old","dependencies":{"renderer":"1.0.0"}})},
                    "renderer@1.0.0":{"integrity":"sha512-renderer","dependencies":{"painter":"1.0.0"},"peerDependencies":{"palette":{"version":"1.0.0","below":true}}},
                    "painter@1.0.0":{"integrity":"sha512-painter","peerDependencies":{"palette":{"specifier":"1","version":"1.0.0"}}},
                    "palette@1.0.0":{"integrity":"sha512-palette"}
                }
            }),
        )
    };
    let config = WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
    assert!(matches!(
        with_added_group([&make(false), &make(true)], &config),
        Err(LockfileError::Conflicts(_))
    ));
}

#[test]
fn a_known_nonsemver_directory_version_uses_the_pinned_pnpm_wildcard_policy() {
    let make = |native| {
        let version = if native { "2.0.0" } else { "1.0.0" };
        let lock = shared_reader(version, native, "sha512-reader");
        let mut doc = lock.project().unwrap().clone();
        doc["importers"]["local-host"] = json!({});
        doc["packages"]["reader@1.0.0"]["peerDependencies"]["host"] = "*".into();
        let old = format!("reader@1.0.0(host@{version})");
        doc["snapshots"].as_object_mut().unwrap().remove(&old);
        if native {
            doc["packages"]["host@file:local-host"] =
                json!({"resolution":{"type":"directory","directory":"local-host"}});
            doc["snapshots"]["host@file:local-host"] = json!({});
            doc["snapshots"]["group@1.0.0"]["dependencies"] =
                json!({"reader":"1.0.0(host@file:local-host)","host":"file:local-host"});
            doc["snapshots"]["reader@1.0.0(host@file:local-host)"] =
                json!({"dependencies":{"host":"file:local-host"}});
        } else {
            doc["snapshots"]["reader@1.0.0"] = json!({});
            doc["snapshots"]["group@1.0.0"]["dependencies"]["reader"] = "1.0.0".into();
        }
        parse(doc)
    };
    let [base, native] = [false, true].map(make);
    let manifest = json!({"name":"host","version":"nightly"});
    let empty = json!({});
    let after = json!({"dependencies":{"group":"1.0.0"}});
    let changes = [
        change("new", &empty, &after),
        change("local-host", &manifest, &manifest),
    ];
    for runner in ["10.33.2", "12.24.0"] {
        let config = WorkspaceConfig {
            pnpm_version: Some(runner.parse().unwrap()),
            ..Default::default()
        };
        let choice = converge(
            &base,
            &native,
            &changes,
            ConvergeOptions {
                configuration: Some(&config),
                ..Default::default()
            },
        );
        if runner.starts_with("10.") {
            assert!(
                matches!(choice, Err(LockfileError::Conflicts(_))),
                "{runner}"
            );
        } else {
            assert_eq!(
                choice.unwrap().project().unwrap()["snapshots"]["group@1.0.0"]["dependencies"]["host"],
                "file:local-host"
            );
        }
    }
}

#[test]
fn a_third_registry_pin_is_not_evidence_that_the_installed_group_improves_a_required_peer() {
    use locksmith::{RegistryMetadata, RegistryRequest};
    const SRI: &str = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let [base, native] = [false, true].map(|n| {
        let lock = shared_reader(if n { "2.0.0" } else { "1.0.0" }, n, "sha512-reader");
        let mut d = lock.project().unwrap().clone();
        let codec = if n { "3.0.0" } else { "1.0.0" };
        d["snapshots"]["group@1.0.0"]["dependencies"]["codec"] = codec.into();
        d["packages"]["group@1.0.0"]["resolution"]["integrity"] = SRI.into();
        d["packages"][format!("codec@{codec}")] =
            json!({"resolution":{"integrity":format!("sha512-codec-{codec}")}});
        if !n {
            d["packages"]["codec@1.0.0"]["os"] = json!(["win32"]);
        }
        d["snapshots"][format!("codec@{codec}")] = json!({});
        d["importers"]["codec-tools"] =
            json!({"dependencies":{"codec":{"specifier":"2.0.0","version":"2.0.0"}}});
        d["packages"]["codec@2.0.0"] = json!({"resolution":{"integrity":"sha512-codec-2"}});
        d["snapshots"]["codec@2.0.0"] = json!({});
        parse(d)
    });
    let config = WorkspaceConfig::default();
    let mut registry = RegistryMetadata::default();
    let request = RegistryRequest::Manifest {
        name: "group".into(),
        version: "1.0.0".into(),
    };
    registry.insert(&request,json!({"name":"group","version":"1.0.0","dependencies":{"codec":"*","reader":"1.0.0","host":"*"},"dist":{"integrity":SRI,"tarball":"https://registry.npmjs.org/group/-/group-1.0.0.tgz"}}),"https://registry.npmjs.org/",false).unwrap();
    let before = json!({});
    let after = json!({"dependencies":{"group":"1.0.0"}});
    let result = converge(
        &base,
        &native,
        &[change("new", &before, &after)],
        ConvergeOptions {
            configuration: Some(&config),
            registry: Some(&registry),
            ..Default::default()
        },
    );
    let Err(LockfileError::Conflicts(conflicts)) = result else {
        panic!("expected the unresolved assignment of the shared group");
    };
    assert!(
        conflicts
            .iter()
            .any(|c| c.path == ["snapshots", "group@1.0.0"])
    );
}

#[derive(Clone, Copy)]
enum IndependentRoot {
    Unchanged,
    InstalledLink,
    RetainedLink,
    RepackedPeer,
}

fn reselected_suite(native: bool, root: IndependentRoot) -> Lockfile {
    let host = if native { "2.0.0" } else { "1.0.0" };
    let lock = shared_reader(host, native, "sha512-reader");
    let mut doc = lock.project().unwrap().clone();
    if native {
        doc["importers"]["new"] =
            json!({"dependencies":{"suite":{"specifier":"1.0.0","version":"1.0.0"}}});
        doc["importers"]["stable"]["dependencies"]["group"]["version"] = "1.0.0(host@1.0.0)".into();
    }
    for (name, version) in [("suite", "1.0.0"), ("runner", "1.0.0"), ("runner", "2.0.0")] {
        doc["packages"][format!("{name}@{version}")] =
            json!({"resolution":{"integrity":format!("sha512-{name}-{version}")}});
    }
    // Both installed host assignments exist. Reusing runner@1 lets the new suite
    // keep host@2 privately while the stable importer keeps its host@1.
    for version in ["1.0.0", "2.0.0"] {
        doc["packages"][format!("host@{version}")] =
            json!({"resolution":{"integrity":"sha512-host"}});
        doc["snapshots"][format!("host@{version}")] = json!({});
        let reader = format!("1.0.0(host@{version})");
        doc["snapshots"][format!("reader@{reader}")] = json!({"dependencies":{"host":version}});
        doc["snapshots"][format!("group@{reader}")] =
            json!({"dependencies":{"host":version,"reader":reader}});
    }
    doc["snapshots"]["suite@1.0.0"] =
        json!({"dependencies":{"runner":if native {"2.0.0"} else {"1.0.0"}}});
    doc["snapshots"]["runner@1.0.0"] = json!({"dependencies":{"group":"1.0.0(host@2.0.0)"}});
    doc["snapshots"]["runner@2.0.0"] = json!({"dependencies":{"group":"1.0.0"}});
    match root {
        IndependentRoot::Unchanged => {}
        IndependentRoot::RepackedPeer => {
            doc["importers"]["tools"] = json!({"dependencies":{"renderer":{"specifier":"1","version":"1.0.0(palette@1.0.0)"}}});
            doc["packages"]["renderer@1.0.0"] = json!({"resolution":{"integrity":"sha512-renderer"},"peerDependencies":{"palette":"1"}});
            doc["snapshots"]["renderer@1.0.0(palette@1.0.0)"] =
                json!({"dependencies":{"palette":"1.0.0"}});
            let integrity = if native {
                "sha512-original"
            } else {
                "sha512-repacked"
            };
            doc["packages"]["palette@1.0.0"] = json!({"resolution":{"integrity":integrity}});
            doc["snapshots"]["palette@1.0.0"] = json!({});
        }
        IndependentRoot::InstalledLink | IndependentRoot::RetainedLink => {
            doc["importers"]["palette"] = json!({});
            let linked = matches!(root, IndependentRoot::InstalledLink) == native;
            let pin = if linked { "link:../palette" } else { "1.0.0" };
            doc["importers"]["tools"] =
                json!({"dependencies":{"palette":{"specifier":"*","version":pin}}});
            doc["packages"]["palette@1.0.0"] = json!({"resolution":{"integrity":"sha512-palette"}});
            doc["snapshots"]["palette@1.0.0"] = json!({});
        }
    }
    parse(doc)
}

#[test]
fn reselecting_a_suite_preserves_independent_links_and_the_artifact_of_each_required_peer() {
    let empty = json!({});
    let added = json!({"dependencies":{"suite":"1.0.0"}});
    let changes = [change("new", &empty, &added)];
    let config = WorkspaceConfig::default();
    let options = ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };
    let run = |root| {
        converge(
            &reselected_suite(false, root),
            &reselected_suite(true, root),
            &changes,
            options,
        )
    };
    let result = run(IndependentRoot::Unchanged).unwrap();
    let doc = result.project().unwrap();
    assert_eq!(
        doc["snapshots"]["suite@1.0.0"]["dependencies"]["runner"],
        "1.0.0"
    );
    assert_eq!(
        doc["snapshots"]["runner@1.0.0"]["dependencies"]["group"],
        "1.0.0(host@2.0.0)"
    );
    assert_eq!(
        doc["snapshots"]["group@1.0.0"]["dependencies"]["host"],
        "1.0.0"
    );
    for root in [
        IndependentRoot::InstalledLink,
        IndependentRoot::RetainedLink,
        IndependentRoot::RepackedPeer,
    ] {
        assert!(matches!(run(root), Err(LockfileError::Conflicts(_))));
    }
}
