use super::{change, lock, parse};
use locksmith::{LockfileError, converge};
use serde_json::json;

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
fn a_retained_child_can_follow_its_inherited_peer_while_a_local_scope_keeps_its_own() {
    let workspace = |host: &str, child: &str| {
        let runner = format!("1.0.0(host@{host})");
        let parent = format!("1.0.0(host@{host})(runner@{runner})");
        let child_pin = format!("{child}(runner@{runner})");
        let local_runner = "1.0.0(host@3.0.0)";
        let local_child = format!("1.0.0(runner@{local_runner})");
        let pin = |specifier: &str, version: &str| json!({"specifier":specifier,"version":version});
        let mut doc = lock(
            json!({".":{"dependencies":{
                "host":pin(host, host), "runner":pin("1.0.0", &runner), "parent":pin("1.0.0", &parent)
            }}}),
            json!({
                format!("host@{host}"): {},
                format!("runner@{runner}"): {"dependencies":{"host":host}},
                format!("parent@{parent}"): {"dependencies":{"host":host,"runner":runner,"child":child_pin,"sandbox":"1.0.0"}},
                format!("child@{child_pin}"): {"dependencies":{"runner":runner}},
                "sandbox@1.0.0": {"dependencies":{"host":"3.0.0","runner":local_runner,"child":local_child}},
                "host@3.0.0": {},
                format!("runner@{local_runner}"): {"dependencies":{"host":"3.0.0"}},
                format!("child@{local_child}"): {"dependencies":{"runner":local_runner}}
            }),
        )
        .project()
        .unwrap()
        .clone();
        doc["packages"]["parent@1.0.0"]["peerDependencies"] = json!({"host":"*","runner":"*"});
        doc["packages"]["runner@1.0.0"]["peerDependencies"] = json!({"host":"*"});
        for release in ["1.0.0", child] {
            doc["packages"][format!("child@{release}")]["peerDependencies"] = json!({"runner":"*"});
        }
        parse(doc)
    };
    let manifest =
        |host: &str| json!({"dependencies":{"host":host,"parent":"1.0.0","runner":"1.0.0"}});
    // The fresh install upgraded the ordinary child incidentally. Its retained
    // release can use the same runner as its parent after the host edit. The
    // sandbox owns a separate host and keeps both of its original instances.
    let output = converge(
        &workspace("1.0.0", "1.0.0"),
        &workspace("2.0.0", "1.1.0"),
        &[change(".", &manifest("1.0.0"), &manifest("2.0.0"))],
        Default::default(),
    )
    .unwrap();
    assert_eq!(output.project(), workspace("2.0.0", "1.0.0").project());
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

#[test]
fn a_sibling_that_initially_shares_an_importer_pin_keeps_its_own_instance() {
    let install = |host: &str, local_host: &str, color: &str| {
        let release = "1.0.0";
        let plugin = |host: &str| format!("{release}(host@{host})");
        let root = plugin(host);
        let local = plugin(local_host);
        let bridge = format!("{release}(color@{color})(plugin@{local})");
        let observer = format!("{release}(bridge@{bridge})");
        let layer = format!("{release}(color@{color})");
        let deps = json!({"color":color,"host":host,"plugin":release,"layer":release});
        let mut doc = json!({
            "lockfileVersion":"9.0",
            "importers":{".":{"dependencies":{}}},
            "packages":{
                "plugin@1.0.0":{"peerDependencies":{"host":"*"}},
                "bridge@1.0.0":{"peerDependencies":{"color":"*","plugin":"*"}},
                "observer@1.0.0":{"peerDependencies":{"bridge":"*"}},
                "layer@1.0.0":{},
                (format!("host@{host}")):{},
                (format!("host@{local_host}")):{},
                (format!("color@{color}")):{}
            },
            "snapshots":{
                (format!("host@{host}")):{},
                (format!("host@{local_host}")):{},
                (format!("color@{color}")):{},
                (format!("plugin@{root}")):{"dependencies":{"host":host}},
                (format!("plugin@{local}")):{"dependencies":{"host":local_host}},
                (format!("bridge@{bridge}")):{"dependencies":{"color":color,"plugin":local}},
                (format!("observer@{observer}")):{"dependencies":{"bridge":bridge}},
                (format!("layer@{layer}")):{"dependencies":{"host":local_host,"plugin":local,"bridge":bridge,"observer":observer},"transitivePeerDependencies":["color"]}
            }
        });
        for (name, reference) in [
            ("color", color),
            ("host", host),
            ("plugin", &root),
            ("layer", &layer),
        ] {
            doc["importers"]["."]["dependencies"][name] =
                json!({"specifier":deps[name],"version":reference});
        }
        for (key, package) in doc["packages"].as_object_mut().unwrap() {
            package["resolution"] = json!({"integrity":format!("sha512-{key}")});
        }
        (parse(doc), json!({"dependencies":deps}))
    };

    // Fresh resolution can drift the ordinary local host, while convergence
    // retains its 1.0.0 pin. Explicitly changing the workspace host separates
    // the provider roles even when input graphs happen to share their pins.
    for (old_root, fresh_local) in [
        ("1.0.0", "1.1.0"), // Both native graphs happen to share the pin.
        ("1.0.0", "1.2.0"), // Only the baseline shares it.
        ("1.2.0", "1.1.0"), // Only the witness shares it.
        ("1.0.0", "1.0.0"), // The installed local pin does not change.
    ] {
        let (base, before) = install(old_root, "1.0.0", "1.0.0");
        let (fresh, after) = install("1.1.0", fresh_local, "1.1.0");
        let (expected, _) = install("1.1.0", "1.0.0", "1.1.0");
        let out = converge(
            &base,
            &fresh,
            &[change(".", &before, &after)],
            Default::default(),
        )
        .unwrap();
        assert_eq!(
            out.project(),
            expected.project(),
            "{old_root}, {fresh_local}"
        );
    }
}

#[test]
fn required_peer_metadata_needs_the_same_preexisting_entry_on_its_artifact() {
    use locksmith::{
        ConvergeOptions, Lockfile, LockfileError, RegistryMetadata, RegistryRequest,
        WorkspaceConfig, converge,
    };
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let before = json!({"host>leaf:prod":"2.0.0"});
    let after = json!({"host>leaf:peer":"^1"});
    let config = |rules| {
        WorkspaceConfig::from_pnpm_version(&json!({"overrides":rules}), &"12.29.0".parse().unwrap())
            .unwrap()
    };
    let old_config = config(&before);
    let new_config = config(&after);
    let make = |rules: &serde_json::Value, provided: Option<bool>| {
        let mut pkg =
            json!({"resolution":{"integrity":integrity},"peerDependencies":{"leaf":"^1"}});
        if let Some(flag) = provided {
            pkg["peerDependenciesMeta"]["leaf"] = json!({"optional":flag});
        }
        Lockfile::parse(&json!({"lockfileVersion":"9.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},"overrides":rules,
            "importers":{".":{"dependencies":{"host":{"specifier":"5.0.0","version":"5.0.0(leaf@1.0.0)"},"leaf":{"specifier":"1.0.0","version":"1.0.0"}}}},
            "packages":{"host@5.0.0":pkg,"leaf@1.0.0":{"resolution":{}}},"snapshots":{"host@5.0.0(leaf@1.0.0)":{"dependencies":{"leaf":"1.0.0"}},"leaf@1.0.0":{}}}).to_string()).unwrap()
    };
    for authored in [None, Some(false), Some(true)] {
        let mut publication = json!({"name":"host","version":"5.0.0","peerDependencies":{"leaf":"^1"},"dist":{"integrity":integrity,"tarball":"https://registry.example/host/-/host-5.0.0.tgz"}});
        if let Some(flag) = authored {
            publication["peerDependenciesMeta"]["leaf"] = json!({"optional":flag});
        }
        let mut evidence = RegistryMetadata::default();
        evidence
            .insert(
                &RegistryRequest::Manifest {
                    name: "host".into(),
                    version: "5.0.0".into(),
                },
                publication,
                "https://registry.example/",
                false,
            )
            .unwrap();
        let options = ConvergeOptions {
            configuration: Some(&new_config),
            baseline_configuration: Some(&old_config),
            registry: Some(&evidence),
            ..Default::default()
        };
        let native = authored.filter(|flag| *flag);
        for (prior, current, admits) in [
            (native, native, true),
            (None, Some(false), false),
            (Some(false), Some(false), native.is_none()),
        ] {
            let base = make(&before, prior);
            let candidate = make(&after, current);
            let merged = converge(&base, &candidate, &[], options);
            if admits {
                let result = merged.unwrap();
                assert_eq!(
                    result.project().unwrap()["packages"]["host@5.0.0"],
                    candidate.project().unwrap()["packages"]["host@5.0.0"]
                );
            } else {
                assert!(matches!(
                    merged,
                    Err(LockfileError::ResolutionRequired { .. })
                ));
            }
        }
    }
}
