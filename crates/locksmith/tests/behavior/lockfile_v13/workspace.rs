use super::super::{Lockfile, Value, json, lock};
use super::roundtrip;
use locksmith::{FormatOptions, WorkspaceConfig};
use std::collections::{BTreeMap, BTreeSet};

#[test]
fn v13_runtime_pins_and_tool_flags_follow_the_recorded_pnpm_format() {
    for (version, spec, reference, tool) in [
        ("12.29.0", "runtime:24.6.0", "runtime:24.6.0", false),
        ("12.30.0", "runtime:24.6.0", "tool:24.6.0", true),
        ("12.30.1", "tool:24.6.0", "tool:24.6.0", true),
        ("12.30.1", "runtime:24.6.0", "runtime:24.6.0", false),
    ] {
        let mut manifest = json!({"devEngines":{"runtime":{
            "name":"node","version":"24.6.0","onFail":"download"
        }},"devDependencies":{"cli":"1.0.0"}});
        let mut cli = json!("1.0.0");
        if tool {
            cli = json!({"specifier":"1.0.0","tool":true});
            manifest["dependenciesMeta"] = json!({"cli":{"tool":true}});
        }
        let source = lock(json!({"lockfileVersion":"13.0","settings":{
            "autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":true,
            "dedupePeerDependents":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":false
        },"projects":{".":{"devDependencies":{"node":spec,"cli":cli}}},"packages":{
            format!("node@{reference}"):{"version":"24.6.0","resolution":{"type":"variations","variants":[]}},
            "cli@1.0.0":{"integrity":"sha512-cli"}
        }}));
        let cfg = WorkspaceConfig::from_pnpm_version(
            &json!({"lockfile":{"format":"v13"}}),
            &version.parse().unwrap(),
        )
        .unwrap();
        let check = |m| {
            source.validate_workspace(
                &BTreeMap::from([(".".into(), m)]),
                &BTreeSet::new(),
                &cfg,
                &BTreeMap::new(),
                Default::default(),
                |_| Ok(None),
            )
        };
        check(manifest.clone()).unwrap();
        let project = &source.project().unwrap()["importers"]["."];
        assert_eq!(project["devDependencies"]["node"]["version"], reference);
        assert_eq!(project["dependenciesMeta"]["cli"]["tool"] == true, tool);
        roundtrip(&source);
        manifest["devEngines"]["runtime"]["version"] = "22.0.0".into();
        assert!(check(manifest).is_err());
    }
}

#[test]
fn project_references_infer_workspace_catalog_alias_and_injected_versions() {
    let input = lock(json!({
        "lockfileVersion":"13.0",
        "settings":{"catalogs":{"default":{"alias":"npm:@org/pkg@1.0.0"},"ui":{"lib":{"specifier":"^2","version":"2.0.0"}}}},
        "projects":{".":{},"apps/a":{"dependencies":{
            "alias":"catalog:", "lib":"catalog:ui","short":"npm:@org/pkg@1.0.0",
            "local":"workspace:*", "plugin":"1.0.0",
            "injected":{"specifier":"workspace:*","injected":true,"optional":false}
        }},"libs/b":{"name":"local"}},
        "packages":{
            "@org/pkg@1.0.0":{"integrity":"sha512-pkg"},
            "lib@2.0.0":{"integrity":"sha512-lib","engines":{"node":">=18"},"os":["linux","darwin"]},
            "plugin@1.0.0":{"integrity":"sha512-plugin","peerDependencies":{"local":{"specifier":"*","version":"link:libs/b"}}},
            "injected@file:libs/i":{"version":"1.0.0","dependencies":{"lib":{"specifier":"^2","version":"2.0.0"}}}
        }
    }));
    let project = input.project().unwrap();
    let app = &project["importers"]["apps/a"];
    for name in ["alias", "short"] {
        assert_eq!(app["dependencies"][name]["version"], "@org/pkg@1.0.0");
    }
    assert_eq!(app["dependencies"]["local"]["version"], "link:../../libs/b");
    assert_eq!(app["dependencies"]["injected"]["version"], "file:libs/i");
    assert_eq!(
        app["dependenciesMeta"],
        json!({"injected":{"injected":true}})
    );
    assert_eq!(app["dependencies"]["lib"]["version"], "2.0.0");
    let text = roundtrip(&input);
    assert!(text.contains(r#""alias": "catalog:""#));
    assert!(text.contains(r#""local": "workspace:*""#));
}

#[test]
fn v13_frozen_validation_checks_only_recorded_directory_inputs() {
    let input = lock(json!({"lockfileVersion":"13.0","settings":{
        "autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":true,"dedupePeerDependents":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":false
    },"projects":{".":{"dependencies":{"local":"file:lib"}}},"packages":{
       "local@file:lib":{"dependencies":{"a":{"specifier":"^1","version":"1.0.0"}},"peerDependencies":{"ui":{"specifier":"*","optional":true}}},
       "a@1.0.0":{"integrity":"sha512-a"}
    }}));
    let config = WorkspaceConfig::from_pnpm(&json!({"lockfile":{"format":"v13"}})).unwrap();
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"local":"file:lib"},"dependenciesMeta":{"local":{"injected":false,"other":true}}}),
    )]);
    let check = |child: Option<Value>| {
        input.validate_workspace(
            &manifests,
            &BTreeSet::new(),
            &config,
            &BTreeMap::new(),
            Default::default(),
            |id| {
                assert_eq!(id, "lib");
                Ok(child.clone())
            },
        )
    };
    let mut child = json!({"name":"local","dependencies":{"a":"^1","bundled":"1.0.0"},"bundleDependencies":["bundled"],"peerDependenciesMeta":{"ui":{"optional":true}}});
    check(Some(child.clone())).unwrap();
    // The merge has no workspace manifest for the external file: package.
    let ctx = locksmith::MergeContext {
        target: locksmith::MergeTarget::Ours,
        manifests: &manifests,
        configurations: [&config; 3],
        configuration: &config,
        patches: &BTreeMap::new(),
        registry: None,
    };
    let kept = locksmith::merge(&input, &input, &input, Some(&ctx)).unwrap();
    assert_eq!(
        kept.project().unwrap()["packages"]["local@file:lib"]["specifiers"]["dependencies"]["a"],
        "^1"
    );
    roundtrip(&kept);
    assert!(check(Some(json!({"name":"local","dependencies":{"a":42}}))).is_err());
    assert!(check(None).is_err());
    child["dependencies"]["a"] = "~1.0.0".into();
    assert!(check(Some(child.clone())).is_err());
    child["dependencies"]["a"] = "^1".into();
    child["peerDependencies"]["ui"] = "^2".into();
    assert!(check(Some(child)).is_err());
}

#[test]
fn v13_runner_defaults_and_explicit_choices_are_distinct_from_format_version() {
    let settings = json!({"autoDedupe":false,"addMissingPeerTypes":true,"autoInstallPeers":true,"dedupeInjectedDeps":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":false});
    let check = |config: &WorkspaceConfig, settings: Value| {
        let input = lock(json!({"lockfileVersion":"13.0","settings":settings,"projects":{".":{}}}));
        input.validate_workspace(
            &BTreeMap::from([(".".into(), json!({}))]),
            &BTreeSet::new(),
            config,
            &BTreeMap::new(),
            Default::default(),
            |_| unreachable!(),
        )
    };
    let version = "13.0.0-alpha.0".parse().unwrap();
    for config in [
        WorkspaceConfig::from_pnpm_version(&json!({"autoDedupe":false}), &version).unwrap(),
        WorkspaceConfig::from_pnpm(
            &json!({"autoDedupe":false,"ignoredOptionalDependencies":["skip"]}),
        )
        .unwrap(),
    ] {
        check(&config, settings.clone()).unwrap();
    }
    let config = WorkspaceConfig::from_pnpm_version(&json!({}), &version).unwrap();
    assert!(check(&config, settings.clone()).is_err());
    let mut defaults = settings;
    defaults["autoDedupe"] = true.into();
    check(&config, defaults.clone()).unwrap();
    defaults["dedupePeerDependents"] = true.into();
    assert!(check(&config, defaults).is_err());
    assert!(
        WorkspaceConfig::from_pnpm_version(&json!({"lockfile":{"format":"v9"}}), &version).is_err()
    );
    assert!(WorkspaceConfig::from_pnpm(&json!({"lockfile":{"format":"v14"}})).is_err());
}

#[test]
fn local_declarations_distinguish_empty_inputs_from_migrated_pins() {
    let input = lock(
        json!({"lockfileVersion":"13.0","projects":{".":{"dependencies":{
            "empty":"file:one","legacy":"file:two","old":"file:three","nested":"file:four"}}},
            "packages":{
              "empty@file:one":{},
              "legacy@file:two":{"dependencies":{}},
              "old@file:three":{"dependencies":{"a":{"version":"1.0.0"}}},
              "nested@file:four":{"dependencies":{"child":{"specifier":"file:../one","injected":true,"version":"empty@file:one"},"skipped":{"specifier":"^1"}}},
              "a@1.0.0":{"integrity":"sha512-a"}
        }}),
    );
    let packages = &input.project().unwrap()["packages"];
    assert_eq!(packages["empty@file:one"]["specifiers"], json!({}));
    assert!(packages["legacy@file:two"].get("specifiers").is_none());
    assert!(packages["old@file:three"].get("specifiers").is_none());
    assert_eq!(
        packages["nested@file:four"]["specifiers"]["injected"],
        json!(["child"])
    );
    roundtrip(&input);
}

#[test]
fn old_v13_dependency_flags_and_optional_resolution_settings_remain_installable() {
    let input = lock(
        json!({"lockfileVersion":"13.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
        "projects":{".":{"dependencies":{"local":"workspace:*"},"dependenciesMeta":{"local":{"injected":true}}},"lib":{"name":"local"}}}),
    );
    let text = roundtrip(&input);
    assert!(text.contains("\"dependenciesMeta\""));
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"dependencies":{"local":"workspace:*"},"dependenciesMeta":{"local":{"injected":true}}}),
        ),
        ("lib".into(), json!({"name":"local","version":"1.0.0"})),
    ]);
    for version in [None, Some("12.21.0"), Some("12.23.0")] {
        let cfg = json!({"lockfile":{"format":"v13"}});
        let config = match version {
            Some(v) => WorkspaceConfig::from_pnpm_version(&cfg, &v.parse().unwrap()),
            None => WorkspaceConfig::from_pnpm(&cfg),
        }
        .unwrap();
        let result = input.validate_workspace(
            &manifests,
            &BTreeSet::new(),
            &config,
            &BTreeMap::new(),
            Default::default(),
            |_| unreachable!(),
        );
        if version == Some("12.23.0") {
            assert!(result.is_err());
        } else {
            result.unwrap();
        }
    }
}

#[test]
fn a_directory_with_overrides_and_added_type_peers_matches_its_effective_inputs() {
    let workspace = std::env::current_dir().unwrap();
    let project = workspace.join("scratch/../project");
    let shared = format!("link:{}", workspace.join("shared").display());
    let overrides = json!({"b":"2.0.0","gone":"-","host":"npm:b@2.0.0","@org/ui":"^2","linked":"link:../shared","removed":"-","@types/host":"19.0.0","@types/org__ui":"-"});
    let cfg = WorkspaceConfig::from_pnpm_version(
        &json!({"overrides":overrides}),
        &"13.0.0-alpha.0".parse().unwrap(),
    )
    .unwrap();
    let mut manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"dir":"file:lib"},"dependenciesMeta":{"missing":{"optional":true}}}),
    )]);
    let input = lock(
        json!({"lockfileVersion":"13.0","settings":{"autoDedupe":true,"addMissingPeerTypes":true,"dedupeInjectedDeps":true,"linkWorkspacePackages":false,"overrides":overrides},
            "projects":{".":{"dependencies":{"dir":"file:lib"}}},"packages":{
                "dir@file:lib":{"dependencies":{
                    "b":{"specifier":"2.0.0","version":"2.0.0","injected":true},
                    "linked":{"specifier":shared,"version":"link:../shared"},
                    "node":{"specifier":"runtime:20"}
                },"optionalDependencies":{"opt":"1.0.0"},"peerDependencies":{
                    "host":"^1","@org/ui":"^2",
                    "@types/host":{"specifier":"19.0.0","optional":true},
                    "@types/removed":{"specifier":"*","optional":true},"@types/a":"~2"
                }},
                "b@2.0.0":{"integrity":"sha512-b"},"opt@1.0.0":{"integrity":"sha512-opt"}
            }
        }),
    );
    let child = json!({"name":"dir","version":"1.0.0","dependencies":{"b":"^1","gone":"1","linked":"*"},
        "dependenciesMeta":{"b":{"injected":true}},"engines":{"runtime":{"name":"node","version":"20","onFail":"download"}},
        "optionalDependencies":{"opt":"1.0.0"},"peerDependencies":{"host":"^1","@org/ui":"^1","@types/a":"~2","removed":"^3"},
        "peerDependenciesMeta":{"dir":{"optional":true},"extra":{"optional":false}}
    });
    let check = |manifests: &BTreeMap<String, Value>, member: Value| {
        input.validate_workspace_with(
            &locksmith::WorkspaceValidation {
                manifests,
                external_members: &BTreeSet::new(),
                configuration: &cfg,
                patches: &BTreeMap::new(),
                lockfile_dir: Some(&project),
                registry: None,
            },
            Default::default(),
            |_| Ok(Some(member.clone())),
        )
    };
    check(&manifests, child.clone()).unwrap();
    let mut explicit_types = child.clone();
    explicit_types["peerDependencies"]["@types/host"] = "*".into();
    explicit_types["peerDependenciesMeta"]["@types/host"] = json!({"optional":true});
    check(&manifests, explicit_types).unwrap();
    manifests.get_mut(".").unwrap()["dependenciesMeta"]["dir"] = json!({"optional":true});
    assert!(check(&manifests, child).is_err());
    roundtrip(&input);
}

#[test]
fn a_workspace_link_can_be_shared_or_outside_the_recorded_projects() {
    let input = lock(json!({"lockfileVersion":"13.0","projects":{
        ".":{"dependencies":{"lib":"workspace:*","external":{"specifier":"workspace:*","version":"link:../external"}}},
        "app":{"dependencies":{"lib":"workspace:*"}},
        "lib":{"name":"lib"}
    }}));
    let doc = input.project().unwrap();
    assert_eq!(
        doc["importers"]["app"]["dependencies"]["lib"]["version"],
        "link:../lib"
    );
    let text = input
        .to_yaml(FormatOptions {
            canonical: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(Lockfile::parse(&text).unwrap().project(), Some(doc));
}

#[test]
fn injected_workspace_packages_check_member_manifests_and_runtime_overrides() {
    let version = "12.29.0".parse().unwrap();
    let cfg = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"},"overrides":{"node":"20.0.0"}}),
        &version,
    )
    .unwrap();
    let runtime = json!({"runtime":{"name":"node","version":"20","onFail":"download"}});
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"dependencies":{"lib":"workspace:*"},"dependenciesMeta":{"lib":{"injected":true}},"engines":runtime}),
        ),
        (
            "lib".into(),
            json!({"name":"lib","version":"1.0.0","dependencies":{"node":"20.0.0"},"engines":runtime}),
        ),
    ]);
    let mut doc = json!({"lockfileVersion":"13.0",
        "settings":{"autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":true,"dedupePeerDependents":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":false,"overrides":{"node":"20.0.0"}},
        "projects":{
            ".":{"dependencies":{"lib":{"specifier":"workspace:*","injected":true},"node":"20.0.0"}},
            "lib":{"dependencies":{"node":"20.0.0"}}
        },
        "packages":{"lib@file:lib":{"dependencies":{"node":"20.0.0"}},"node@20.0.0":{"integrity":"sha512-node"}}
    });
    let check = |doc| {
        lock(doc).validate_workspace(
            &manifests,
            &BTreeSet::new(),
            &cfg,
            &BTreeMap::new(),
            Default::default(),
            |_| Ok(None),
        )
    };
    check(doc.clone()).unwrap();
    // A transitive directory has no importer edge to validate its path.
    doc["packages"]["node@20.0.0"]["dependencies"] = json!({"nested":"file:nested"});
    doc["packages"]["nested@file:nested"] = json!({"resolution":{"type":"directory"}});
    assert!(check(doc).is_err());
}

#[test]
fn a_format_migration_uses_the_installed_header_even_with_identical_runner_settings() {
    use locksmith::{ConvergeOptions, ManifestChange, converge};
    let before = lock(json!({"lockfileVersion":"9.0","importers":{".":{}}}));
    let after = lock(
        json!({"lockfileVersion":"13.0","settings":{"autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":true,"dedupePeerDependents":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":false},"projects":{".":{}}}),
    );
    let config = WorkspaceConfig::default();
    let manifest = json!({});
    let changes = [ManifestChange {
        importer: ".",
        before: Some(&manifest),
        after: Some(&manifest),
    }];
    assert!(converge(&before, &after, &changes, Default::default()).is_err());
    let options = ConvergeOptions {
        baseline_configuration: Some(&config),
        configuration: Some(&config),
        ..Default::default()
    };
    let result = converge(&before, &after, &changes, options).unwrap();
    assert_eq!(result.project(), after.project());
    roundtrip(&result);
}

#[test]
fn directory_runtime_specifiers_follow_replacements_and_survive_removals() {
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"lib":"file:lib"}}))]);
    let child = json!({"name":"lib","version":"1.0.0","engines":{"runtime":{"name":"node","version":" 20 ","onFail":"download"}}});
    for (rule, expected, stale) in [
        (json!({"node":"20.0.0"}), "20.0.0", "runtime:20"),
        (json!({"lib>node":"20.0.0"}), "20.0.0", "runtime:20"),
        (json!({"node":"-"}), "runtime:20", "20.0.0"),
    ] {
        let config = WorkspaceConfig::from_pnpm_version(
            &json!({"lockfile":{"format":"v13"},"overrides":rule}),
            &"12.29.0".parse().unwrap(),
        )
        .unwrap();
        let check = |child: &Value, spec: &str| {
            lock(json!({"lockfileVersion":"13.0",
                "settings":{"autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":true,"dedupePeerDependents":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":false,"overrides":rule},
                "projects":{".":{"dependencies":{"lib":"file:lib"}}},
                "packages":{"lib@file:lib":{"dependencies":{"node":{"specifier":spec}}}}
            })).validate_workspace(&manifests, &BTreeSet::new(), &config, &BTreeMap::new(), Default::default(), |_| Ok(Some(child.clone())))
        };
        let mut explicit = child.clone();
        explicit["dependencies"]["node"] = "19.0.0".into();
        for manifest in [&child, &explicit] {
            check(manifest, expected).unwrap();
            assert!(check(manifest, stale).is_err());
        }
    }
}

#[test]
fn separate_directory_specifiers_survive_formatting_and_detect_manifest_edits() {
    let mut doc = json!({"lockfileVersion":"13.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
        "projects":{".":{"dependencies":{"lib":"file:lib"}}},
        "packages":{
            "lib@file:lib":{
                "specifiers":{"manifestSource":"path","dependencies":{"a":"^1"},"dependenciesMeta":{"a":{"injected":true}},"optionalDependencies":{"b":"~1"}},
                "dependencies":{"a":"1.0.0"},"optionalDependencies":{"b":"1.0.0"}
            },
            "a@1.0.0":{"integrity":"sha512-a"},"b@1.0.0":{"integrity":"sha512-b","optional":true}
        }
    });
    let input = lock(doc.clone());
    let text = roundtrip(&input);
    assert!(text.contains("\"specifiers\""));
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"}}),
        &"12.21.0".parse().unwrap(),
    )
    .unwrap();
    let check = |input: &Lockfile, manifest: &Value| {
        input.validate_workspace(
            &BTreeMap::from([(".".into(), json!({"dependencies":{"lib":"file:lib"}}))]),
            &BTreeSet::new(),
            &config,
            &BTreeMap::new(),
            Default::default(),
            |_| Ok(Some(manifest.clone())),
        )
    };
    let mut child = json!({"name":"lib","dependencies":{"a":"^1"},"dependenciesMeta":{"a":{"injected":true}},"optionalDependencies":{"b":"~1"}});
    check(&input, &child).unwrap();
    child["dependenciesMeta"]["a"]["injected"] = false.into();
    assert!(check(&input, &child).is_err());
    child["dependenciesMeta"]["a"]["injected"] = true.into();
    child["optionalDependencies"]["b"] = "^1".into();
    assert!(check(&input, &child).is_err());
    child["optionalDependencies"]["b"] = "~1".into();
    doc["packages"]["lib@file:lib"]["specifiers"]
        .as_object_mut()
        .unwrap()
        .remove("manifestSource");
    let converted = lock(doc);
    check(&converted, &child).unwrap();
    child.as_object_mut().unwrap().remove("dependenciesMeta");
    assert!(check(&converted, &child).is_err());
}

#[test]
fn directory_versions_without_ranges_are_checked_against_the_12_19_manifest() {
    let input = lock(
        json!({"lockfileVersion":"13.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "projects":{".":{"dependencies":{"lib":"file:lib"}}},
            "packages":{
                "lib@file:lib":{"dependencies":{"a":"1.0.0"},"peerDependencies":{"host":"*"}},
                "a@1.0.0":{"integrity":"sha512-a"}
            }
        }),
    );
    let check = |version: &str, dependencies: Value| {
        let settings = json!({"lockfile":{"format":"v13"}});
        let config = if version.is_empty() {
            WorkspaceConfig::from_pnpm(&settings)
        } else {
            WorkspaceConfig::from_pnpm_version(&settings, &version.parse().unwrap())
        }
        .unwrap();
        input.validate_workspace(
            &BTreeMap::from([(".".into(),json!({"dependencies":{"lib":"file:lib"}}))]),
            &BTreeSet::new(), &config, &BTreeMap::new(), Default::default(),
            |_| Ok(Some(json!({"name":"lib","dependencies":dependencies,"peerDependencies":{"host":"*"},"dependenciesMeta":{"a":{"injected":true}}}))),
        )
    };
    let deps = json!({"a":"^1","host":"1.0.0"});
    check("12.19.0", deps.clone()).unwrap();
    check("", deps.clone()).unwrap();
    check("12.19.0", json!({"a":"latest"})).unwrap();
    assert!(check("12.19.0", json!({"a":"npm:other@latest"})).is_err());
    let mut changed = deps.clone();
    changed["a"] = "^2".into();
    assert!(check("12.19.0", changed).is_err());
    let mut added = deps.clone();
    added["new-child"] = "^1".into();
    assert!(check("12.19.0", added).is_err());
    assert!(check("12.22.0", deps).is_err());
}

#[test]
fn directory_optional_exclusions_cover_duplicates_but_keep_negated_matches() {
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"},"ignoredOptionalDependencies":["dep-*","!dep-keep"]}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    let input = lock(json!({"lockfileVersion":"13.0","settings":{
        "autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":true,"dedupePeerDependents":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":false,
        "ignoredOptionalDependencies":["dep-*","!dep-keep"]},
        "projects":{".":{"dependencies":{"lib":"file:lib"}}},
        "packages":{"lib@file:lib":{"optionalDependencies":{"dep-keep":"1.0.0"}},"dep-keep@1.0.0":{"integrity":"sha512-keep","optional":true}}
    }));
    let check = |keep: &str| {
        input.validate_workspace(
            &BTreeMap::from([(".".into(), json!({"dependencies":{"lib":"file:lib"}}))]),
            &BTreeSet::new(),
            &config,
            &BTreeMap::new(),
            Default::default(),
            |_| {
                Ok(Some(
                    json!({"name":"lib","dependencies":{"dep-both":"2.0.0"},
                "optionalDependencies":{"dep-both":"^1","dep-skip":"^1","dep-keep":keep}}),
                ))
            },
        )
    };
    check("1.0.0").unwrap();
    assert!(check("2.0.0").is_err());
}

#[test]
fn validation_merge_and_repair_keep_flags_only_on_surviving_v13_pins() {
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"},"overrides":{"gone":"-"}}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({
            "dependencies":{"keep":"1.0.0"},
            "optionalDependencies":{"gone":"^1"},
            "dependenciesMeta":{"gone":{"optional":true},"keep":{"injected":true}}
        }),
    )]);
    let mut doc = json!({"lockfileVersion":"13.0","settings":{
        "autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":true,"dedupePeerDependents":true,
        "excludeLinksFromLockfile":false,"linkWorkspacePackages":false,"overrides":{"gone":"-"}},
        "projects":{".":{"dependencies":{"keep":{"specifier":"1.0.0","injected":true}}}},
        "packages":{"keep@1.0.0":{"integrity":"sha512-keep"}}
    });
    let expected = lock(doc.clone());
    let check = |input: &Lockfile| {
        input.validate_workspace(
            &manifests,
            &BTreeSet::new(),
            &config,
            &BTreeMap::new(),
            Default::default(),
            |_| unreachable!(),
        )
    };
    check(&expected).unwrap();
    let ctx = locksmith::MergeContext {
        target: locksmith::MergeTarget::Ours,
        manifests: &manifests,
        configurations: [&config; 3],
        configuration: &config,
        patches: &BTreeMap::new(),
        registry: None,
    };
    let merged = locksmith::merge(&expected, &expected, &expected, Some(&ctx)).unwrap();
    doc["projects"]["."]["optionalDependencies"]["gone"] =
        json!({"specifier":"^1","version":"1.0.0","optional":true});
    doc["packages"]["gone@1.0.0"] = json!({"integrity":"sha512-gone","optional":true});
    let repaired = locksmith::repair(
        &doc.to_string(),
        &locksmith::RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: true,
        },
    )
    .unwrap();
    for result in [merged, repaired] {
        check(&result).unwrap();
        let text = roundtrip(&result);
        let output = Lockfile::parse(&text).unwrap();
        assert_eq!(
            output.project().unwrap()["importers"]["."]["dependenciesMeta"],
            json!({"keep":{"injected":true}})
        );
    }
}

#[test]
fn separate_project_metadata_survives_opted_in_resolution_settings() {
    let meta = json!({"a":{"optional":false,"custom":"retained"},"removed":{"injected":true}});
    let input = lock(json!({"lockfileVersion":"13.0",
        "settings":{"autoDedupe":false,"dedupeInjectedDeps":true,"dedupePeerDependents":true,"linkWorkspacePackages":false,"overrides":{"removed":"-"}},
        "projects":{".":{"dependencies":{"a":"1.0.0"},"dependenciesMeta":meta}},
        "packages":{"a@1.0.0":{"integrity":"sha512-a"}}}));
    roundtrip(&input);
    let cfg = json!({"lockfile":{"format":"v13","includeResolutionSettings":true},"overrides":{"removed":"-"}});
    for config in [
        WorkspaceConfig::from_pnpm_version(&cfg, &"12.21.0".parse().unwrap()).unwrap(),
        WorkspaceConfig::from_pnpm(&cfg).unwrap(),
    ] {
        input
            .validate_workspace(
                &BTreeMap::from([(
                    ".".into(),
                    json!({"dependencies":{"a":"1.0.0","removed":"^1"},"dependenciesMeta":meta}),
                )]),
                &BTreeSet::new(),
                &config,
                &BTreeMap::new(),
                Default::default(),
                |_| unreachable!(),
            )
            .unwrap();
    }
}

#[test]
fn an_override_updates_both_the_workspace_pin_and_its_injected_directory() {
    for runner in ["12.19.0", "12.29.0"] {
        let rules =
            |leaf: &str| json!({"leaf":leaf, "sibling":if leaf=="1.0.0" {"^3.0.0"} else {"^3"}});
        let config = |version: &str| {
            let settings = json!({"lockfile":{"format":"v13"},"dedupeInjectedDeps":false,"overrides":rules(version)});
            WorkspaceConfig::from_pnpm_version(&settings, &runner.parse().unwrap()).unwrap()
        };
        let settings = |version: &str| {
            if runner == "12.19.0" {
                return json!({"autoInstallPeers":true,"excludeLinksFromLockfile":false,"overrides":rules(version)});
            }
            json!({
                "autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":false,
                "dedupePeerDependents":true,"excludeLinksFromLockfile":false,
                "linkWorkspacePackages":false,"overrides":rules(version)
            })
        };
        let old = config("1.0.0");
        let new = config("^2");
        // Each installation can keep a different valid release of a sibling.
        let sibling = if runner == "12.19.0" {
            json!("3.0.0")
        } else {
            json!({"specifier":"^3.0.0","version":"3.0.0"})
        };
        let original = lock(json!({
            "lockfileVersion":"13.0","settings":settings("1.0.0"),
            "projects":{".":{"dependencies":{"lib":{"specifier":"workspace:*","injected":true}}},
                "lib":{"dependencies":{"leaf":"1.0.0","stable":"1.0.0","sibling":{"specifier":"^3.0.0","version":"3.1.0"}}}},
            "packages":{"lib@file:lib":{"dependencies":{"leaf":"1.0.0","stable":"1.0.0","sibling":sibling}},
                "stable@1.0.0":{"integrity":"sha512-stable"},
                "sibling@3.0.0":{"integrity":"sha512-three"},
                "sibling@3.1.0":{"integrity":"sha512-newer"},
                "leaf@1.0.0":{"integrity":"sha512-one"}}
        }));
        let upgraded = lock(json!({
            "lockfileVersion":"13.0","settings":settings("^2"),
            "projects":{".":{"dependencies":{"leaf":{"specifier":"^2","version":"2.0.0"}}}},
            "packages":{"leaf@2.0.0":{"integrity":"sha512-two"}}
        }));
        let manifests = BTreeMap::from([
            (
                ".".into(),
                json!({"dependencies":{"lib":"workspace:*"},"dependenciesMeta":{"lib":{"injected":true}}}),
            ),
            (
                "lib".into(),
                json!({"name":"lib","version":"1.0.0","dependencies":{"leaf":"1.0.0","stable":"1.0.0","sibling":"^3"}}),
            ),
        ]);
        let ctx = locksmith::MergeContext {
            target: locksmith::MergeTarget::Theirs,
            manifests: &manifests,
            configurations: [&old, &new, &old],
            configuration: &new,
            patches: &BTreeMap::new(),
            registry: None,
        };
        let output = locksmith::merge(&original, &upgraded, &original, Some(&ctx)).unwrap();
        let installed = Lockfile::parse(&roundtrip(&output)).unwrap();
        installed
            .validate_workspace(
                &manifests,
                &BTreeSet::new(),
                &new,
                &BTreeMap::new(),
                Default::default(),
                |_| unreachable!(),
            )
            .unwrap();
        assert_eq!(
            installed.project().unwrap()["importers"]["lib"]["dependencies"]["sibling"]["version"],
            "3.1.0"
        );
        assert_eq!(
            installed.project().unwrap()["snapshots"]["lib@file:lib"]["dependencies"],
            json!({"leaf":"2.0.0","stable":"1.0.0","sibling":"3.0.0"})
        );
    }
}

#[test]
fn migration_rechecks_optional_exclusions_when_an_unpinned_runner_changes_defaults() {
    use locksmith::{ConvergeOptions, ManifestChange, converge};
    let before = lock(json!({
        "lockfileVersion":"9.0","ignoredOptionalDependencies":["opt"],
        "importers":{".":{"dependencies":{"a":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "packages":{"a@1.0.0":{"resolution":{"integrity":"sha512-a"}}},"snapshots":{"a@1.0.0":{}}
    }));
    let after = lock(json!({
        "lockfileVersion":"13.0","settings":{"autoDedupe":true,"addMissingPeerTypes":true,"autoInstallPeers":true,
        "dedupeInjectedDeps":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":false},
        "projects":{".":{"dependencies":{"a":"1.0.0"}}},
        "packages":{"a@1.0.0":{"integrity":"sha512-a","optionalDependencies":{"opt":"1.0.0"}},
            "opt@1.0.0":{"integrity":"sha512-opt","optional":true}}
    }));
    let config =
        WorkspaceConfig::from_pnpm(&json!({"ignoredOptionalDependencies":["opt"]})).unwrap();
    let manifest = json!({"dependencies":{"a":"1.0.0"}});
    let changes = [ManifestChange {
        importer: ".",
        before: Some(&manifest),
        after: Some(&manifest),
    }];
    let options = ConvergeOptions {
        baseline_configuration: Some(&config),
        configuration: Some(&config),
        no_orphans: true,
        ..Default::default()
    };
    for (baseline, candidate) in [(&before, &after), (&after, &before)] {
        let result = converge(baseline, candidate, &changes, options).unwrap();
        assert_eq!(
            result.project().unwrap()["snapshots"],
            candidate.project().unwrap()["snapshots"]
        );
        roundtrip(&result);
    }
}

#[test]
fn directory_optional_removal_cannot_restore_a_shadowed_production_pin() {
    let manifest =
        json!({"name":"lib","dependencies":{"a":"2.0.0"},"optionalDependencies":{"a":"1.0.0"}});
    for (rule, retained) in [
        ("a:optional", None),
        ("a@1:optional", None),
        ("a:prod", Some("1.0.0")),
        ("a@2:optional", Some("2.0.0")),
    ] {
        let overrides = json!({rule:"-"});
        let config = WorkspaceConfig::from_pnpm_version(
            &json!({"lockfile":{"format":"v13"},"overrides":overrides}),
            &"12.29.0".parse().unwrap(),
        )
        .unwrap();
        let mut doc = json!({"lockfileVersion":"13.0","settings":{
            "autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":true,"dedupePeerDependents":true,
            "excludeLinksFromLockfile":false,"linkWorkspacePackages":false,"overrides":overrides},
            "projects":{".":{"dependencies":{"lib":"file:lib"}}},"packages":{"lib@file:lib":{}}
        });
        if let Some(pin) = retained {
            doc["packages"]["lib@file:lib"]["optionalDependencies"] = json!({"a":pin});
            doc["packages"][format!("a@{pin}")] = json!({"integrity":"sha512-a","optional":true});
        }
        lock(doc)
            .validate_workspace(
                &BTreeMap::from([(".".into(), json!({"dependencies":{"lib":"file:lib"}}))]),
                &BTreeSet::new(),
                &config,
                &BTreeMap::new(),
                Default::default(),
                |_| Ok(Some(manifest.clone())),
            )
            .unwrap();
    }
}

#[test]
fn offline_merge_with_default_auto_dedupe_keeps_unwitnessed_versions() {
    let cfg = WorkspaceConfig::default();
    let header = json!({"lockfileVersion":"13.0","settings":{"autoDedupe":true,"addMissingPeerTypes":true,
        "autoInstallPeers":true,"dedupeInjectedDeps":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":false},
        "projects":{".":{}}});
    let branch = |name: &str, version: &str| {
        let mut doc = header.clone();
        doc["projects"]["."]["dependencies"] = json!({name:"1.0.0"});
        doc["packages"] = json!({
            format!("{name}@1.0.0"):{"integrity":format!("sha512-{name}"),"dependencies":{"b":version}},
            format!("b@{version}"):{"integrity":format!("sha512-b{version}")}
        });
        lock(doc)
    };
    let ctx = locksmith::MergeContext {
        target: locksmith::MergeTarget::Ours,
        manifests: &BTreeMap::from([(
            ".".into(),
            json!({"dependencies":{"a":"1.0.0","c":"1.0.0"}}),
        )]),
        configurations: [&cfg; 3],
        configuration: &cfg,
        patches: &BTreeMap::new(),
        registry: None,
    };
    let mut unavailable = locksmith::RegistryMetadata::default();
    unavailable.skip_manifest("a", "1.0.0");
    for registry in [None, Some(&unavailable)] {
        let result = locksmith::merge(
            &lock(header.clone()),
            &branch("a", "1.0.0"),
            &branch("c", "1.1.0"),
            Some(&locksmith::MergeContext { registry, ..ctx }),
        )
        .unwrap();
        let records = &result.project().unwrap()["snapshots"];
        assert_eq!(records["a@1.0.0"]["dependencies"]["b"], "1.0.0");
        assert_eq!(records["c@1.0.0"]["dependencies"]["b"], "1.1.0");
        roundtrip(&result);
    }
}

#[test]
fn malformed_manifest_sections_cannot_disappear_from_an_empty_importer_or_directory() {
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"}}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    let input = lock(json!({"lockfileVersion":"13.0","settings":{
            "autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":true,"dedupePeerDependents":true,
            "excludeLinksFromLockfile":false,"linkWorkspacePackages":false},
            "projects":{".":{"dependencies":{"lib":"file:lib"}}},"packages":{"lib@file:lib":{}}
    }));
    let root = json!({"dependencies":{"lib":"file:lib"}});
    let validate = |project: Value, directory: Value| {
        input.validate_workspace(
            &BTreeMap::from([(".".into(), project)]),
            &BTreeSet::new(),
            &config,
            &BTreeMap::new(),
            Default::default(),
            |_| Ok(Some(directory.clone())),
        )
    };
    validate(root.clone(), json!({})).unwrap();
    for field in [
        "dependencies",
        "optionalDependencies",
        "peerDependencies",
        "dependenciesMeta",
        "peerDependenciesMeta",
    ] {
        assert!(
            validate(root.clone(), json!({field:42})).is_err(),
            "{field}"
        );
    }
    let mut bad = root;
    bad["dependenciesMeta"] = 42.into();
    assert!(validate(bad, json!({})).is_err());
}

#[test]
fn a_removed_optional_directory_dependency_stops_shadowing_a_peer() {
    let overrides = json!({"a:optional":"-"});
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"},"overrides":overrides}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    let input = lock(json!({"lockfileVersion":"13.0","settings":{
        "autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":true,"dedupePeerDependents":true,
        "excludeLinksFromLockfile":false,"linkWorkspacePackages":false,"overrides":overrides},
        "projects":{".":{"dependencies":{"lib":"file:lib"}}},"packages":{
        "lib@file:lib":{"peerDependencies":{"a":{"specifier":"^2","version":"2.0.0"}}},
        "a@2.0.0":{"integrity":"sha512-a"}}
    }));
    input.validate_workspace(
        &BTreeMap::from([(".".into(),json!({"dependencies":{"lib":"file:lib"}}))]),
        &BTreeSet::new(), &config, &BTreeMap::new(), Default::default(),
        |_| Ok(Some(json!({"name":"lib","optionalDependencies":{"a":"1.0.0"},"peerDependencies":{"a":"^2"}}))),
    ).unwrap();
}

#[test]
fn published_pins_use_the_effective_exclusions_of_the_target_format() {
    use locksmith::{RegistryMetadata, RegistryRequest};
    let mut registry = RegistryMetadata::default();
    for name in ["leaf", "opt"] {
        let mut manifest = json!({"name":name,"version":"1.0.0","dist":{
            "integrity":"sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=",
            "tarball":format!("https://example.org/{name}/-/{name}-1.0.0.tgz")}});
        if name == "leaf" {
            manifest["optionalDependencies"] = json!({"opt":"1.0.0"});
        }
        registry
            .insert(
                &RegistryRequest::Version {
                    name: name.into(),
                    selector: "1.0.0".into(),
                },
                manifest,
                "https://example.org/",
                false,
            )
            .unwrap();
    }
    // 12 applies the pattern. The v13 defaults of an unpinned pnpm 13
    // workspace omit the setting and retain the optional child.
    for (older, ignore) in [(true, true), (true, false), (false, true)] {
        let mut settings = if older {
            json!({"autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":true,
            "dedupePeerDependents":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":false})
        } else {
            json!({"autoDedupe":true,"addMissingPeerTypes":true,"autoInstallPeers":true,
            "dedupeInjectedDeps":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":false})
        };
        let mut cfg = json!({});
        if ignore {
            cfg["ignoredOptionalDependencies"] = json!(["opt"]);
        }
        if older {
            cfg["lockfile"] = json!({"format":"v13"});
            if ignore {
                settings["ignoredOptionalDependencies"] = json!(["opt"]);
            }
        }
        let config = WorkspaceConfig::from_pnpm(&cfg).unwrap();
        let input = lock(json!({"lockfileVersion":"13.0","settings":settings,"projects":{".":{}}}));
        let ctx = locksmith::MergeContext {
            target: locksmith::MergeTarget::Ours,
            manifests: &BTreeMap::from([(".".into(), json!({"dependencies":{"leaf":"1.0.0"}}))]),
            configurations: [&config; 3],
            configuration: &config,
            patches: &BTreeMap::new(),
            registry: Some(&registry),
        };
        let result = locksmith::merge(&input, &input, &input, Some(&ctx)).unwrap();
        let leaf = &result.project().unwrap()["snapshots"]["leaf@1.0.0"];
        assert!(leaf.is_object());
        assert_eq!(
            leaf["optionalDependencies"]["opt"].as_str(),
            (!(older && ignore)).then_some("1.0.0")
        );
        roundtrip(&result);
    }
}

#[test]
fn directory_pins_resolve_workspace_catalog_and_local_specs_from_their_own_roots() {
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"},"catalog":{"a":"^1"}}),
        &"12.19.0".parse().unwrap(),
    )
    .unwrap();
    let input = lock(
        json!({"lockfileVersion":"13.0","settings":{"autoInstallPeers":true,
            "excludeLinksFromLockfile":false,"catalogs":{"default":{"a":{"specifier":"^1","version":"1.0.0"}}}},
            "projects":{
                ".":{"dependencies":{"lib":"workspace:*"},"dependenciesMeta":{"lib":{"injected":true}}},
                "lib":{"dependencies":{"a":"catalog:","via":"workspace:member@*","local":{"specifier":"file:../local","version":"real-widget@file:local"}}},
                "member":{"name":"member"},"local":{}
            },"packages":{
                "a@1.0.0":{"integrity":"sha512-a"},"real-widget@file:local":{},
                "lib@file:lib":{"dependencies":{"a":"1.0.0","via":"link:member","local":"real-widget@file:local"}}
            }
        }),
    );
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"dependencies":{"lib":"workspace:*"},"dependenciesMeta":{"lib":{"injected":true}}}),
        ),
        (
            "lib".into(),
            json!({"name":"lib","version":"1.0.0","dependencies":{"a":"catalog:","via":"workspace:member@*","local":"file:../local"}}),
        ),
        ("member".into(), json!({"name":"member","version":"1.0.0"})),
        (
            "local".into(),
            json!({"name":"real-widget","version":"1.0.0"}),
        ),
    ]);
    input
        .validate_workspace(
            &manifests,
            &BTreeSet::new(),
            &config,
            &BTreeMap::new(),
            Default::default(),
            |_| unreachable!(),
        )
        .unwrap();
}

#[test]
fn directory_pins_do_not_reinterpret_a_recorded_link_relative_to_the_package() {
    let workspace = std::env::current_dir().unwrap();
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"}}),
        &"12.19.0".parse().unwrap(),
    )
    .unwrap();
    let check = |spec: &str, reference: &str| {
        let input = lock(
            json!({"lockfileVersion":"13.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
                "projects":{".":{"dependencies":{"lib":"file:lib"}}},"packages":{"lib@file:lib":{"dependencies":{"member":reference}}}
            }),
        );
        input.validate_workspace_with(
            &locksmith::WorkspaceValidation {
                manifests: &BTreeMap::from([(
                    ".".into(),
                    json!({"dependencies":{"lib":"file:lib"}}),
                )]),
                external_members: &BTreeSet::new(),
                configuration: &config,
                patches: &BTreeMap::new(),
                lockfile_dir: Some(&workspace),
                registry: None,
            },
            Default::default(),
            |_| Ok(Some(json!({"name":"lib","dependencies":{"member":spec}}))),
        )
    };
    check("link:../member", "link:member").unwrap();
    check(
        &format!("link:{}", workspace.join("member").display()),
        "link:member",
    )
    .unwrap();
    assert!(check("link:../member", "link:../member").is_err());
}

#[test]
fn injected_member_links_keep_their_project_and_snapshot_roots_after_merge_or_repair() {
    for (runner, spec, pin) in [
        ("12.19.0", "link:../member", "link:../member"),
        ("12.29.0", "workspace:../member", "link:../member"),
        ("12.29.0", "link:../member", "link:lib"),
    ] {
        let config = WorkspaceConfig::from_pnpm_version(
            &json!({"lockfile":{"format":"v13"},"dedupeInjectedDeps":false}),
            &runner.parse().unwrap(),
        )
        .unwrap();
        let mut settings = json!({"autoInstallPeers":true,"excludeLinksFromLockfile":false});
        let recorded = if runner == "12.19.0" {
            json!(pin)
        } else {
            settings = json!({"autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":false,
                "dedupePeerDependents":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":false});
            json!({"specifier":spec,"version":pin})
        };
        let root = json!({"dependencies":{"lib":"workspace:*"},"dependenciesMeta":{"lib":{"injected":true}}});
        let doc = json!({"lockfileVersion":"13.0","settings":settings,"projects":{
            ".":root,"lib":{"dependencies":{"member":spec}},"member":{"name":"member"}
        },"packages":{"lib@file:lib":{"dependencies":{"member":recorded}}}});
        let manifests = BTreeMap::from([
            (".".into(), root),
            (
                "lib".into(),
                json!({"name":"lib","version":"1.0.0","dependencies":{"member":spec}}),
            ),
            ("member".into(), json!({"name":"member","version":"1.0.0"})),
        ]);
        let check = |input: &Lockfile| {
            input.validate_workspace(
                &manifests,
                &BTreeSet::new(),
                &config,
                &BTreeMap::new(),
                Default::default(),
                |_| unreachable!(),
            )
        };
        let input = lock(doc.clone());
        assert!(check(&input).is_err());
        let ctx = locksmith::MergeContext {
            target: locksmith::MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&config; 3],
            configuration: &config,
            patches: &BTreeMap::new(),
            registry: None,
        };
        let merged = locksmith::merge(&input, &input, &input, Some(&ctx)).unwrap();
        let repaired = locksmith::repair(
            &doc.to_string(),
            &locksmith::RepairContext {
                manifests: &manifests,
                configuration: &config,
                patches: &BTreeMap::new(),
                parents: &[],
                registry: None,
                no_orphans: true,
            },
        )
        .unwrap();
        for result in [merged, repaired] {
            let installed = Lockfile::parse(&roundtrip(&result)).unwrap();
            check(&installed).unwrap();
            let project = installed.project().unwrap();
            assert_eq!(
                project["importers"]["lib"]["dependencies"]["member"]["version"],
                "link:../member"
            );
            assert_eq!(
                project["snapshots"]["lib@file:lib"]["dependencies"]["member"],
                "link:member"
            );
        }
    }
}

#[test]
fn injected_optional_duplicates_select_once_with_the_directory_precedence() {
    for runner in ["12.19.0", "12.29.0"] {
        let cfg = WorkspaceConfig::from_pnpm_version(
            &json!({"lockfile":{"format":"v13"},"dedupeInjectedDeps":false}),
            &runner.parse().unwrap(),
        )
        .unwrap();
        let (settings, selected) = if runner == "12.19.0" {
            (
                json!({"autoInstallPeers":true,"excludeLinksFromLockfile":false}),
                json!("2.0.0"),
            )
        } else {
            (
                json!({"autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":false,
              "dedupePeerDependents":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":false}),
                json!({"specifier":"^2","version":"2.0.0"}),
            )
        };
        let root = json!({"dependencies":{"lib":"workspace:*"},"dependenciesMeta":{"lib":{"injected":true}}});
        let lock = lock(json!({"lockfileVersion":"13.0","settings":settings,
            "projects":{".":root,"lib":{"optionalDependencies":{"a":{"specifier":"^1","version":"1.0.0"}}}},
            "packages":{"lib@file:lib":{"optionalDependencies":{"a":selected}},
            "a@1.0.0":{"integrity":"sha512-one","optional":true},"a@2.0.0":{"integrity":"sha512-two","optional":true}}
        }));
        let manifests = BTreeMap::from([
            (".".into(), root),
            (
                "lib".into(),
                json!({"name":"lib","version":"1.0.0","dependencies":{"a":"^2"},"optionalDependencies":{"a":"^1"}}),
            ),
        ]);
        let ctx = locksmith::MergeContext {
            target: locksmith::MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&cfg; 3],
            configuration: &cfg,
            patches: &BTreeMap::new(),
            registry: None,
        };
        let merged = locksmith::merge(&lock, &lock, &lock, Some(&ctx)).unwrap();
        let output = Lockfile::parse(&roundtrip(&merged)).unwrap();
        output
            .validate_workspace(
                &manifests,
                &BTreeSet::new(),
                &cfg,
                &BTreeMap::new(),
                Default::default(),
                |_| unreachable!(),
            )
            .unwrap();
        let project = output.project().unwrap();
        assert_eq!(
            project["importers"]["lib"]["optionalDependencies"]["a"]["version"],
            "1.0.0"
        );
        assert_eq!(
            project["snapshots"]["lib@file:lib"]["optionalDependencies"]["a"],
            "2.0.0"
        );
    }
}

#[test]
fn directory_links_to_non_members_are_checked_even_when_the_specifier_is_current() {
    let cfg = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"}}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    let root = json!({"dependencies":{"lib":"file:lib"}});
    let input = |dep: Value| {
        lock(json!({"lockfileVersion":"13.0",
            "settings":{"autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":true,"dedupePeerDependents":true,
                  "excludeLinksFromLockfile":false,"linkWorkspacePackages":false},
            "projects":{".":root},"packages":{"lib@file:lib":{"dependencies":{"external":dep}}}
        }))
    };
    let manifests = BTreeMap::from([(".".into(), root.clone())]);
    let valid = input(json!({"specifier":"link:../../vendor","version":"link:../vendor"}));
    let error = valid
        .validate_workspace(
            &manifests,
            &BTreeSet::new(),
            &cfg,
            &BTreeMap::new(),
            Default::default(),
            |id| Err(locksmith::LockfileError::InvalidManifest(id.to_owned())),
        )
        .unwrap_err();
    assert!(matches!(error,locksmith::LockfileError::InvalidManifest(id) if id == "lib"));
    let check = |dep: Value| {
        input(dep).validate_workspace(
            &manifests,
            &BTreeSet::new(),
            &cfg,
            &BTreeMap::new(),
            Default::default(),
            |_| {
                Ok(Some(
                    json!({"name":"lib","dependencies":{"external":"link:../../vendor"}}),
                ))
            },
        )
    };
    check(json!({"specifier":"link:../../vendor","version":"link:../vendor"})).unwrap();
    assert!(check(json!({"specifier":"link:../../vendor","version":"link:vendor"})).is_err());
    assert!(check(json!({"specifier":"link:../../vendor"})).is_err());
    let rules = json!({"external:peer":"-"});
    let cfg = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"},"overrides":rules}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    for (pin, ok) in [
        (json!({"specifier":"link:../../vendor"}), false),
        (
            json!({"specifier":"link:../../vendor","version":"link:../vendor"}),
            true,
        ),
    ] {
        let doc = lock(json!({"lockfileVersion":"13.0",
            "settings":{"autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":true,"dedupePeerDependents":true,
            "excludeLinksFromLockfile":false,"linkWorkspacePackages":false,"overrides":rules},
            "projects":{".":root},"packages":{"lib@file:lib":{"dependencies":{"external":pin}}}
        }));
        let result = doc.validate_workspace(&manifests, &BTreeSet::new(), &cfg, &BTreeMap::new(),
            Default::default(), |_| Ok(Some(json!({"name":"lib","dependencies":{"external":"link:../../vendor"},"peerDependencies":{"external":"*"}}))));
        assert_eq!(result.is_ok(), ok, "{result:?}");
    }
}

#[test]
fn an_injected_named_workspace_request_keeps_its_root_relative_target() {
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"},"dedupeInjectedDeps":false}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    let root =
        json!({"dependencies":{"lib":"workspace:*"},"dependenciesMeta":{"lib":{"injected":true}}});
    let input = lock(
        json!({"lockfileVersion":"13.0","settings":{"autoDedupe":false,"autoInstallPeers":true,
         "dedupeInjectedDeps":false,"dedupePeerDependents":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":false},
        "projects":{".":root,"lib":{"dependencies":{"member":"workspace:*"}},"member":{"name":"member"}},
        "packages":{"lib@file:lib":{"dependencies":{"member":{"specifier":"workspace:*","version":"link:member"}}}}}),
    );
    let manifests = BTreeMap::from([
        (".".into(), root),
        (
            "lib".into(),
            json!({"name":"lib","version":"1.0.0","dependencies":{"member":"workspace:*"}}),
        ),
        ("member".into(), json!({"name":"member","version":"1.0.0"})),
    ]);
    input
        .validate_workspace(
            &manifests,
            &BTreeSet::new(),
            &config,
            &BTreeMap::new(),
            Default::default(),
            |_| unreachable!(),
        )
        .unwrap();
    let ctx = locksmith::MergeContext {
        target: locksmith::MergeTarget::Ours,
        manifests: &manifests,
        configurations: [&config; 3],
        configuration: &config,
        patches: &BTreeMap::new(),
        registry: None,
    };
    let merged = locksmith::merge(&input, &input, &input, Some(&ctx)).unwrap();
    assert_eq!(
        merged.project().unwrap()["snapshots"]["lib@file:lib"]["dependencies"]["member"],
        "link:member"
    );
    roundtrip(&merged);
}

#[test]
fn early_directory_children_are_checked_on_each_reachable_snapshot() {
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"}}),
        &"12.19.0".parse().unwrap(),
    )
    .unwrap();
    let root = json!({"dependencies":{"lib":"file:lib","host":"1.0.0"}});
    let member = json!({"name":"lib","dependencies":{"a":"^1"},
        "peerDependencies":{"host":"*"},"optionalDependencies":{"missing":"^1"}});
    let variant = |host: &str, a: &str| json!({"peerDependencies":{"host":{"version":host}},"dependencies":{"a":a}});
    let mut doc = json!({"lockfileVersion":"13.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
    "projects":{".":root},"packages":{
        "lib@file:lib":{"peerDependencies":{"host":"*"},"snapshots":[variant("1.0.0","1.1.0"),variant("2.0.0","2.0.0")]},
        "a@1.0.0":{"integrity":"sha512-a"},"a@1.1.0":{"integrity":"sha512-minor"},"a@2.0.0":{"integrity":"sha512-major"},
        "host@1.0.0":{"integrity":"sha512-host"},"host@2.0.0":{"integrity":"sha512-new"}
    }});
    let check = |doc: &Value| {
        lock(doc.clone()).validate_workspace(
            &doc["projects"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(id, p)| (id.clone(), p.clone()))
                .collect(),
            &BTreeSet::new(),
            &config,
            &BTreeMap::new(),
            Default::default(),
            |_| Ok(Some(member.clone())),
        )
    };
    check(&doc).unwrap();
    doc["projects"]["other"] = json!({"dependencies":{"lib":"file:lib","host":"2.0.0"}});
    doc["packages"]["lib@file:lib"]["snapshots"][1]["dependencies"]["a"] = "1.0.0".into();
    check(&doc).unwrap();
    doc["packages"]["lib@file:lib"]["snapshots"][1]["dependencies"]["a"] = "2.0.0".into();
    assert!(check(&doc).is_err());
    doc["packages"]["lib@file:lib"]["snapshots"][1]["dependencies"]["a"] = "1.0.0".into();
    doc["packages"]["lib@file:lib"]["snapshots"][0]["dependencies"]["a"] = "2.0.0".into();
    assert!(check(&doc).is_err());
    // A shared child is restored over any variant-specific entry.
    doc["packages"]["lib@file:lib"]["dependencies"] = json!({"a":"1.0.0"});
    check(&doc).unwrap();
    doc["packages"]["lib@file:lib"]["dependencies"]["missing"] = "1.0.0".into();
    doc["packages"]["missing@1.0.0"] = json!({"integrity":"sha512-m"});
    assert!(check(&doc).is_err());
}

#[test]
fn directory_targets_use_the_catalog_range_and_real_local_member() {
    let cfg = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"},"linkWorkspacePackages":true,"catalog":{"a":"^1"}}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    let root = json!({"dependencies":{"lib":"file:lib"}});
    let check = |spec: &str, pin: &str, member_version: &str, injected: bool| {
        let input = lock(
            json!({"lockfileVersion":"13.0","settings":{"autoDedupe":false,"autoInstallPeers":true,
            "dedupeInjectedDeps":true,"dedupePeerDependents":true,"excludeLinksFromLockfile":false,
            "linkWorkspacePackages":true,"catalogs":{"default":{"a":{"specifier":"^1","version":"1.0.0"}}}},
            "projects":{".":root},"packages":{
                "lib@file:lib":{"dependencies":{"a":{"specifier":spec,"version":pin,"injected":injected}}},
                "a@1.0.0":{"integrity":"sha512-one"},"a@1.1.0":{"integrity":"sha512-minor"},
                "a@2.0.0":{"integrity":"sha512-two"},"a@file:member":{},"a@file:other":{}
            }}),
        );
        input.validate_workspace(
            &BTreeMap::from([(".".into(),root.clone())]), &BTreeSet::new(),&cfg,&BTreeMap::new(),
            Default::default(),|id| Ok(Some(if id=="lib" {
                json!({"name":"lib","dependencies":{"a":spec},"dependenciesMeta":{"a":{"injected":injected}}})
            } else {json!({"name":"a","version":member_version})})))
    };
    check("catalog:", "1.1.0", "1.0.0", false).unwrap();
    assert!(check("catalog:", "2.0.0", "1.0.0", false).is_err());
    check("workspace:../member", "link:member", "1.0.0", false).unwrap();
    check("workspace:../member", "file:member", "1.0.0", true).unwrap();
    assert!(check("workspace:../member", "1.0.0", "1.0.0", true).is_err());
    assert!(check("workspace:../member", "file:missing", "1.0.0", true).is_err());
    assert!(check("workspace:../member", "link:member", "1.0.0", true).is_err());
    assert!(check("workspace:../member", "file:member", "1.0.0", false).is_err());
    check("../member", "file:member", "1.0.0", true).unwrap();
    assert!(check("../member", "file:other", "1.0.0", true).is_err());
    assert!(check("../member", "file:member", "1.0.0", false).is_err());
    check("../member", "link:member", "1.0.0", false).unwrap();
    assert!(check("link:../member", "file:member", "1.0.0", false).is_err());
    check("^1", "link:member", "1.0.0", false).unwrap();
    assert!(check("^1", "link:member", "2.0.0", false).is_err());
    assert!(check("^1", "file:member", "1.0.0", false).is_err());
    check("latest", "file:member", "1.0.0", true).unwrap();
}

#[test]
fn a_merged_directory_uses_the_encoding_of_its_declarations() {
    let make = |lib: Value| {
        lock(
            json!({"lockfileVersion":"13.0","projects":{".":{"dependencies":{"lib":"file:lib"}}},
        "packages":{"lib@file:lib":lib,"a@1.0.0":{"integrity":"sha512-a"}}}),
        )
    };
    let legacy = make(
        json!({"specifiers":{"dependencies":{"a":"^1"},"manifestSource":"workspace"},"dependencies":{"a":"1.0.0"}}),
    );
    let inline =
        make(json!({"dependencies":{"a":{"specifier":"^1","version":"1.0.0","injected":true}}}));
    for (before, after) in [(&legacy, &inline), (&inline, &legacy)] {
        let output = locksmith::merge(before, before, after, None).unwrap();
        let encoded = Lockfile::parse(&roundtrip(&output)).unwrap();
        assert_eq!(
            encoded.project().unwrap()["packages"],
            after.project().unwrap()["packages"]
        );
    }
}

#[test]
fn an_injected_directory_tracks_removals_additions_and_dependency_group_changes() {
    for runner in ["12.19.0", "12.29.0"] {
        let cfg = WorkspaceConfig::from_pnpm_version(
            &json!({"lockfile":{"format":"v13"},"dedupeInjectedDeps":false}),
            &runner.parse().unwrap(),
        )
        .unwrap();
        let mut settings = json!({"autoInstallPeers":true,"excludeLinksFromLockfile":false});
        if runner != "12.19.0" {
            settings = json!({"autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":false,
              "dedupePeerDependents":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":false});
        }
        let root = json!({"dependencies":{"lib":"workspace:*"},"dependenciesMeta":{"lib":{"injected":true}}});
        // The importer is up to date, but the installed directory still has
        // a removed child, a required copy of an optional child and no new child.
        let member =
            json!({"dependencies":{"new":"1.0.0"},"optionalDependencies":{"move":"1.0.0"}});
        let doc = json!({"lockfileVersion":"13.0","settings":settings,"projects":{".":root,"lib":member},
        "packages":{
            "lib@file:lib":{"peerDependencies":{"new":{"specifier":"*","optional":true}},"dependencies":{"old":"1.0.0","move":"1.0.0"}},
            "old@1.0.0":{"integrity":"sha512-old"},"new@1.0.0":{"integrity":"sha512-new"},
            "move@1.0.0":{"integrity":"sha512-move"}
        }});
        let input = lock(doc.clone());
        let mut manifest = member;
        manifest["peerDependenciesMeta"] = json!({"new":{"optional":true}});
        manifest["name"] = "lib".into();
        manifest["version"] = "1.0.0".into();
        let manifests = BTreeMap::from([(".".into(), root), ("lib".into(), manifest)]);
        let ctx = locksmith::MergeContext {
            target: locksmith::MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&cfg; 3],
            configuration: &cfg,
            patches: &BTreeMap::new(),
            registry: None,
        };
        let merged = locksmith::merge(&input, &input, &input, Some(&ctx)).unwrap();
        let repaired = locksmith::repair(
            &doc.to_string(),
            &locksmith::RepairContext {
                manifests: &manifests,
                configuration: &cfg,
                patches: &BTreeMap::new(),
                parents: &[],
                registry: None,
                no_orphans: true,
            },
        )
        .unwrap();
        for result in [merged, repaired] {
            let output = Lockfile::parse(&roundtrip(&result)).unwrap();
            let project = output.project().unwrap();
            assert_eq!(
                project["snapshots"]["lib@file:lib"]["dependencies"],
                json!({"new":"1.0.0"})
            );
            assert_eq!(
                project["snapshots"]["lib@file:lib"]["optionalDependencies"],
                json!({"move":"1.0.0"})
            );
            assert!(project["packages"].get("old@1.0.0").is_none());
            assert_eq!(project["snapshots"]["move@1.0.0"]["optional"], true);
            output
                .validate_workspace(
                    &manifests,
                    &BTreeSet::new(),
                    &cfg,
                    &BTreeMap::new(),
                    Default::default(),
                    |_| unreachable!(),
                )
                .unwrap();
        }
    }
}

#[test]
fn repair_keeps_local_variants_distinct_and_ignores_retired_installations() {
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"},"dedupeInjectedDeps":false}),
        &"12.19.0".parse().unwrap(),
    )
    .unwrap();
    let app = |version: &str| json!({"dependencies":{"lib":"workspace:*","host":version},"dependenciesMeta":{"lib":{"injected":true}}});
    let variant = |host: &str, pin: &str| json!({"peerDependencies":{"host":{"version":host}},"dependencies":{"a":pin,"gone":"1.0.0"}});
    let doc = json!({"lockfileVersion":"13.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
        "projects":{".":app("1.0.0"), "other":app("2.0.0"),
            "lib":{"dependencies":{"a":{"specifier":"^1","version":"1.0.0"},"common":"1.0.0"}}},
        "packages":{
            "lib@file:lib":{"peerDependencies":{"host":"*"},"dependencies":{"common":"1.0.0"},
                "snapshots":[variant("1.0.0","1.0.0"),variant("2.0.0","1.1.0"),variant("3.0.0","2.0.0")]},
            "a@1.0.0":{"integrity":"sha512-a1"},"a@1.1.0":{"integrity":"sha512-a11"},"a@2.0.0":{"integrity":"sha512-a2"},
            "common@1.0.0":{"integrity":"sha512-common"},"gone@1.0.0":{"integrity":"sha512-gone"},
            "host@1.0.0":{"integrity":"sha512-host1"},"host@2.0.0":{"integrity":"sha512-host2"},"host@3.0.0":{"integrity":"sha512-host3"}
        }
    });
    let manifests = BTreeMap::from([
        (".".into(), app("1.0.0")),
        ("other".into(), app("2.0.0")),
        (
            "lib".into(),
            json!({"name":"lib","version":"1.0.0",
            "dependencies":{"a":"^1","common":"1.0.0"},"peerDependencies":{"host":"*"}}),
        ),
    ]);
    let repaired = locksmith::repair(
        &doc.to_string(),
        &locksmith::RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: false,
        },
    )
    .unwrap();
    let actual = Lockfile::parse(
        &repaired
            .to_yaml(FormatOptions {
                canonical: true,
                ..Default::default()
            })
            .unwrap(),
    )
    .unwrap();
    let snapshots = &actual.project().unwrap()["snapshots"];
    for (host, a) in [("1.0.0", "1.0.0"), ("2.0.0", "1.1.0"), ("3.0.0", "2.0.0")] {
        let deps = &snapshots[format!("lib@file:lib(host@{host})")]["dependencies"];
        assert_eq!(deps["a"], a);
        assert_eq!(deps["common"], "1.0.0");
        assert_eq!(deps.get("gone").is_some(), host == "3.0.0");
    }
}

#[test]
fn a_directory_peer_can_supply_a_declared_child_without_an_ordinary_pin() {
    let cfg = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"}}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    let root = json!({"dependencies":{"host":"1.0.0","lib":"file:lib"}});
    let input = lock(json!({"lockfileVersion":"13.0",
        "settings":{"autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":true,
        "dedupePeerDependents":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":false},
        "projects":{".":root,"lib":{"dependencies":{"host":{"specifier":"^2","version":"2.0.0"}}}},"packages":{
           "lib@file:lib":{"dependencies":{"host":{"specifier":"^2","version":"1.0.0"}},
              "peerDependencies":{"host":{"specifier":"*","version":"1.0.0"}}},
           "host@1.0.0":{"integrity":"sha512-host"},"host@2.0.0":{"integrity":"sha512-host-2"}
        }
    }));
    // The member itself selects 2, while the injected copy gets the
    // consuming project's host 1 through its peer declaration.
    let manifests = BTreeMap::from([
        (".".into(), root),
        (
            "lib".into(),
            json!({"name":"lib","dependencies":{"host":"^2"},"peerDependencies":{"host":"*"}}),
        ),
    ]);
    input
        .validate_workspace(
            &manifests,
            &BTreeSet::new(),
            &cfg,
            &BTreeMap::new(),
            Default::default(),
            |_| unreachable!(),
        )
        .unwrap();
    let repaired = locksmith::repair(
        &input.to_yaml(Default::default()).unwrap(),
        &locksmith::RepairContext {
            manifests: &manifests,
            configuration: &cfg,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: false,
        },
    )
    .unwrap();
    assert!(input.documents_equal(&repaired));
}

#[test]
fn an_importer_pin_cannot_substitute_for_a_different_directory_request() {
    let cfg = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"},"dedupeInjectedDeps":false}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    let root =
        json!({"dependencies":{"lib":"workspace:*"},"dependenciesMeta":{"lib":{"injected":true}}});
    let manifests = BTreeMap::from([
        (".".into(), root.clone()),
        (
            "lib".into(),
            json!({"name":"lib","version":"1.0.0",
            "dependencies":{"a":"^2"},"optionalDependencies":{"a":"^1"}}),
        ),
    ]);
    let document = |lib: Value| {
        json!({"lockfileVersion":"13.0","settings":{"autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":false,
            "dedupePeerDependents":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":false},
            "projects":{".":root,"lib":{"optionalDependencies":{"a":{"specifier":"^1","version":"1.0.0"}}}},
            "packages":{"lib@file:lib":lib, "a@1.0.0":{"integrity":"sha512-a","optional":true}}})
    };
    let repair = |lib: Value| {
        let doc = document(lib);
        locksmith::repair(
            &doc.to_string(),
            &locksmith::RepairContext {
                manifests: &manifests,
                configuration: &cfg,
                patches: &BTreeMap::new(),
                parents: &[],
                registry: None,
                no_orphans: true,
            },
        )
    };
    // The workspace records the optional range. The injected copy uses the production range.
    let absent = repair(json!({})).unwrap();
    assert!(
        absent.project().unwrap()["snapshots"]["lib@file:lib"]
            .get("optionalDependencies")
            .is_none()
    );
    // An explicitly declared optional child can also be absent from
    // this installation even when its importer carries a pin.
    let omitted = repair(json!({"optionalDependencies":{"a":{"specifier":"^2"}}})).unwrap();
    assert!(
        omitted.project().unwrap()["snapshots"]["lib@file:lib"]
            .get("optionalDependencies")
            .is_none()
    );
    let stale = json!({"optionalDependencies":{"a":{"specifier":"^1","version":"1.0.0"}}});
    let input = lock(document(stale.clone()));
    let merged = locksmith::merge(
        &input,
        &input,
        &input,
        Some(&locksmith::MergeContext {
            target: locksmith::MergeTarget::Ours,
            manifests: &manifests,
            configuration: &cfg,
            configurations: [&cfg; 3],
            patches: &BTreeMap::new(),
            registry: None,
        }),
    );
    assert!(
        matches!(
            merged,
            Err(locksmith::LockfileError::ResolutionRequired { .. })
        ),
        "{merged:?}"
    );
    let conflict = repair(stale);
    assert!(
        matches!(
            conflict,
            Err(locksmith::LockfileError::ResolutionRequired { .. })
        ),
        "{conflict:?}"
    );
}

#[test]
fn repair_preserves_a_migrated_directory_without_recorded_declarations() {
    let cfg = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"}}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    let root = json!({"dependencies":{"lib":"file:lib"}});
    let input = lock(json!({"lockfileVersion":"13.0",
        "settings":{"autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":true,
        "dedupePeerDependents":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":false},
        "projects":{".":root},"packages":{
           "lib@file:lib":{"dependencies":{"a":{"version":"1.0.0"}}},
           "a@1.0.0":{"integrity":"sha512-a"}
        }
    }));
    let repaired = locksmith::repair(
        &input.to_yaml(Default::default()).unwrap(),
        &locksmith::RepairContext {
            manifests: &BTreeMap::from([(".".into(), root)]),
            configuration: &cfg,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: false,
        },
    )
    .unwrap();
    let wire: Value = serde_saphyr::from_str(&roundtrip(&repaired)).unwrap();
    assert_eq!(
        wire["packages"]["lib@file:lib"]["dependencies"]["a"],
        json!({"version":"1.0.0"})
    );
}

#[test]
fn directory_edits_use_compatible_pins_in_snapshot_coordinates() {
    let root =
        json!({"dependencies":{"lib":"workspace:*"},"dependenciesMeta":{"lib":{"injected":true}}});
    for runner in ["12.19.0", "12.29.0"] {
        let config = WorkspaceConfig::from_pnpm_version(
            &json!({"lockfile":{"format":"v13"},"dedupeInjectedDeps":false}),
            &runner.parse().unwrap(),
        )
        .unwrap();
        let mut settings = json!({"autoInstallPeers":true,"excludeLinksFromLockfile":false});
        let early = runner == "12.19.0";
        if !early {
            settings = json!({"autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":false,
                "dedupePeerDependents":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":false});
        }
        for injected in [true, false] {
            let lib = json!({"name":"lib","version":"1.0.0",
                "dependencies":{"a":"^2","b":"^1","outside":"link:../vendor","widget":"workspace:*"},
                "dependenciesMeta":{"widget":{"injected":injected}}});
            let manifests = BTreeMap::from([
                (".".into(), root.clone()),
                ("lib".into(), lib),
                ("widget".into(), json!({"name":"widget","version":"1.0.0"})),
            ]);
            let project = if injected {
                "file:widget"
            } else {
                "link:../widget"
            };
            let old = if injected {
                "link:widget"
            } else {
                "file:widget"
            };
            let expected = if injected {
                "file:widget"
            } else {
                "link:widget"
            };
            let deps = if early {
                json!({"a":"1.0.0","b":"1.0.0","widget":old})
            } else {
                json!({
                    "a":{"specifier":"^2","version":"1.0.0"},"b":{"specifier":"^1","version":"1.0.0"},
                    "widget":{"specifier":"workspace:*","version":old,"injected":!injected}
                })
            };
            let doc = json!({"lockfileVersion":"13.0","settings":settings,
                "projects":{".":root,"widget":{},"lib":{"dependencies":{
                "a":{"specifier":"^2","version":"2.0.0"},"b":{"specifier":"^1","version":"1.1.0"},
                "widget":{"specifier":"workspace:*","version":project},
                "outside":"link:../vendor"},"dependenciesMeta":{"widget":{"injected":injected}}}},
                "packages":{"lib@file:lib":{"dependencies":deps},"widget@file:widget":{},
                "a@1.0.0":{"integrity":"sha512-old"},"a@2.0.0":{"integrity":"sha512-new"},
                "b@1.0.0":{"integrity":"sha512-retained"},"b@1.1.0":{"integrity":"sha512-drift"}}});
            let merge = locksmith::MergeContext {
                target: locksmith::MergeTarget::Ours,
                manifests: &manifests,
                configuration: &config,
                configurations: [&config; 3],
                patches: &BTreeMap::new(),
                registry: None,
            };
            let repair = locksmith::RepairContext {
                manifests: &manifests,
                configuration: &config,
                patches: &BTreeMap::new(),
                registry: None,
                parents: &[],
                no_orphans: true,
            };
            let input = lock(doc.clone());
            for result in [
                locksmith::repair(&doc.to_string(), &repair),
                locksmith::merge(&input, &input, &input, Some(&merge)),
            ] {
                let result = result.unwrap();
                let project = result.project().unwrap();
                assert_eq!(
                    project["snapshots"]["lib@file:lib"]["dependencies"],
                    json!({"a":"2.0.0","b":"1.0.0","outside":"link:vendor","widget":expected}),
                    "{runner} {injected}"
                );
                assert_eq!(
                    project["importers"]["lib"]["dependencies"]["outside"]["version"],
                    "link:../vendor"
                );
                result
                    .validate_workspace(
                        &manifests,
                        &BTreeSet::new(),
                        &config,
                        &BTreeMap::new(),
                        Default::default(),
                        |_| Ok(None),
                    )
                    .unwrap();
                roundtrip(&result);
            }
        }
    }
}

#[test]
fn recorded_directory_url_can_pin_an_ordinary_registry_version() {
    // A URL matching the registry tarball can have a plain version and
    // integrity. Only the recorded declaration then identifies the URL.
    let url = "https://registry.npmjs.org/a/-/a-1.0.0.tgz";
    let root = json!({"dependencies":{"lib":"file:lib"}});
    let lib = json!({"name":"lib","dependencies":{"a":url}});
    let dep = json!({"specifier":url,"version":"1.0.0"});
    let doc = json!({"lockfileVersion":"13.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
        "projects":{".":root,"lib":{"dependencies":{"a":dep}}},
        "packages":{"lib@file:lib":{"dependencies":{"a":dep}},"a@1.0.0":{"integrity":"sha512-a"}}});
    let config = WorkspaceConfig::from_pnpm(&json!({"lockfile":{"format":"v13"}})).unwrap();
    let manifests = BTreeMap::from([(".".into(), root), ("lib".into(), lib)]);
    let repair = locksmith::RepairContext {
        manifests: &manifests,
        configuration: &config,
        patches: &BTreeMap::new(),
        registry: None,
        parents: &[],
        no_orphans: true,
    };
    let repaired = locksmith::repair(&doc.to_string(), &repair).unwrap();
    assert_eq!(roundtrip(&repaired), roundtrip(&lock(doc.clone())));
    let mut wrong = doc;
    wrong["packages"]["a@1.0.0"]["resolution"] = json!({"tarball":"https://example.org/wrong.tgz"});
    assert!(locksmith::repair(&wrong.to_string(), &repair).is_err());
}

#[test]
fn a_published_directory_uses_the_root_override_and_lockfile_relative_pin() {
    let base = std::env::current_dir().unwrap();
    let root = base.join("missing/../.");
    let overrides = json!({"a":"link:vendor"});
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"},"dedupeInjectedDeps":false,"overrides":overrides}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"dependencies":{"lib":"workspace:*"},"dependenciesMeta":{"lib":{"injected":true}}}),
        ),
        (
            "lib".into(),
            json!({"name":"lib","version":"1.0.0","publishConfig":{"directory":"dist"},"dependencies":{"a":"^2"}}),
        ),
    ]);
    let input = json!({"lockfileVersion":"13.0","settings":{"autoDedupe":false,"autoInstallPeers":true,
        "dedupeInjectedDeps":false,"dedupePeerDependents":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":false,"overrides":overrides},
        "projects":{".":{"dependencies":{"lib":{"specifier":"workspace:*","injected":true}}},
            "lib":{"publishDirectory":"dist","dependencies":{"a":"link:../vendor"}}},
        "packages":{"lib@file:lib/dist":{"dependencies":{"a":{"specifier":"link:../../vendor","version":"link:vendor"}}}}});
    let context = locksmith::RepairContext {
        manifests: &manifests,
        configuration: &config,
        patches: &BTreeMap::new(),
        parents: &[],
        registry: None,
        no_orphans: true,
    };
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let unrepresentable = root.join(std::ffi::OsStr::from_bytes(&[0xff]));
        let repair = locksmith::RepairInput::parse(&input.to_string()).unwrap();
        assert!(matches!(
            repair.with_lockfile_dir(unrepresentable).apply(&context),
            Err(locksmith::LockfileError::WorkspaceInput(_))
        ));
    }
    let repair = locksmith::RepairInput::parse(&input.to_string()).unwrap();
    let output = repair
        .with_lockfile_dir(root.clone())
        .apply(&context)
        .unwrap();
    let doc = output.project().unwrap();
    assert_eq!(
        doc["packages"]["lib@file:lib/dist"]["specifiers"]["dependencies"]["a"],
        format!("link:{}", base.join("vendor").display())
    );
    assert_eq!(
        doc["snapshots"]["lib@file:lib/dist"]["dependencies"]["a"],
        "link:vendor"
    );
}

#[test]
fn an_injected_publish_directory_moves_each_pin_to_its_declared_group_once() {
    let cfg = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"},"dedupeInjectedDeps":false}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    let root =
        json!({"dependencies":{"lib":"workspace:*"},"dependenciesMeta":{"lib":{"injected":true}}});
    let member = json!({"name":"lib","version":"1.0.0","publishConfig":{"directory":"dist"},
         "dependencies":{"prod":"^1"},"optionalDependencies":{"keep":"^1","replace":"^2"}});
    let manifests = BTreeMap::from([(".".into(), root.clone()), ("lib".into(), member)]);
    let spec = |n: &str| json!({"specifier":format!("^{n}"),"version":format!("{n}.0.0")});
    let doc = json!({"lockfileVersion":"13.0","settings":{"autoDedupe":false,"autoInstallPeers":true,
        "dedupeInjectedDeps":false,"dedupePeerDependents":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":false},
        "projects":{".":root,"lib":{"publishDirectory":"dist","dependencies":{"prod":spec("1")},
            "optionalDependencies":{"keep":spec("1"),"replace":spec("2")}}},
        "packages":{"lib@file:lib/dist":{
            "dependencies":{"prod":{"specifier":"^1"},"keep":{"version":"1.0.0"},"replace":{"version":"1.0.0"}},
            "optionalDependencies":{"prod":{"version":"1.0.0"},"keep":{"specifier":"^1"},"replace":{"specifier":"^2"}}},
            "prod@1.0.0":{"integrity":"sha512-prod"},"keep@1.0.0":{"integrity":"sha512-keep","optional":true},
            "replace@1.0.0":{"integrity":"sha512-old"},"replace@2.0.0":{"integrity":"sha512-new","optional":true}}});
    let mut doc = doc;
    doc["projects"]["lib"]["dependencies"]["local"] = "link:./vendor".into();
    doc["packages"]["lib@file:lib/dist"]["dependencies"]["local"] =
        json!({"specifier":"link:./vendor","version":"link:lib/dist/vendor"});
    let mut manifests = manifests;
    manifests.get_mut("lib").unwrap()["dependencies"]["local"] = "link:./vendor".into();
    let context = locksmith::RepairContext {
        manifests: &manifests,
        configuration: &cfg,
        patches: &BTreeMap::new(),
        parents: &[],
        registry: None,
        no_orphans: true,
    };
    let repaired = locksmith::repair(&doc.to_string(), &context).unwrap();
    let body = &repaired.project().unwrap()["snapshots"]["lib@file:lib/dist"];
    assert_eq!(
        body["dependencies"],
        json!({"prod":"1.0.0","local":"link:lib/dist/vendor"})
    );
    assert_eq!(
        body["optionalDependencies"],
        json!({"keep":"1.0.0","replace":"2.0.0"})
    );
    repaired
        .validate_workspace(
            &manifests,
            &BTreeSet::new(),
            &cfg,
            &BTreeMap::new(),
            Default::default(),
            |_| panic!("the publishing project is in the workspace"),
        )
        .unwrap();
    let clean = roundtrip(&repaired);
    assert!(repaired.documents_equal(&locksmith::repair(&clean, &context).unwrap()));
}

#[test]
fn a_directory_uses_its_importer_when_the_artifact_or_local_version_is_unverified() {
    let cfg = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"},"dedupeInjectedDeps":false}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    let right = "https://example.org/right.tgz";
    let wrong = "https://example.org/wrong.tgz";
    let root =
        json!({"dependencies":{"lib":"workspace:*"},"dependenciesMeta":{"lib":{"injected":true}}});
    let manifest = json!({"name":"lib","version":"1.0.0","dependencies":{"a":"^1","b":right},
        "peerDependenciesMeta":{"b":{"optional":true}},
        "dependenciesMeta":{"a":{"injected":true}}});
    let manifests = BTreeMap::from([(".".into(), root.clone()), ("lib".into(), manifest)]);
    let doc = json!({"lockfileVersion":"13.0","settings":{"autoDedupe":false,"autoInstallPeers":true,
        "dedupeInjectedDeps":false,"dedupePeerDependents":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":false},
        "projects":{".":root,"lib":{"dependencies":{"a":{"specifier":"^1","version":"1.0.0","injected":true},"b":right}}},
        "packages":{"lib@file:lib":{"peerDependencies":{"b":{"specifier":"*","optional":true}},
            "dependencies":{
                "a":{"specifier":"^1","version":"file:vendor","injected":true},
                "b":{"specifier":right,"version":wrong}}},
            "a@file:vendor":{"dependencies":{}},"a@1.0.0":{"integrity":"sha512-a"},
            format!("b@{right}"):{"version":"1.0.0","resolution":{"tarball":right},"integrity":"sha512-b"},
            format!("b@{wrong}"):{"version":"2.0.0","resolution":{"tarball":wrong},"integrity":"sha512-other"}}});
    let check = |lock: &Lockfile, version: Option<&str>| {
        lock.validate_workspace(
            &manifests,
            &BTreeSet::new(),
            &cfg,
            &BTreeMap::new(),
            Default::default(),
            |id| {
                assert_eq!(id, "vendor");
                Ok(version.map(|value| json!({"name":"a","version":value})))
            },
        )
    };
    assert!(check(&lock(doc.clone()), Some("1.0.0")).is_err());
    let mut local = doc.clone();
    local["packages"]["lib@file:lib"]["dependencies"]["b"] = right.into();
    let input = lock(local.clone());
    let repair = locksmith::RepairInput::parse(&local.to_string()).unwrap();
    let context = locksmith::RepairContext {
        manifests: &manifests,
        configuration: &cfg,
        patches: &BTreeMap::new(),
        registry: None,
        parents: &[],
        no_orphans: true,
    };
    for (version, expected) in [("1.0.0", "file:vendor"), ("2.0.0", "1.0.0")] {
        let reader = |id: &str| {
            assert_eq!(id, "vendor");
            Ok(Some(json!({"name":"a","version":version})))
        };
        let repaired = repair
            .apply_with_linked_manifests(&context, reader)
            .unwrap();
        assert_eq!(
            repaired.project().unwrap()["snapshots"]["lib@file:lib"]["dependencies"]["a"],
            expected
        );
    }
    check(&input, None).unwrap();
    check(&input, Some("1.0.0")).unwrap();
    assert!(check(&input, Some("2.0.0")).is_err());
    let repaired = locksmith::repair(
        &doc.to_string(),
        &locksmith::RepairContext {
            manifests: &manifests,
            configuration: &cfg,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: true,
        },
    )
    .unwrap();
    assert_eq!(
        repaired.project().unwrap()["snapshots"]["lib@file:lib"]["dependencies"],
        json!({"a":"1.0.0","b":right})
    );
    check(
        &Lockfile::parse(&roundtrip(&repaired)).unwrap(),
        Some("2.0.0"),
    )
    .unwrap();
}

#[test]
fn a_non_member_directory_uses_its_own_manifest_and_pins() {
    let config = WorkspaceConfig::from_pnpm(&json!({"lockfile":{"format":"v13"}})).unwrap();
    let root = json!({"dependencies":{"lib":"file:vendor"}});
    let manifests = BTreeMap::from([(".".into(), root.clone())]);
    let input = json!({"lockfileVersion":"13.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
        "projects":{".":root},"packages":{"lib@file:vendor":{"dependencies":{"leaf":"1.0.0"}},"leaf@1.0.0":{"integrity":"sha512-a"}}});
    let context = locksmith::RepairContext {
        manifests: &manifests,
        configuration: &config,
        patches: &BTreeMap::new(),
        registry: None,
        parents: &[],
        no_orphans: true,
    };
    let repair = locksmith::RepairInput::parse(&input.to_string()).unwrap();
    for (manifest, keep) in [
        (json!({"name":"lib"}), false),
        (json!({"name":"lib","dependencies":{"leaf":"^1"}}), true),
    ] {
        let reader = |id: &str| {
            assert_eq!(id, "vendor");
            Ok(Some(manifest.clone()))
        };
        let output = repair
            .apply_with_linked_manifests(&context, reader)
            .unwrap();
        let result = Lockfile::parse(&roundtrip(&output)).unwrap();
        result
            .validate_workspace(
                &manifests,
                &BTreeSet::new(),
                &config,
                &BTreeMap::new(),
                Default::default(),
                reader,
            )
            .unwrap();
        assert_eq!(
            result.project().unwrap()["packages"]
                .get("leaf@1.0.0")
                .is_some(),
            keep
        );
    }
    for manifest in [
        None,
        Some(json!({"name":"lib","dependencies":{"other":"^2"}})),
        Some(json!({"name":"lib","peerDependencies":{"other":"*"}})),
    ] {
        assert!(matches!(
            repair.apply_with_linked_manifests(&context, |_| Ok(manifest.clone())),
            Err(locksmith::LockfileError::ResolutionRequired { .. })
        ));
    }
}

#[test]
fn duplicate_bootstrap_recovery_preserves_a_linked_manifest_error() {
    use locksmith::{LockfileError, MergeContext, MergeTarget};
    let project = json!({"lockfileVersion":"13.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
        "projects":{".":{"dependencies":{"lib":"file:vendor"}}},"packages":{"lib@file:vendor":{}}});
    let root = json!({"dependencies":{"lib":"file:vendor"}});
    let settings = json!({"lockfile":{"format":"v13"}});
    let manifests = BTreeMap::from([(".".into(), root.clone())]);
    let clean = project.to_string();
    let bootstrap = r#"{"lockfileVersion":"9.0","importers":{".":{"packageManagerDependencies":{"pnpm":{"specifier":"12.21.0","version":"12.21.0"}}}},"packages":{"pnpm@12.21.0":{"resolution":{}}},"snapshots":{"pnpm@12.21.0":{},"pnpm@12.21.0":{"optional":true}}}"#;
    let duplicate = format!("---\n{bootstrap}\n---\n{clean}\n");
    for base in [clean.as_str(), duplicate.as_str()] {
        let inputs = [base.into(), clean.as_str().into(), clean.as_str().into()];
        let (configs, config, merge) = MergeTarget::Ours
            .workspace_configurations(Some(&root), inputs, [&settings; 3], &settings)
            .unwrap();
        let context = MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: configs.each_ref(),
            configuration: &config,
            patches: &BTreeMap::new(),
            registry: None,
        };
        let errors = merge
            .merge_with_linked_manifests(&context, &std::env::current_dir().unwrap(), |id| {
                Err(LockfileError::WorkspaceInput(id.to_owned()))
            })
            .unwrap_err();
        assert!(
            matches!(errors.as_slice(),[LockfileError::WorkspaceInput(id)] if id=="vendor"),
            "{errors:?}"
        );
    }
}

#[test]
fn directory_reads_follow_only_the_remaining_dependencies() {
    use locksmith::{MergeContext, MergeTarget, RepairContext, RepairInput};
    let settings = json!({"lockfile":{"format":"v13"}});
    for remaining in [None, Some("a"), Some("parent")] {
        let mut root = json!({"dependencies":{"z":"file:vendor"}});
        if let Some(name) = remaining {
            root["dependencies"][name] = if name == "a" {
                "file:vendor/old"
            } else {
                "file:parent"
            }
            .into();
        }
        let manifests = BTreeMap::from([(".".into(), root.clone())]);
        let mut doc = json!({"lockfileVersion":"13.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "projects":{".":root},"packages":{
                "z@file:vendor":{"dependencies":{"a":{"specifier":"file:old","version":"file:vendor/old"}}},
                "a@file:vendor/old":{"dependencies":{"b":{"specifier":"file:child","version":"file:vendor/old/child"}}},
                "b@file:vendor/old/child":{}}});
        if remaining == Some("parent") {
            doc["packages"]["parent@file:parent"] = json!({"dependencies":{"a":{"specifier":"file:../vendor/old","version":"file:vendor/old"}}});
        }
        let text = doc.to_string();
        let (configs, config, merge) = MergeTarget::Ours
            .workspace_configurations(
                Some(&root),
                [text.as_str().into(); 3],
                [&settings; 3],
                &settings,
            )
            .unwrap();
        let patches = BTreeMap::new();
        let repair = RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &patches,
            parents: &[],
            registry: None,
            no_orphans: true,
        };
        let context = MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: configs.each_ref(),
            configuration: &config,
            patches: &patches,
            registry: None,
        };
        let read = |id: &str| {
            Ok(match id {
                "vendor" => Some(json!({"name":"z","version":"1.0.0"})),
                "parent" => Some(
                    json!({"name":"parent","version":"1.0.0","dependencies":{"a":"file:../vendor/old"}}),
                ),
                _ => None,
            })
        };
        let repaired = RepairInput::parse(&text)
            .unwrap()
            .apply_with_linked_manifests(&repair, read);
        let merged =
            merge.merge_with_linked_manifests(&context, &std::env::current_dir().unwrap(), read);
        if remaining.is_some() {
            let missing_child = |err: &locksmith::LockfileError| {
                matches!(err, locksmith::LockfileError::ResolutionRequired { path, .. }
                    if path == &["packages", "a@file:vendor/old"])
            };
            assert!(missing_child(&repaired.unwrap_err()));
            assert!(merged.unwrap_err().iter().any(missing_child));
            continue;
        }
        for lock in [repaired.unwrap(), merged.unwrap()] {
            let result = Lockfile::parse(&roundtrip(&lock)).unwrap();
            result
                .validate_workspace(
                    &manifests,
                    &BTreeSet::new(),
                    &config,
                    &patches,
                    Default::default(),
                    read,
                )
                .unwrap();
            assert_eq!(
                result.project().unwrap()["packages"]
                    .as_object()
                    .unwrap()
                    .len(),
                1
            );
        }
    }
}

#[test]
fn early_directory_pins_are_shared_only_across_ordinary_children() {
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"},"dedupeInjectedDeps":false,"autoInstallPeers":false,"resolvePeersFromWorkspaceRoot":false}),
        &"12.19.0".parse().unwrap(),
    )
    .unwrap();
    for root_supplies_peer in [true, false] {
        let app = |direct: bool| {
            let host = if direct { "1.0.0" } else { "2.0.0" };
            let mut project = json!({"dependencies":{"lib":"workspace:*","host":host},"dependenciesMeta":{"lib":{"injected":true}}});
            if direct {
                project["dependencies"]["a"] = "1.0.0".into();
            }
            project
        };
        let member = json!({"dependencies":{"a":"1.0.0","common":"1.0.0"}});
        let doc = json!({"lockfileVersion":"13.0","settings":{"autoInstallPeers":false,"excludeLinksFromLockfile":false},
        "projects":{".":app(root_supplies_peer),"other":app(!root_supplies_peer),"lib":member},
        "packages":{
            "lib@file:lib":{"peerDependencies":{"a":"*","host":"*"},"dependencies":{"common":"1.0.0"},"snapshots":[
                {"peerDependencies":{"host":{"version":"1.0.0"},"a":{"version":"1.0.0"}}},
                {"peerDependencies":{"host":{"version":"2.0.0"}},"dependencies":{"a":"1.0.0"}}]},
            "a@1.0.0":{"integrity":"sha512-a"},"common@1.0.0":{"integrity":"sha512-c"},
            "host@1.0.0":{"integrity":"sha512-h1"},"host@2.0.0":{"integrity":"sha512-h2"}
        }});
        let mut lib = member;
        lib["name"] = "lib".into();
        lib["version"] = "1.0.0".into();
        lib["peerDependencies"] = json!({"host":"*","a":"*"});
        let manifests = BTreeMap::from([
            (".".into(), app(root_supplies_peer)),
            ("other".into(), app(!root_supplies_peer)),
            ("lib".into(), lib),
        ]);
        let context = locksmith::RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: true,
        };
        let repaired = locksmith::repair(&doc.to_string(), &context).unwrap();
        let input = lock(doc);
        let merge = locksmith::MergeContext {
            target: locksmith::MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&config; 3],
            configuration: &config,
            patches: &BTreeMap::new(),
            registry: None,
        };
        let merged = locksmith::merge(&input, &input, &input, Some(&merge)).unwrap();
        for result in [repaired, merged] {
            let output = Lockfile::parse(&roundtrip(&result)).unwrap();
            assert_eq!(
                output.project().unwrap()["packages"]["lib@file:lib"]["specifiers"]["dependencies"],
                json!({"common":"1.0.0"})
            );
        }
    }
}
