use super::{cfg, lock};
use locksmith::{
    Lockfile, LockfileError, MergeContext, MergeTarget, PeerRules, WorkspaceConfig, inspect_peers,
    merge,
};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn final_catalog_decides_the_pin_and_new_consumers_use_that_pin() {
    let make = |version: u8, consumer: bool| {
        let mut data = lock(version, 1, false).project().unwrap().clone();
        data["catalogs"] = json!({"default":{"a":{"specifier":format!("{version}.0.0"),"version":format!("{version}.0.0")}}});
        data["importers"]["."]["dependencies"]["a"]["specifier"] = json!("catalog:");
        if consumer {
            data["importers"]["consumer"] = json!({"dependencies":{"a":{"specifier":"catalog:","version":format!("{version}.0.0")}}});
        }
        Lockfile::parse(&data.to_string()).unwrap()
    };
    let base = make(1, false);
    let ours = make(2, false);
    let theirs = make(1, true);
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"dependencies":{"a":"catalog:","b":"*","lib":"1.0.0"}}),
        ),
        ("consumer".into(), json!({"dependencies":{"a":"catalog:"}})),
    ]);
    let old = json!({"catalog":{"a":"1.0.0"}});
    let new = json!({"catalog":{"a":"2.0.0"}});
    let patches = BTreeMap::new();
    let normalized_old = cfg(&old);
    let normalized_new = cfg(&new);
    let context = MergeContext {
        target: MergeTarget::Theirs,
        manifests: &manifests,
        configurations: [&normalized_old, &normalized_new, &normalized_old],
        configuration: &normalized_new,
        patches: &patches,
        registry: None,
    };
    let result = merge(&base, &ours, &theirs, Some(&context)).unwrap();
    result
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    for id in [".", "consumer"] {
        assert_eq!(
            result.project().unwrap()["importers"][id]["dependencies"]["a"]["version"],
            "2.0.0"
        );
    }
}

#[test]
fn a_catalog_url_selects_the_package_and_snapshot_from_a_matching_side() {
    let url = "https://registry.example/tool.tgz";
    let key = format!("tool@{url}");
    let make = |version: &str, child: &str| {
        let doc = json!({"lockfileVersion":"9.0","catalogs":{"default":{"tool":{"specifier":url,"version":"2.0.0"}}},
            "importers":{".":{"dependencies":{"tool":{"specifier":"catalog:","version":url}}}},
            "packages":{&key:{"resolution":{"tarball":url},"version":version},format!("child@{child}"):{"resolution":{}}},
            "snapshots":{&key:{"dependencies":{"child":child}},format!("child@{child}"): {}}});
        Lockfile::parse(&doc.to_string()).unwrap()
    };
    let stale = make("1.0.0", "1.0.0");
    let current = make("2.0.0", "2.0.0");
    let config = cfg(&json!({"catalog":{"tool":url}}));
    let context = MergeContext {
        target: MergeTarget::Ours,
        manifests: &BTreeMap::from([(".".into(), json!({"dependencies":{"tool":"catalog:"}}))]),
        configurations: [&config; 3],
        configuration: &config,
        patches: &BTreeMap::new(),
        registry: None,
    };
    let result = merge(&stale, &stale, &current, Some(&context)).unwrap();
    assert_eq!(
        result.project().unwrap()["packages"][&key]["version"],
        "2.0.0"
    );
    assert_eq!(
        result.project().unwrap()["snapshots"][&key]["dependencies"]["child"],
        "2.0.0"
    );
    assert!(merge(&stale, &stale, &stale, Some(&context)).is_err());
}

#[test]
fn new_catalog_alias_uses_an_already_locked_package() {
    let input = lock(1, 1, false);
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"alias":"catalog:"}}))]);
    let before = json!({});
    let after = json!({"catalog":{"alias":"npm:a@1.0.0"}});
    let patches = BTreeMap::new();
    let normalized_before = cfg(&before);
    let normalized_after = cfg(&after);
    let context = MergeContext {
        target: MergeTarget::Theirs,
        manifests: &manifests,
        configurations: [&normalized_before; 3],
        configuration: &normalized_after,
        patches: &patches,
        registry: None,
    };
    let output = merge(&input, &input, &input, Some(&context)).unwrap();
    output
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    assert_eq!(
        output.project().unwrap()["importers"]["."]["dependencies"]["alias"]["version"],
        "a@1.0.0"
    );
    assert_eq!(
        output.project().unwrap()["catalogs"]["default"]["alias"]["version"],
        "1.0.0"
    );
}

#[test]
fn workspace_protocol_with_whitespace_retains_the_existing_link() {
    let mut data = lock(1, 1, false).project().unwrap().clone();
    data["importers"]["."]["dependencies"]["local"] =
        json!({"specifier":"workspace: *","version":"link:packages/local"});
    data["importers"]["packages/local"] = json!({});
    let input = Lockfile::parse(&data.to_string()).unwrap();
    let manifests = BTreeMap::from([
        (".".into(), json!({"dependencies":{"local":"workspace: *"}})),
        ("packages/local".into(), json!({"name":"local"})),
    ]);
    let config = json!({});
    let patches = BTreeMap::new();
    let normalized_config = cfg(&config);
    let context = MergeContext {
        target: MergeTarget::Theirs,
        manifests: &manifests,
        configurations: [&normalized_config; 3],
        configuration: &normalized_config,
        patches: &patches,
        registry: None,
    };
    let output = merge(&input, &input, &input, Some(&context)).unwrap();
    assert_eq!(
        output.project().unwrap()["importers"]["."]["dependencies"]["local"]["version"],
        "link:packages/local"
    );
}

#[test]
fn linked_peers_keep_root_relative_edges_when_workspace_paths_change() {
    use sha2::{Digest, Sha256};
    for hashed in [false, true] {
        let suffix = |path: &str, b: u8| {
            let text = format!("b@{b}.0.0)(provider@{}", path.replace('/', "+"));
            if hashed {
                let hash: String = Sha256::digest(text.as_bytes())[..16]
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect();
                format!("({hash})")
            } else {
                format!("({text})")
            }
        };
        let make = |path: &str, b: u8| {
            let peers = suffix(path, b);
            Lockfile::parse(&json!({
                "lockfileVersion":"9.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
                "importers":{
                    ".":{},path:{},
                    "packages/app":{"dependencies":{
                        "provider":{"specifier":"workspace:*","version":format!("link:../{}", path.strip_prefix("packages/").unwrap())},
                        "b":{"specifier":format!("{b}.0.0"),"version":format!("{b}.0.0")},
                        "wrapper":{"specifier":"1.0.0","version":format!("1.0.0{peers}")}
                    }}
                },
                "packages":{
                    format!("b@{b}.0.0"):{"resolution":{"integrity":"sha512-b"}},
                    "wrapper@1.0.0":{"resolution":{"integrity":"sha512-wrapper"}},
                    "lib@1.0.0":{"resolution":{"integrity":"sha512-lib"},"peerDependencies":{"provider":"^1","b":"*"}}
                },
                "snapshots":{
                    format!("b@{b}.0.0"): {},
                    format!("wrapper@1.0.0{peers}"):{"dependencies":{"lib":format!("1.0.0{peers}")},"transitivePeerDependencies":["b","provider"]},
                    format!("lib@1.0.0{peers}"):{"dependencies":{"provider":format!("link:{path}"),"b":format!("{b}.0.0")}}
                }
            }).to_string()).unwrap()
        };
        let old = "packages/old";
        let new = "packages/@scope/new";
        let manifests = BTreeMap::from([
            (".".into(), json!({"private":true})),
            (new.into(), json!({"name":"provider","version":"1.0.0"})),
            (
                "packages/app".into(),
                json!({"dependencies":{"provider":"workspace:*","b":"2.0.0","wrapper":"1.0.0"}}),
            ),
        ]);
        let config = cfg(&json!({}));
        let output = merge(
            &make(old, 1),
            &make(old, 2),
            &make(new, 1),
            Some(&MergeContext {
                target: MergeTarget::Theirs,
                manifests: &manifests,
                configurations: [&config; 3],
                configuration: &config,
                patches: &BTreeMap::new(),
                registry: None,
            }),
        )
        .unwrap();
        output
            .validate(locksmith::ValidateOptions::default())
            .unwrap();
        assert_eq!(output.project(), make(new, 2).project());
        assert!(inspect_peers(&output, &PeerRules::default(), Some(&manifests)).is_empty());
        let issues = inspect_peers(&output, &PeerRules::default(), None);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].peer, "provider");
        let mut incompatible = manifests.clone();
        incompatible.get_mut(new).unwrap()["version"] = json!("2.0.0");
        let issues = inspect_peers(&output, &PeerRules::default(), Some(&incompatible));
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].wanted, "^1");
        let rules = PeerRules {
            allowed_versions: vec![("provider".into(), "^2".into())],
            ..PeerRules::default()
        };
        assert!(inspect_peers(&output, &rules, Some(&incompatible)).is_empty());
        let symmetric =
            locksmith::merge(&make(old, 1), &make(old, 2), &make(new, 1), None).unwrap();
        assert_eq!(symmetric.project(), make(new, 2).project());
    }
}

#[test]
fn new_workspace_links_are_derived_from_final_manifests() {
    let input = lock(1, 1, false);
    let manifests = BTreeMap::from([
        (".".into(), json!({})),
        (
            "apps/app".into(),
            json!({"name":"app","dependencies":{"alias":"workspace:@local/lib@^1"}}),
        ),
        (
            "packages/lib".into(),
            json!({"name":"@local/lib","version":"1.0.0","dependencies":{"a":"1.0.0"}}),
        ),
    ]);
    let config = json!({});
    let patches = BTreeMap::new();
    let output = merge(
        &input,
        &input,
        &input,
        Some(&MergeContext {
            target: MergeTarget::Theirs,
            manifests: &manifests,
            configurations: [&cfg(&config); 3],
            configuration: &cfg(&config),
            patches: &patches,
            registry: None,
        }),
    )
    .unwrap();
    assert_eq!(
        output.project().unwrap()["importers"]["apps/app"]["dependencies"]["alias"]["version"],
        "link:../../packages/lib"
    );
    output
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
}

#[test]
fn existing_workspace_links_must_satisfy_the_final_workspace_version() {
    let value = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"lib":{"specifier":"workspace:^1","version":"link:lib"}}},"lib":{}}});
    let input = Lockfile::parse(&value.to_string()).unwrap();
    let manifests = BTreeMap::from([
        (".".into(), json!({"dependencies":{"lib":"workspace:^1"}})),
        ("lib".into(), json!({"name":"lib","version":"2.0.0"})),
    ]);
    let config = json!({});
    let patches = BTreeMap::new();
    assert!(
        matches!(merge(&input,&input,&input,Some(&MergeContext{registry:None,target:MergeTarget::Theirs,manifests:&manifests,configurations:[&cfg(&config);3],configuration:&cfg(&config),patches:&patches})),Err(LockfileError::ResolutionRequired{path,..}) if path==["importers",".","dependencies","lib"])
    );
}

#[test]
fn workspace_ambiguity_applies_only_to_the_selected_version() {
    let input =
        Lockfile::parse("lockfileVersion: '9.0'\nimporters: {'.': {}, a: {}, b: {}, c: {}}")
            .unwrap();
    let select = |runner: &str, request: &str, versions: [&str; 3]| {
        let config =
            WorkspaceConfig::from_pnpm_version(&json!({}), &runner.parse().unwrap()).unwrap();
        let mut manifests = BTreeMap::from([(
            ".".into(),
            json!({"dependencies":{"choice":format!("workspace:{request}")}}),
        )]);
        for (id, version) in ["a", "b", "c"].into_iter().zip(versions) {
            manifests.insert(id.to_string(), json!({"name":"lib","version":version}));
        }
        let ctx = MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&config; 3],
            configuration: &config,
            patches: &BTreeMap::new(),
            registry: None,
        };
        merge(&input, &input, &input, Some(&ctx))
    };
    for (spec, mut versions, winner) in [
        ("lib@^1", ["1.0.0", "1.2.0", "2.0.0"], "1.2.0"),
        ("lib@^1", ["1.0.0", "2.0.0", "2.0.0"], "1.0.0"),
        ("lib@*", ["1.0.0", "1.0.0", "2.0.0-beta.1"], "2.0.0-beta.1"),
        ("lib@*", ["daily", "nightly", "alpha"], "nightly"),
        // UTF-16 orders the surrogate pair before the private-use character.
        ("lib@*", ["\u{10000}", "\u{e000}", "z"], "\u{e000}"),
        ("lib@nightly", ["nightly", "1.0.0", "nightly"], "1.0.0"),
        ("lib@nightly", ["nightly", "daily", "weekly"], "weekly"),
        ("lib@*", ["*", "1.0.0", "*"], "1.0.0"),
        ("lib@x", ["x", "1.0.0", "2.0.0-beta.1"], "2.0.0-beta.1"),
        ("lib@v1.0.0", ["v1.0.0", "1.0.0", "2.0.0"], "1.0.0"),
        (
            "lib@v1.0.9007199254740991",
            ["v1.0.9007199254740991", "1.0.0", "2.0.0"],
            "v1.0.9007199254740991",
        ),
        (
            "lib@v1.0.9007199254740991",
            ["v1.0.9007199254740991", "1.0.9007199254740991", "2.0.0"],
            "1.0.9007199254740991",
        ),
        ("lib@1.0.0+b", ["1.0.0+b", "1.0.0", "1.0.0+a"], "1.0.0"),
        ("lib@^1", ["1.0.0+b", "1.0.0+a", "2.0.0"], "1.0.0+a"),
        ("lib@1", ["1", "1.2.0", "2.0.0"], "1"),
    ] {
        // Assign the winning version to each directory in turn.
        for _ in 0..versions.len() {
            let index = versions.iter().position(|v| *v == winner).unwrap();
            let lock = select("12.31.0", spec, versions).unwrap();
            assert_eq!(
                lock.project().unwrap()["importers"]["."]["dependencies"]["choice"]["version"],
                ["link:a", "link:b", "link:c"][index],
                "{spec} with {versions:?}"
            );
            versions.rotate_left(1);
        }
    }
    let native = select("12.29.0", "lib@v1.0.0", ["v1.0.0", "1.0.0", "2.0.0"]).unwrap();
    assert_eq!(
        native.project().unwrap()["importers"]["."]["dependencies"]["choice"]["version"],
        "link:b"
    );
    let by_path = select("12.31.0", "./b", ["1.0.0", "1.0.0", "2.0.0"]).unwrap();
    assert_eq!(
        by_path.project().unwrap()["importers"]["."]["dependencies"]["choice"]["version"],
        "link:b"
    );
    let err = select("12.31.0", "lib@^1", ["1.0.0", "1.0.0", "2.0.0"]).unwrap_err();
    assert!(
        matches!(err,LockfileError::ResolutionRequired{message,..} if message.contains("lib@1.0.0") && message.contains("a, b"))
    );
}

#[test]
fn duplicate_workspace_names_only_block_a_link_that_uses_the_name() {
    let input =
        Lockfile::parse("lockfileVersion: '9.0'\nimporters: {'.': {}, a: {}, b: {}}").unwrap();
    let manifests = BTreeMap::from([
        (".".into(), json!({})),
        ("a".into(), json!({"name":"shared","version":"1.0.0"})),
        ("b".into(), json!({"name":"shared","version":"1.0.0"})),
    ]);
    let config = cfg(&json!({}));
    let patches = BTreeMap::new();
    let merge = |manifests| {
        let context = MergeContext {
            target: MergeTarget::Ours,
            manifests,
            configurations: [&config; 3],
            configuration: &config,
            patches: &patches,
            registry: None,
        };
        merge(&input, &input, &input, Some(&context))
    };
    merge(&manifests).unwrap();
    let mut linked = manifests.clone();
    linked.get_mut(".").unwrap()["dependencies"] = json!({"shared":"workspace:*"});
    let error = merge(&linked).unwrap_err();
    assert!(
        matches!(error, LockfileError::ResolutionRequired { path, .. }
        if path == ["importers", ".", "shared"])
    );
}

#[test]
fn registry_pin_and_matching_workspace_release_follow_final_link_policy() {
    let lock=Lockfile::parse(&json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"foo":{"specifier":"^1","version":"1.1.0"}}},"packages/foo":{}},"packages":{"foo@1.1.0":{"resolution":{"integrity":"sha512-test"}}},"snapshots":{"foo@1.1.0":{}}}).to_string()).unwrap();
    for (local, prefer, expected) in [
        ("1.1.0", false, "link:packages/foo"),
        ("1.0.0", false, "1.1.0"),
        ("1.0.0", true, "link:packages/foo"),
    ] {
        let manifests = BTreeMap::from([
            (".".into(), json!({"dependencies":{"foo":"^1"}})),
            ("packages/foo".into(), json!({"name":"foo","version":local})),
        ]);
        let config = cfg(&json!({"linkWorkspacePackages":true,"preferWorkspacePackages":prefer}));
        let baseline = WorkspaceConfig::default();
        let merged = merge(
            &lock,
            &lock,
            &lock,
            Some(&MergeContext {
                target: MergeTarget::Ours,
                manifests: &manifests,
                configurations: [&baseline, &baseline, &config],
                configuration: &config,
                patches: &BTreeMap::new(),
                registry: None,
            }),
        )
        .unwrap();
        assert_eq!(
            merged.project().unwrap()["importers"]["."]["dependencies"]["foo"]["version"],
            expected
        );
    }
}

#[test]
fn merge_prefers_a_legacy_catalog_self_link_over_a_registry_release() {
    let config = cfg(&json!({"catalog":{"app":"^1"},"linkWorkspacePackages":true}));
    let manifests = BTreeMap::from([
        (".".into(), json!({})),
        (
            "app".into(),
            json!({"name":"app","version":"1.2.0","dependencies":{"app":"catalog:"}}),
        ),
    ]);
    let local = Lockfile::parse(&json!({
        "lockfileVersion":"9.0",
        "catalogs":{"default":{"app":{"specifier":"^1","version":"^1"}}},
        "importers":{".":{},"app":{"dependencies":{"app":{"specifier":"catalog:","version":"link:"}}}}
    }).to_string()).unwrap();
    let registry = Lockfile::parse(&json!({
        "lockfileVersion":"9.0",
        "catalogs":{"default":{"app":{"specifier":"^1","version":"1.9.0"}}},
        "importers":{".":{},"app":{"dependencies":{"app":{"specifier":"catalog:","version":"1.9.0"}}}},
        "packages":{"app@1.9.0":{"resolution":{}}},
        "snapshots":{"app@1.9.0":{}}
    }).to_string()).unwrap();
    let merged = merge(
        &local,
        &local,
        &registry,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&config; 3],
            configuration: &config,
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap();
    assert_eq!(
        merged.project().unwrap()["importers"]["app"]["dependencies"]["app"]["version"],
        "link:"
    );
}

#[test]
fn catalog_links_use_the_local_manifest_version_with_context() {
    let config = cfg(&json!({"catalogs":{"local":{"lib":"^1"}},"linkWorkspacePackages":true}));
    let mut value = json!({"lockfileVersion":"9.0","catalogs":{"local":{"lib":{"specifier":"^1","version":"1.2.0"}}},
        "importers":{".":{"dependencies":{"lib":{"specifier":"catalog:local","version":"link:packages/lib"}}},"packages/lib":{}}});
    let input = Lockfile::parse(&value.to_string()).unwrap();
    let plain = merge(&input, &input, &input, None).unwrap();
    assert_eq!(plain.project().unwrap(), input.project().unwrap());
    for (version, compatible) in [("1.2.0", true), ("2.0.0", false)] {
        let manifests = BTreeMap::from([
            (".".into(), json!({"dependencies":{"lib":"catalog:local"}})),
            (
                "packages/lib".into(),
                json!({"name":"lib","version":version}),
            ),
        ]);
        let result = merge(
            &input,
            &input,
            &input,
            Some(&MergeContext {
                target: MergeTarget::Ours,
                manifests: &manifests,
                configurations: [&config; 3],
                configuration: &config,
                patches: &BTreeMap::new(),
                registry: None,
            }),
        );
        if compatible {
            assert_eq!(
                result.unwrap().project().unwrap()["importers"]["."]["dependencies"]["lib"]["version"],
                "link:packages/lib"
            );
        } else {
            assert!(
                result.is_err(),
                "an incompatible workspace version cannot satisfy the catalog"
            );
        }
    }
    value["importers"]["."]["dependencies"]["lib"]["version"] = json!("link:missing");
    let invalid = Lockfile::parse(&value.to_string()).unwrap();
    assert!(merge(&invalid, &invalid, &invalid, None).is_err());
}

#[test]
fn catalog_links_can_target_a_workspace_packages_external_publish_directory() {
    let mut value = json!({
        "lockfileVersion":"9.0",
        "catalogs":{"default":{"lib":{"specifier":"^1","version":"1.2.0"}}},
        "importers":{
            ".":{"dependencies":{"lib":{"specifier":"catalog:","version":"link:dist/lib"}}},
            "packages/lib":{"publishDirectory":"../../dist/lib"}
        }
    });
    let input = Lockfile::parse(&value.to_string()).unwrap();
    let output = merge(&input, &input, &input, None).unwrap();
    assert_eq!(
        output.to_yaml(locksmith::FormatOptions::default()).unwrap(),
        input.to_yaml(locksmith::FormatOptions::default()).unwrap()
    );

    value["importers"]["packages/lib"]["linkDirectory"] = json!(false);
    let unlinked = Lockfile::parse(&value.to_string()).unwrap();
    assert!(merge(&unlinked, &unlinked, &unlinked, None).is_err());
}
