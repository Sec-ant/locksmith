use super::{change, parse};
use locksmith::{ConvergeOptions, Lockfile, WorkspaceConfig, converge};
use serde_json::{Value, json};

mod contract_boundaries;
mod independent_releases;
mod ordinary_children;
mod override_order;
mod rebound_ordinary;

fn workspace(version: &str, v13: bool) -> (Lockfile, Value) {
    let root = json!({"dependencies":{"host":version,"plugin":"1.0.0"}});
    let doc = json!({
        "lockfileVersion":"13.0",
        "settings":{"dedupePeers":true,"autoInstallPeers":true,"excludeLinksFromLockfile":false},
        "projects":{
            ".":root,
            "app":{"dependencies":{"plugin":"1.0.0","host":{"specifier":"*","version":version}}},
            "tools":{"dependencies":{"reporter":"1.0.0","marker":"1.0.0",
                "bundle":{"specifier":"*","version":version}}}
        },
        "packages":{
            format!("host@{version}"):{"integrity":"sha512-host"},
            format!("color@{version}"):{"integrity":"sha512-color"},
            "marker@1.0.0":{"integrity":"sha512-marker"},
            "plugin@1.0.0":{"integrity":"sha512-plugin","peerDependencies":{
                "partner":{"specifier":"*","version":"1.0.0","with":{"host":version}}}},
            "partner@1.0.0":{"integrity":"sha512-partner","peerDependencies":{
                "host":{"specifier":"*","version":version}}},
            "reporter@1.0.0":{"integrity":"sha512-reporter","peerDependencies":{
                "marker":{"specifier":"*","version":"1.0.0"},
                "runner":{"specifier":"*","version":"1.0.0","with":{"color":version}}}},
            format!("bundle@{version}"):{"integrity":format!("sha512-bundle-{version}"),"dependencies":{
                "reporter":"1.0.0","runner":"1.0.0","marker":"1.0.0","color":version}},
            "runner@1.0.0":{"integrity":"sha512-runner","dependencies":{"paint":"1.0.0"},
                "peerDependencies":{"color":{"version":version,"below":true}}},
            "paint@1.0.0":{"integrity":"sha512-paint","peerDependencies":{
                "color":{"specifier":"*","version":version}}}
        }
    });
    let lock = parse(doc);
    if v13 {
        return (lock, root);
    }
    let mut expanded = lock.project().unwrap().clone();
    expanded["lockfileVersion"] = "9.0".into();
    (parse(expanded), root)
}

#[test]
fn mixed_workspace_recovery_reuses_an_independent_compatible_peer_in_one_call() {
    for v13 in [false, true] {
        let (base, before) = workspace("1.0.0", v13);
        let (installed, after) = workspace("2.0.0", v13);
        let config = WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
        let options = ConvergeOptions {
            configuration: Some(&config),
            ..Default::default()
        };
        let changes = [change(".", &before, &after)];
        let result = converge(&base, &installed, &changes, options).unwrap();
        let doc = result.project().unwrap();
        // The root's exact host and the app's range share one installed plugin.
        assert_eq!(
            doc["snapshots"]["plugin@1.0.0(partner@1.0.0)"]["dependencies"]["partner"],
            "1.0.0(host@2.0.0)"
        );
        // The tools workspace kept its explicit marker. Its reporter can still
        // reuse the baseline runner after the other workspaces agree on host.
        assert_eq!(
            doc["snapshots"]["reporter@1.0.0(marker@1.0.0)(runner@1.0.0)"]["dependencies"]["runner"],
            "1.0.0(color@1.0.0)"
        );
        // The installed reporter had conflicted with bundle@1's closure.
        // Its restored runner makes the tools importer's old bundle portable.
        assert_eq!(
            doc["importers"]["tools"]["dependencies"]["bundle"]["version"],
            "1.0.0"
        );
        let yaml = result.to_yaml(Default::default()).unwrap();
        let reparsed = Lockfile::parse(&yaml).unwrap();
        assert!(reparsed.documents_equal(&result), "{yaml}");
        assert!(
            converge(&base, &result, &changes, options)
                .unwrap()
                .documents_equal(&result)
        );
    }
}

#[test]
fn a_checked_install_remains_available_when_the_baseline_peer_has_different_artifact_evidence() {
    let (base, before) = workspace("1.0.0", false);
    let (installed, after) = workspace("2.0.0", false);
    let mut doc = installed.project().unwrap().clone();
    doc["packages"]["reporter@1.0.0"]["resolution"]["integrity"] = "sha512-repacked".into();
    let installed = parse(doc);
    let config = WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
    let options = ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };
    let changes = [change(".", &before, &after)];
    let result = converge(&base, &installed, &changes, options).unwrap();
    let reporter = "reporter@1.0.0(marker@1.0.0)(runner@1.0.0)";
    assert_eq!(
        result.project().unwrap()["snapshots"][reporter],
        installed.project().unwrap()["snapshots"][reporter]
    );
    assert!(
        converge(&base, &result, &changes, options)
            .unwrap()
            .documents_equal(&result)
    );
}

#[test]
fn recovering_shared_peers_respects_the_selected_orphan_policy() {
    let (base, before) = workspace("1.0.0", false);
    let (installed, after) = workspace("2.0.0", false);
    let mut original = base.project().unwrap().clone();
    original["packages"]["unused@1.0.0"] = json!({"resolution":{"integrity":"sha512-unused"}});
    original["snapshots"]["unused@1.0.0"] = json!({});
    // This orphan supplies its own host, but shares the flattened plugin
    // instance with the root. The root's edit changes that instance's partner.
    original["packages"]["retired@1.0.0"] = json!({"resolution":{"integrity":"sha512-retired"}});
    original["snapshots"]["retired@1.0.0"] = json!({"dependencies":{
        "plugin":"1.0.0(partner@1.0.0)","partner":"1.0.0(host@1.0.0)","host":"1.0.0"
    }});
    let base = parse(original);
    let config = WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
    let changes = [change(".", &before, &after)];
    for no_orphans in [false, true] {
        let options = ConvergeOptions {
            configuration: Some(&config),
            no_orphans,
            ..Default::default()
        };
        let result = converge(&base, &installed, &changes, options).unwrap();
        let doc = result.project().unwrap();
        for section in ["packages", "snapshots"] {
            assert_eq!(doc[section].get("unused@1.0.0").is_some(), !no_orphans);
        }
        assert!(doc["snapshots"].get("retired@1.0.0").is_none());
        assert!(
            converge(&base, &result, &changes, options)
                .unwrap()
                .documents_equal(&result)
        );
    }
}

#[test]
fn read_package_recovery_keeps_native_peers_and_restores_witnessed_ordinary_pins() {
    let make = |version| {
        let (lock, root) = workspace(version, false);
        let mut doc = lock.project().unwrap().clone();
        for (project, spec, pin) in [("locked", "1.0.0", "1.0.0"), ("consumer", "*", version)] {
            doc["importers"][project] =
                json!({"dependencies":{"ordinary":{"specifier":spec,"version":pin}}});
            let key = format!("ordinary@{pin}");
            doc["packages"][&key] = json!({"resolution":{"integrity":format!("sha512-{key}")}});
            doc["snapshots"][&key] = json!({});
        }
        (parse(doc), root)
    };
    let (base, before) = make("1.0.0");
    let (installed, after) = make("2.0.0");
    let config = WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
    let changes = [change(".", &before, &after)];
    let resolve = |lock| {
        locksmith::converge_in_with_read_package(
            locksmith::FileRoots {
                lockfile_dir: std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
                home_dir: None,
            },
            &base,
            lock,
            &changes,
            ConvergeOptions {
                configuration: Some(&config),
                ..Default::default()
            },
        )
        .unwrap()
    };
    let result = resolve(&installed);
    let doc = result.project().unwrap();
    assert_eq!(
        doc["snapshots"]["reporter@1.0.0(marker@1.0.0)(runner@1.0.0)"]["dependencies"]["runner"],
        "1.0.0(color@2.0.0)"
    );
    assert_eq!(
        doc["importers"]["consumer"]["dependencies"]["ordinary"]["version"],
        "1.0.0"
    );
    config
        .verify_converged_publications(&result, &base, &installed, None)
        .unwrap();
    assert!(resolve(&result).documents_equal(&result));
}

#[test]
fn a_missing_ordinary_subtree_requires_its_hook_processed_publication() {
    use locksmith::{
        FileRoots, LockfileError, RegistryMetadata, RegistryRequest, converge_in_with_read_package,
    };
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let make = |version| {
        let (lock, manifest) = workspace(version, false);
        let mut doc = lock.project().unwrap().clone();
        let release = format!("ordinary@{version}");
        doc["importers"]["consumer"] =
            json!({"dependencies":{"ordinary":{"specifier":"*","version":version}}});
        doc["packages"][&release] =
            json!({"resolution":{"integrity":integrity},"engines":{"node":">=18"}});
        doc["snapshots"][release] = json!({});
        (parse(doc), manifest)
    };
    let (base, before) = make("1.0.0");
    let (installed, after) = make("2.0.0");
    let config = WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
    let changes = [change(".", &before, &after)];
    let resolve = |registry: Option<&RegistryMetadata>| {
        converge_in_with_read_package(
            FileRoots {
                lockfile_dir: std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
                home_dir: None,
            },
            &base,
            &installed,
            &changes,
            ConvergeOptions {
                configuration: Some(&config),
                registry,
                ..Default::default()
            },
        )
    };
    let installed_pin = |out: &Lockfile| {
        out.project().unwrap()["importers"]["consumer"]["dependencies"]["ordinary"]["version"]
            .clone()
    };
    assert_eq!(installed_pin(&resolve(None).unwrap()), "2.0.0");
    let request = RegistryRequest::Manifest {
        name: "ordinary".into(),
        version: "1.0.0".into(),
    };
    assert!(
        matches!(resolve(Some(&RegistryMetadata::for_pnpmfile())), Err(LockfileError::ResolutionRequired {request:Some(r), ..}) if *r == request)
    );
    for (node, expected) in [(">=18", "1.0.0"), (">=22", "2.0.0")] {
        let mut registry = RegistryMetadata::for_pnpmfile();
        registry.insert(&request,json!({"name":"ordinary","version":"1.0.0","engines":{"node":node},"dist":{"integrity":integrity,"tarball":"https://registry.example/ordinary/-/ordinary-1.0.0.tgz"}}),"https://registry.example/",false).unwrap();
        let out = resolve(Some(&registry)).unwrap();
        assert_eq!(installed_pin(&out), expected);
        config
            .verify_converged_publications(&out, &base, &installed, Some(&registry))
            .unwrap();
    }
}

#[test]
fn two_missing_ordinary_roots_require_the_publication_of_their_shared_descendant() {
    use locksmith::{FileRoots, RegistryMetadata, RegistryRequest, converge_in_with_read_package};
    const INTEGRITY: &str = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let make = |version| {
        let (lock, root) = workspace(version, false);
        let mut doc = lock.project().unwrap().clone();
        for name in ["first-tool", "second-tool"] {
            doc["importers"][name] =
                json!({"dependencies":{name:{"specifier":"*","version":version}}});
            doc["packages"][format!("{name}@{version}")] =
                json!({"resolution":{"integrity":INTEGRITY}});
            doc["snapshots"][format!("{name}@{version}")] =
                json!({"dependencies":{"shared-leaf":version}});
        }
        doc["packages"][format!("shared-leaf@{version}")] =
            json!({"resolution":{"integrity":INTEGRITY},"engines":{"node":">=18"}});
        doc["snapshots"][format!("shared-leaf@{version}")] = json!({});
        (parse(doc), root)
    };
    let (base, before) = make("1.0.0");
    let (native, after) = make("2.0.0");
    let changes = [change(".", &before, &after)];
    let config = WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
    for (processed_node, expected) in [(">=18", "1.0.0"), (">=22", "2.0.0")] {
        let mut registry = RegistryMetadata::for_pnpmfile();
        for name in ["first-tool", "second-tool", "shared-leaf"] {
            let mut manifest = json!({"name":name,"version":"1.0.0","dist":{"integrity":INTEGRITY,"tarball":format!("https://registry.example/{name}/-/{name}-1.0.0.tgz")}});
            if name == "shared-leaf" {
                manifest["engines"] = json!({"node":processed_node});
            } else {
                manifest["dependencies"] = json!({"shared-leaf":"^1"});
            }
            registry
                .insert(
                    &RegistryRequest::Manifest {
                        name: name.into(),
                        version: "1.0.0".into(),
                    },
                    manifest,
                    "https://registry.example/",
                    false,
                )
                .unwrap();
        }
        let resolve = |installed: &Lockfile| {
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
                    registry: Some(&registry),
                    ..Default::default()
                },
            )
            .unwrap()
        };
        let output = resolve(&native);
        let doc = output.project().unwrap();
        for name in ["first-tool", "second-tool"] {
            assert_eq!(
                doc["importers"][name]["dependencies"][name]["version"],
                expected
            );
            assert_eq!(
                doc["snapshots"][format!("{name}@{expected}")]["dependencies"]["shared-leaf"],
                expected
            );
        }
        config
            .verify_converged_publications(&output, &base, &native, Some(&registry))
            .unwrap();
        assert!(resolve(&output).documents_equal(&output));
    }
}

#[test]
fn read_package_witnesses_the_first_peer_choice_in_a_valid_mixed_graph() {
    let make = |color: &str, add: bool| {
        let reporter = "reporter@1.0.0(marker@1.0.0)(runner@1.0.0)";
        let root = json!({"dependencies":{"reporter":"1.0.0","marker":"1.0.0"}});
        let mut manifest = root.clone();
        let mut doc = json!({"lockfileVersion":"9.0","settings":{"dedupePeers":true,"autoInstallPeers":true,"excludeLinksFromLockfile":false},
          "importers":{".":{"dependencies":{"reporter":{"specifier":"1.0.0","version":"1.0.0(marker@1.0.0)(runner@1.0.0)"},"marker":{"specifier":"1.0.0","version":"1.0.0"}}}},
          "packages":{"reporter@1.0.0":{"resolution":{"integrity":"sha512-reporter"},"peerDependencies":{"marker":"*","runner":"*"}},
            "marker@1.0.0":{"resolution":{"integrity":"sha512-marker"}},
            "runner@1.0.0":{"resolution":{"integrity":"sha512-runner"},"peerDependencies":{"color":"*"}},
            format!("color@{color}"):{"resolution":{"integrity":format!("sha512-color-{color}")}}},
          "snapshots":{reporter:{"dependencies":{"marker":"1.0.0","runner":format!("1.0.0(color@{color})")}},"marker@1.0.0":{},
            format!("runner@1.0.0(color@{color})"):{"dependencies":{"color":color}},format!("color@{color}"):{}}
        });
        if add {
            manifest["dependencies"]["note"] = "1.0.0".into();
            doc["importers"]["."]["dependencies"]["note"] =
                json!({"specifier":"1.0.0","version":"1.0.0"});
            doc["packages"]["note@1.0.0"] = json!({"resolution":{"integrity":"sha512-note"}});
            doc["snapshots"]["note@1.0.0"] = json!({});
        }
        (parse(doc), manifest)
    };
    let (base, before) = make("1.0.0", false);
    let (installed, after) = make("2.0.0", true);
    let config = WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
    let changes = [change(".", &before, &after)];
    let options = ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };
    let raw = converge(&base, &installed, &changes, options).unwrap();
    let key = "reporter@1.0.0(marker@1.0.0)(runner@1.0.0)";
    assert_eq!(
        raw.project().unwrap()["snapshots"][key]["dependencies"]["runner"],
        "1.0.0(color@1.0.0)"
    );
    let out = locksmith::converge_in_with_read_package(
        locksmith::FileRoots {
            lockfile_dir: std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
            home_dir: None,
        },
        &base,
        &installed,
        &changes,
        options,
    )
    .unwrap();
    assert_eq!(
        out.project().unwrap()["snapshots"][key]["dependencies"]["runner"],
        "1.0.0(color@2.0.0)"
    );
    config
        .verify_converged_publications(&out, &base, &installed, None)
        .unwrap();
}

#[test]
fn an_ordinary_release_becomes_reusable_after_its_concrete_peer_is_restored() {
    let make = |version: &str| {
        let host = format!("1.0.0(seed@{version})");
        let consumer = format!("{version}(host@1.0.0)");
        let installed = version == "2.0.0";
        let entry = format!("entry@{version}");
        let adapter = if installed { "link:local" } else { "1.0.0" };
        let backend = if installed {
            "next@2.0.0"
        } else {
            "classic@1.0.0"
        };
        let codec = format!("{version}(mode@{version})");
        let mut doc = json!({
            "lockfileVersion":"9.0",
            "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false,"dedupePeers":true},
            "importers":{".":{"dependencies":{
                "entry":{"specifier":version,"version":version},
                "host":{"specifier":"1.0.0","version":host},
                "seed":{"specifier":"*","version":version}
            }},"local":{}},
            "packages":{
                backend:{"resolution":{"integrity":"sha512-backend"}},
                format!("mode@{version}"):{"resolution":{"integrity":"sha512-mode"}},
                format!("codec@{version}"):{"resolution":{"integrity":"sha512-codec"},"peerDependencies":{"mode":"*"}},
                entry.clone():{"resolution":{"integrity":"sha512-entry"}},
                "parent@1.0.0":{"resolution":{"integrity":"sha512-parent"}},
                "consumer@1.0.0":{"resolution":{"integrity":"sha512-consumer1"},"peerDependencies":{"host":"1"}},
                "consumer@2.0.0":{"resolution":{"integrity":"sha512-consumer2"},"peerDependencies":{"host":"1"}},
                "host@1.0.0":{"resolution":{"integrity":"sha512-host"},"peerDependencies":{"seed":"*"}},
                format!("seed@{version}"):{"resolution":{"integrity":"sha512-seed"}}
            },
            "snapshots":{
                entry.clone():{"dependencies":{"parent":"1.0.0","mode":version}},
                backend:{},format!("mode@{version}"):{},
                format!("codec@{codec}"):{"dependencies":{"mode":version}},
                "parent@1.0.0":{"dependencies":{"adapter":adapter,"backend":backend,"codec":codec,"consumer":consumer},"transitivePeerDependencies":["host","seed"]},
                format!("consumer@{consumer}"):{"dependencies":{"host":host},"transitivePeerDependencies":["seed"]},
                format!("host@{host}"):{"dependencies":{"seed":version}},
                format!("seed@{version}"): {}
            }
        });
        if !installed {
            doc["packages"]["adapter@1.0.0"] = json!({"resolution":{"integrity":"sha512-adapter"}});
            doc["snapshots"]["adapter@1.0.0"] = json!({});
            doc["snapshots"][&entry]["dependencies"]["observer"] = "1.0.0".into();
            doc["packages"]["observer@1.0.0"] =
                json!({"resolution":{"integrity":"sha512-observer"}});
            doc["snapshots"]["observer@1.0.0"] =
                json!({"dependencies":{"consumer":"2.0.0(host@1.0.0)"}});
            doc["snapshots"]["consumer@2.0.0(host@1.0.0)"] =
                doc["snapshots"]["consumer@1.0.0(host@1.0.0)"].clone();
        }
        (
            parse(doc),
            json!({"dependencies":{"entry":version,"host":"1.0.0","seed":"*"}}),
        )
    };
    let (base, before) = make("1.0.0");
    let (candidate, after) = make("2.0.0");
    let config = WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
    let options = ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };
    let changes = [change(".", &before, &after)];
    let result = converge(&base, &candidate, &changes, options).unwrap();
    let children = &result.project().unwrap()["snapshots"]["parent@1.0.0"]["dependencies"];
    assert_eq!(children["consumer"], "1.0.0(host@1.0.0)");
    assert_eq!(children["adapter"], "link:local");
    assert_eq!(children["backend"], "next@2.0.0");
    assert_eq!(children["codec"], "2.0.0(mode@2.0.0)");
    assert!(
        converge(&base, &result, &changes, options)
            .unwrap()
            .documents_equal(&result)
    );
}

fn shared_reader(host: &str, installed: bool, integrity: &str) -> Lockfile {
    let dep = json!({"group":{"specifier":"1.0.0","version":"1.0.0"}});
    let reader = format!("1.0.0(host@{host})");
    parse(json!({
        "lockfileVersion":"9.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
        "importers":{".":{},"stable":{"dependencies":dep},
            "new":if installed {json!({"dependencies":dep})} else {json!({})}},
        "packages":{"group@1.0.0":{"resolution":{"integrity":"sha512-group"}},
            "reader@1.0.0":{"resolution":{"integrity":integrity},"peerDependencies":{"host":"^2"}},
            format!("host@{host}"):{"resolution":{"integrity":"sha512-host"}}},
        "snapshots":{"group@1.0.0":{"dependencies":{"host":host,"reader":reader}},
            format!("reader@{reader}"):{"dependencies":{"host":host}},format!("host@{host}"):{}}
    }))
}

#[test]
fn a_shared_group_keeps_an_installed_peer_that_its_adopted_importer_requires() {
    let base = shared_reader("1.0.0", false, "sha512-reader");
    let before = json!({});
    let after = json!({"dependencies":{"group":"1.0.0"}});
    let changes = [change("new", &before, &after)];
    let config = WorkspaceConfig::default();
    let options = ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };
    let native = shared_reader("2.0.0", true, "sha512-reader");
    let result = converge(&base, &native, &changes, options).unwrap();
    assert_eq!(
        result.project().unwrap()["snapshots"]["group@1.0.0"]["dependencies"]["host"],
        "2.0.0"
    );
    assert!(result.documents_equal(&converge(&base, &result, &changes, options).unwrap()));
    // Keeping an unrelated workspace's earlier release must not also switch
    // the optional peer it actually installed.
    let separate_consumer = |lock: &Lockfile, v: &str| {
        let mut doc = lock.project().unwrap().clone();
        let renderer = format!("1.0.0(palette@{v})");
        doc["importers"]["tools"] = json!({"dependencies":{"view":{"specifier":"*","version":v}}});
        doc["packages"][format!("view@{v}")] =
            json!({"resolution":{"integrity":format!("sha512-view-{v}")}});
        doc["snapshots"][format!("view@{v}")] =
            json!({"dependencies":{"renderer":renderer,"palette":v}});
        doc["packages"]["renderer@1.0.0"] = json!({
            "resolution":{"integrity":"sha512-renderer"},
            "peerDependencies":{"palette":"*"},"peerDependenciesMeta":{"palette":{"optional":true}}
        });
        doc["packages"][format!("palette@{v}")] =
            json!({"resolution":{"integrity":format!("sha512-palette-{v}")}});
        doc["snapshots"][format!("renderer@{renderer}")] = json!({"dependencies":{"palette":v}});
        doc["snapshots"][format!("palette@{v}")] = json!({});
        doc["importers"]["anchor"] = json!({"dependencies":{"renderer":{"specifier":"1.0.0","version":"1.0.0(palette@2.0.0)"}}});
        doc["snapshots"]["renderer@1.0.0(palette@2.0.0)"] =
            json!({"dependencies":{"palette":"2.0.0"}});
        doc["packages"]["palette@2.0.0"] =
            json!({"resolution":{"integrity":"sha512-palette-2.0.0"}});
        doc["snapshots"]["palette@2.0.0"] = json!({});
        parse(doc)
    };
    let before_tools = separate_consumer(&base, "1.0.0");
    let native_tools = separate_consumer(&native, "2.0.0");
    assert!(matches!(
        converge(&before_tools, &native_tools, &changes, options),
        Err(locksmith::LockfileError::Conflicts(_))
    ));
    // Without a second native consumer, the optional palette may move within
    // its range. The earlier view's additional plain dependency imposes no peer.
    let [mut earlier, mut later] =
        [&before_tools, &native_tools].map(|l| l.project().unwrap().clone());
    for doc in [&mut earlier, &mut later] {
        doc["importers"].as_object_mut().unwrap().remove("anchor");
    }
    earlier["packages"]["formatter@1.0.0"] = json!({"resolution":{"integrity":"sha512-formatter"}});
    earlier["snapshots"]["formatter@1.0.0"] = json!({});
    earlier["snapshots"]["view@1.0.0"]["dependencies"]["formatter"] = "1.0.0".into();
    let mut unresolved_formatter = earlier.clone();
    unresolved_formatter["packages"]["formatter@1.0.0"]["peerDependencies"] =
        json!({"engine":"^3"});
    let mut lost_palette = earlier.clone();
    lost_palette["snapshots"]["view@1.0.0"]["dependencies"]["renderer"] = "1.0.0".into();
    lost_palette["snapshots"]["renderer@1.0.0"] = json!({});
    // A different concrete provider needs a range witness on both sides.
    for range in ["^2", "^1", "native-alpha || ^1"] {
        let [mut previous, mut installed] = [earlier.clone(), later.clone()];
        for doc in [&mut previous, &mut installed] {
            doc["packages"]["renderer@1.0.0"]["peerDependencies"]["palette"] = range.into();
        }
        assert!(
            matches!(
                converge(&parse(previous), &parse(installed), &changes, options),
                Err(locksmith::LockfileError::Conflicts(_))
            ),
            "switching the installed palette@2 to palette@1 for {range}"
        );
    }
    let later = parse(later);
    assert!(matches!(
        converge(&parse(lost_palette), &later, &changes, options),
        Err(locksmith::LockfileError::Conflicts(_))
    ));
    assert!(matches!(
        converge(&parse(unresolved_formatter), &later, &changes, options),
        Err(locksmith::LockfileError::Conflicts(_))
    ));
    let independent = converge(&parse(earlier), &later, &changes, options).unwrap();
    assert_eq!(
        independent.project().unwrap()["importers"]["tools"]["dependencies"]["view"]["version"],
        "1.0.0"
    );
    assert_eq!(
        independent.project().unwrap()["snapshots"]["view@1.0.0"]["dependencies"]["formatter"],
        "1.0.0"
    );
    // A peer-qualified root may look portable when neither importer provides
    // its optional peer directly. Keep the concrete provider selected by pnpm.
    let add_compiler = |lock: &Lockfile, bundler: bool| {
        let mut doc = lock.project().unwrap().clone();
        let compiler = if bundler {
            "1.0.0(bundler@2.0.0)"
        } else {
            "1.0.0"
        };
        doc["importers"]["build"] =
            json!({"devDependencies":{"compiler":{"specifier":"1.0.0","version":compiler}}});
        doc["packages"]["compiler@1.0.0"] = json!({"resolution":{"integrity":"sha512-compiler"},
            "peerDependencies":{"bundler":"*"},"peerDependenciesMeta":{"bundler":{"optional":true}}});
        doc["snapshots"][format!("compiler@{compiler}")] = if bundler {
            json!({"dependencies":{"bundler":"2.0.0"}})
        } else {
            json!({})
        };
        if bundler {
            doc["packages"]["bundler@2.0.0"] = json!({"resolution":{"integrity":"sha512-bundler"}});
            doc["snapshots"]["bundler@2.0.0"] = json!({});
        }
        parse(doc)
    };
    let with_bundler = add_compiler(&native, true);
    let root_result = converge(
        &add_compiler(&base, false),
        &with_bundler,
        &changes,
        options,
    )
    .unwrap();
    assert_eq!(
        root_result.project().unwrap()["importers"]["build"],
        with_bundler.project().unwrap()["importers"]["build"]
    );
    // A republished reader cannot witness the requirements of the old artifact.
    let repacked = shared_reader("2.0.0", true, "sha512-repacked");
    assert!(matches!(
        converge(&base, &repacked, &changes, options),
        Err(locksmith::LockfileError::Conflicts(_))
    ));
}

#[test]
fn native_recovery_preserves_v13_inherited_peer_bindings_and_workspace_links() {
    let make = |host: &str, adopted: bool| {
        let root = json!({"dependencies":{"group":"1.0.0"}});
        parse(json!({
            "lockfileVersion":"13.0",
            "settings":{"dedupePeers":true,"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "projects":{".":{},"stable":root,"new":if adopted {root.clone()} else {json!({})},
                "linked":{"dependencies":{"member":{"specifier":"workspace:*","version":"link:../member"}}},"member":{}},
            "packages":{
                "group@1.0.0":{"integrity":"sha512-group","dependencies":{"bridge":"1.0.0","host":host}},
                "bridge@1.0.0":{"integrity":"sha512-bridge","dependencies":{"reader":"1.0.0"},
                    "peerDependencies":{"host":{"version":host,"below":true}}},
                "reader@1.0.0":{"integrity":"sha512-reader","peerDependencies":{"host":{"specifier":"^2","version":host},
                    "missing":{"specifier":"^1","optional":true}}},
                format!("host@{host}"):{"integrity":"sha512-host"}
            }
        }))
    };
    let base = make("1.0.0", false);
    let native = make("2.0.0", true);
    let before = json!({});
    let after = json!({"dependencies":{"group":"1.0.0"}});
    let config = WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
    let options = ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };
    let changes = [change("new", &before, &after)];
    let result = converge(&base, &native, &changes, options).unwrap();
    assert_eq!(
        result.project().unwrap()["snapshots"]["group@1.0.0"]["dependencies"]["host"],
        "2.0.0"
    );
    let yaml = result.to_yaml(Default::default()).unwrap();
    assert!(Lockfile::parse(&yaml).unwrap().documents_equal(&result));
    assert!(
        converge(&base, &result, &changes, options)
            .unwrap()
            .documents_equal(&result)
    );
}

#[test]
fn a_peer_supplied_from_a_directory_can_witness_recovery_only_with_its_manifest_version() {
    let baseline = shared_reader("1.0.0", false, "sha512-reader");
    let mut base = baseline.project().unwrap().clone();
    base["importers"]["local-host"] = json!({});
    let base = parse(base);
    // pnpm records the directory locator without a package version.
    let native = shared_reader("2.0.0", true, "sha512-reader");
    let mut installed = native.project().unwrap().clone();
    installed["importers"]["local-host"] = json!({});
    installed["packages"]
        .as_object_mut()
        .unwrap()
        .remove("host@2.0.0");
    installed["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("host@2.0.0");
    installed["packages"]["host@file:local-host"] =
        json!({"resolution":{"type":"directory","directory":"local-host"}});
    installed["snapshots"]["host@file:local-host"] = json!({});
    installed["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("reader@1.0.0(host@2.0.0)");
    installed["snapshots"]["reader@1.0.0(host@file:local-host)"] =
        json!({"dependencies":{"host":"file:local-host"}});
    installed["snapshots"]["group@1.0.0"]["dependencies"] =
        json!({"host":"file:local-host","reader":"1.0.0(host@file:local-host)"});
    let native = parse(installed);
    let empty = json!({});
    let added = json!({"dependencies":{"group":"1.0.0"}});
    let config = WorkspaceConfig::default();
    let options = ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };
    let changes = [change("new", &empty, &added)];
    assert!(converge(&base, &native, &changes, options).is_err());
    let manifest = json!({"name":"host","version":"2.0.0"});
    let known = [
        change("new", &empty, &added),
        change("local-host", &manifest, &manifest),
    ];
    let result = converge(&base, &native, &known, options).unwrap();
    assert_eq!(
        result.project().unwrap()["snapshots"]["group@1.0.0"]["dependencies"]["host"],
        "file:local-host"
    );
}
