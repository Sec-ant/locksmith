//! Cross-operation contracts for the same workspace declarations and lock evidence.
//! Each row is an externally defined compatibility interpretation, not a copy
//! of the internal selector implementation.
use locksmith::{
    ConvergeOptions, Lockfile, ManifestChange, MergeContext, MergeTarget, RepairContext,
    WorkspaceConfig, converge, merge, repair,
};
use serde_json::json;
use std::collections::BTreeMap;

#[path = "support/record_recovery.rs"]
mod record_recovery;
use record_recovery::assert_record_recovery;

#[test]
fn a_valid_directory_is_stable_under_new_candidates_and_target_reversal() {
    let patches = BTreeMap::new();
    for runner in ["12.30.1", "12.31.0"] {
        let config = WorkspaceConfig::from_pnpm_version(
            &json!({"linkWorkspacePackages":true}),
            &runner.parse().unwrap(),
        )
        .unwrap();
        for (name, spec) in [
            ("lib", "workspace:^1"),
            ("choice", "workspace:lib@1"),
            ("lib", "^1"),
            ("choice", "npm:lib@^1"),
            ("choice", "npm:lib@next"),
        ] {
            let manifests = BTreeMap::from([
                (String::from("."), json!({"dependencies":{name:spec}})),
                ("a".into(), json!({"name":"lib","version":"1.0.0"})),
                ("b".into(), json!({"name":"lib","version":"1.2.0"})),
                ("c".into(), json!({"name":"lib","version":"1.2.0"})),
            ]);
            let make = |dir| {
                Lockfile::parse(&json!({
                "lockfileVersion":"9.0","importers":{
                    ".":{"dependencies":{name:{"specifier":spec,"version":format!("link:{dir}")}}},
                    "a":{},"b":{},"c":{}
                }
            }).to_string()).unwrap()
            };
            let (a, b) = (make("a"), make("b"));
            let changes: Vec<_> = manifests
                .iter()
                .map(|(id, m)| ManifestChange {
                    importer: id,
                    before: Some(m),
                    after: Some(m),
                })
                .collect();
            for (target, expected, other) in
                [(MergeTarget::Ours, &a, &b), (MergeTarget::Theirs, &b, &a)]
            {
                let context = MergeContext {
                    target,
                    manifests: &manifests,
                    configurations: [&config; 3],
                    configuration: &config,
                    patches: &patches,
                    registry: None,
                };
                let text = expected.to_yaml(Default::default()).unwrap();
                let repaired = repair(
                    &text,
                    &RepairContext {
                        manifests: &manifests,
                        configuration: &config,
                        patches: &patches,
                        parents: &[],
                        registry: None,
                        no_orphans: false,
                    },
                )
                .unwrap();
                assert_eq!(repaired.to_yaml(Default::default()).unwrap(), text);
                for result in [
                    merge(expected, expected, expected, Some(&context)),
                    merge(other, &a, &b, Some(&context)),
                    converge(
                        expected,
                        other,
                        &changes,
                        ConvergeOptions {
                            configuration: Some(&config),
                            ..Default::default()
                        },
                    ),
                ] {
                    let result =
                        result.unwrap_or_else(|e| panic!("{runner} {spec} {target:?}: {e}"));
                    assert_eq!(
                        result.project().unwrap()["importers"],
                        expected.project().unwrap()["importers"],
                        "{runner} {spec} {target:?}"
                    );
                    result
                        .validate_workspace(
                            &manifests,
                            &Default::default(),
                            &config,
                            &patches,
                            Default::default(),
                            |_| Ok(None),
                        )
                        .unwrap();
                }
            }
        }
    }
}

#[test]
fn an_injected_workspace_pin_requires_a_matching_locked_directory() {
    let patches = BTreeMap::new();
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"linkWorkspacePackages":true}),
        &"12.31.0".parse().unwrap(),
    )
    .unwrap();
    for (name, spec) in [
        ("lib", "workspace:^1"),
        ("choice", "workspace:lib@^1"),
        ("choice", "workspace:../lib"),
        ("lib", "^1"),
        ("lib", "npm:^1"),
        ("choice", "npm:lib@^1"),
    ] {
        let meta = json!({name:{"injected":true}});
        let manifests = BTreeMap::from([
            (".".into(), json!({})),
            (
                "app".into(),
                json!({"dependencies":{name:spec},"dependenciesMeta":meta}),
            ),
            ("lib".into(), json!({"name":"lib","version":"1.0.0"})),
            ("other".into(), json!({"name":"lib","version":"2.0.0"})),
        ]);
        for (recorded, reference, accepted) in [
            (spec, Some("link:../lib"), true),
            (spec, Some("link:../other"), false),
            (
                spec,
                Some(if name == "lib" {
                    "file:lib"
                } else {
                    "lib@file:lib"
                }),
                true,
            ),
            (spec, Some("lib@file:other"), false),
            (spec, Some("lib@file:missing"), false),
            ("workspace:*", Some("link:../lib"), false),
            (spec, None, false),
        ] {
            let mut app = json!({"dependenciesMeta":meta});
            if let Some(reference) = reference {
                app["dependencies"] = json!({name:{"specifier":recorded,"version":reference}});
            }
            let mut doc = json!({"lockfileVersion":"9.0","importers":{
                ".":{}, "app":app, "lib":{}, "other":{}
            }});
            if let Some((_, path @ ("lib" | "other"))) =
                reference.and_then(|v| v.split_once("file:"))
            {
                let key = format!("lib@file:{path}");
                doc["packages"][&key] = json!({"resolution":{"type":"directory","directory":path}});
                doc["snapshots"][&key] = json!({});
            }
            let text = doc.to_string();
            let input = Lockfile::parse(&text).unwrap();
            let context = MergeContext {
                target: MergeTarget::Ours,
                manifests: &manifests,
                configurations: [&config; 3],
                configuration: &config,
                patches: &patches,
                registry: None,
            };
            let repair_context = RepairContext {
                manifests: &manifests,
                configuration: &config,
                patches: &patches,
                parents: &[],
                registry: None,
                no_orphans: false,
            };
            if accepted && !reference.is_some_and(|pin| pin.starts_with("link:")) {
                assert_record_recovery(&input, &repair_context);
            }
            for result in [
                merge(&input, &input, &input, Some(&context)),
                repair(&text, &repair_context),
            ] {
                if accepted {
                    let result = result.unwrap_or_else(|e| panic!("{spec}: {e}"));
                    assert_eq!(
                        result.project().unwrap()["importers"],
                        input.project().unwrap()["importers"]
                    );
                } else {
                    assert!(
                        matches!(
                            result,
                            Err(locksmith::LockfileError::ResolutionRequired { .. })
                        ),
                        "{spec} {recorded} {reference:?}: {result:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn a_file_catalog_does_not_require_a_workspace_member_under_injection() {
    let patches = BTreeMap::new();
    let path = "file:vendor/leaf";
    let key = "leaf@file:vendor/leaf";
    for (name, reference) in [("leaf", path), ("alias", key)] {
        let config = WorkspaceConfig::from_pnpm_version(
            &json!({"catalog":{name:path},"injectWorkspacePackages":true,"linkWorkspacePackages":true}),
            &"12.31.0".parse().unwrap(),
        ).unwrap();
        let root = json!({"dependencies":{name:"catalog:"}});
        let manifests = BTreeMap::from([(".".into(), root.clone())]);
        let mut doc = json!({
            "lockfileVersion":"9.0","settings":{"injectWorkspacePackages":true,"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "catalogs":{"default":{name:{"specifier":path,"version":path}}},
            "importers":{".":{"dependencies":{name:{"specifier":"catalog:","version":reference}}}},
            "packages":{key:{"resolution":{"type":"directory","directory":"vendor/leaf"}}},
            "snapshots":{key:{}}
        });
        let text = doc.to_string();
        let input = Lockfile::parse(&text).unwrap();
        input.validate(Default::default()).unwrap();
        let context = RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &patches,
            parents: &[],
            registry: None,
            no_orphans: false,
        };
        for result in [
            repair(&text, &context),
            merge(
                &input,
                &input,
                &input,
                Some(&MergeContext {
                    target: MergeTarget::Ours,
                    manifests: &manifests,
                    configurations: [&config; 3],
                    configuration: &config,
                    patches: &patches,
                    registry: None,
                }),
            ),
            converge(
                &input,
                &input,
                &[ManifestChange {
                    importer: ".",
                    before: Some(&root),
                    after: Some(&root),
                }],
                ConvergeOptions {
                    configuration: Some(&config),
                    ..Default::default()
                },
            ),
        ] {
            let result = result.unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(result.project(), input.project());
            result
                .validate_workspace(
                    &manifests,
                    &Default::default(),
                    &config,
                    &patches,
                    Default::default(),
                    |_| Ok(None),
                )
                .unwrap();
        }
        assert_record_recovery(&input, &context);
        let mut stale = doc.clone();
        stale["catalogs"]["default"][name]["version"] = "file:vendor/other".into();
        let stale = stale.to_string();
        assert!(
            Lockfile::parse(&stale)
                .unwrap()
                .validate(Default::default())
                .is_err()
        );
        assert_eq!(repair(&stale, &context).unwrap().project(), input.project());
        doc["packages"][key]["resolution"]["directory"] = "vendor/other".into();
        assert!(
            Lockfile::parse(&doc.to_string())
                .unwrap()
                .validate(Default::default())
                .is_err()
        );
    }
}

#[test]
fn injected_catalog_headers_distinguish_bare_and_qualified_directory_pins() {
    let patches = BTreeMap::new();
    for (name, spec) in [
        ("lib", "workspace:^1"),
        ("lib", "workspace:./lib"),
        ("lib", "^1"),
        ("alias", "npm:lib@^1"),
        ("alias", "workspace:lib@^1"),
    ] {
        let configuration = |runner: &str, selector: &str| {
            WorkspaceConfig::from_pnpm_version(
                &json!({"catalog":{name:selector},"linkWorkspacePackages":true,"dedupeInjectedDeps":false}),
                &runner.parse().unwrap(),
            )
            .unwrap()
        };
        let config = configuration("12.31.0", spec);
        let meta = json!({name:{"injected":true}});
        let manifests = BTreeMap::from([
            (".".into(), json!({})),
            (
                "app".into(),
                json!({"dependencies":{name:"catalog:"},"dependenciesMeta":meta}),
            ),
            ("lib".into(), json!({"name":"lib","version":"1.0.0"})),
        ]);
        let context = MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&config; 3],
            configuration: &config,
            patches: &patches,
            registry: None,
        };
        let repair_context = RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &patches,
            parents: &[],
            registry: None,
            no_orphans: false,
        };
        let reference = if name == "lib" {
            "file:lib"
        } else {
            "lib@file:lib"
        };
        let mut doc = json!({"lockfileVersion":"9.0","importers":{
            ".":{}, "app":{"dependencies":{name:{"specifier":"catalog:","version":reference}},"dependenciesMeta":meta},"lib":{}
        },"packages":{"lib@file:lib":{"resolution":{"type":"directory","directory":"lib"}}},
        "snapshots":{"lib@file:lib":{}}});
        let expected = if name == "lib" { spec } else { "file:lib" };
        // pnpm 11 records the member release even for an alias. Early pnpm
        // 12 writes the new header before it starts enforcing it on install.
        for (runner, version) in [("11.28.12", "1.0.0"), ("12.21.0", expected)] {
            let spec = match (runner, spec) {
                ("11.28.12", "workspace:./lib") => "workspace:../lib",
                _ => spec,
            };
            let mut original = doc.clone();
            original["catalogs"]["default"][name] = json!({"specifier":spec,"version":version});
            let text = original.to_string();
            let input = Lockfile::parse(&text).unwrap();
            let config = configuration(runner, spec);
            let context = RepairContext {
                configuration: &config,
                ..repair_context
            };
            input
                .validate_workspace(
                    &manifests,
                    &Default::default(),
                    &config,
                    &patches,
                    Default::default(),
                    |_| Ok(None),
                )
                .unwrap();
            assert!(
                repair(&text, &context).unwrap().documents_equal(&input),
                "{runner} {spec}"
            );
            assert_record_recovery(&input, &context);
        }
        for header in [None, Some(expected), Some("1.0.0")] {
            if let Some(version) = header {
                doc["catalogs"]["default"][name] = json!({"specifier":spec,"version":version});
            }
            let text = doc.to_string();
            let input = Lockfile::parse(&text).unwrap();
            if header == Some(expected) {
                assert_record_recovery(&input, &repair_context);
            }
            if header.is_none() {
                input.validate(Default::default()).unwrap();
            }
            for result in [
                merge(&input, &input, &input, Some(&context)),
                repair(&text, &repair_context),
            ] {
                let result = result.unwrap_or_else(|e| panic!("{spec} {header:?}: {e}"));
                let project = result.project().unwrap();
                assert_eq!(
                    project["importers"]["app"]["dependencies"][name]["version"],
                    reference
                );
                if let Some(entry) = project["catalogs"]["default"].get(name) {
                    assert_eq!(entry["version"], expected);
                }
                result
                    .validate_workspace(
                        &manifests,
                        &Default::default(),
                        &config,
                        &patches,
                        Default::default(),
                        |_| Ok(None),
                    )
                    .unwrap();
            }
        }
        // A directory snapshot for another package cannot attest this entry.
        doc["catalogs"]["default"][name]["version"] = json!(spec);
        doc["importers"]["app"]["dependencies"][name]["version"] = json!("unrelated@file:lib");
        doc["packages"] =
            json!({"unrelated@file:lib":{"resolution":{"type":"directory","directory":"lib"}}});
        doc["snapshots"] = json!({"unrelated@file:lib":{}});
        assert!(
            Lockfile::parse(&doc.to_string())
                .unwrap()
                .validate_workspace(
                    &manifests,
                    &Default::default(),
                    &config,
                    &patches,
                    Default::default(),
                    |_| Ok(None)
                )
                .is_err()
        );
        if spec.starts_with("workspace:") && name == "lib" {
            // A stale importer and its catalog header can agree on an invalid
            // registry release or directory. Neither may revive the other.
            for pin in ["1.0.0", "file:alt"] {
                let key = format!("lib@{pin}");
                let resolution = if pin.starts_with("file:") {
                    json!({"type":"directory","directory":"alt"})
                } else {
                    json!({})
                };
                doc["importers"]["app"]["dependencies"][name]["version"] = json!(pin);
                doc["packages"] = json!({&key:{"resolution":resolution}});
                doc["snapshots"] = json!({&key:{}});
                for version in [None, Some(spec), Some(pin)] {
                    doc.as_object_mut().unwrap().remove("catalogs");
                    if let Some(version) = version {
                        doc["catalogs"]["default"][name] =
                            json!({"specifier":spec,"version":version});
                    }
                    let text = doc.to_string();
                    let stale = Lockfile::parse(&text).unwrap();
                    for result in [
                        repair(&text, &repair_context),
                        merge(&stale, &stale, &stale, Some(&context)),
                    ] {
                        assert!(
                            matches!(
                                result,
                                Err(locksmith::LockfileError::ResolutionRequired { .. })
                            ),
                            "{spec} {pin} {version:?}: {result:?}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn removing_injection_reselects_a_workspace_target_but_file_declarations_stay_files() {
    let config =
        WorkspaceConfig::from_pnpm_version(&json!({}), &"12.31.0".parse().unwrap()).unwrap();
    let meta = json!({"lib":{"injected":true}});
    for (spec, expected) in [("workspace:^1", "link:lib"), ("file:alt", "file:alt")] {
        let mut root = json!({"dependencies":{"lib":spec}});
        if spec == "file:alt" {
            root["dependenciesMeta"] = meta.clone();
        }
        let manifests = BTreeMap::from([
            (".".into(), root),
            ("lib".into(), json!({"name":"lib","version":"1.0.0"})),
            ("alt".into(), json!({"name":"lib","version":"2.0.0"})),
        ]);
        let text = json!({"lockfileVersion":"9.0","importers":{
            ".":{"dependencies":{"lib":{"specifier":spec,"version":"file:alt"}},"dependenciesMeta":meta},
            "lib":{},"alt":{}
        },"packages":{"lib@file:alt":{"resolution":{"type":"directory","directory":"alt"}}},
        "snapshots":{"lib@file:alt":{}}}).to_string();
        let result = repair(
            &text,
            &RepairContext {
                manifests: &manifests,
                configuration: &config,
                patches: &BTreeMap::new(),
                parents: &[],
                registry: None,
                no_orphans: false,
            },
        )
        .unwrap();
        assert_eq!(
            result.project().unwrap()["importers"]["."]["dependencies"]["lib"]["version"],
            expected
        );
    }
}

#[test]
fn injection_evidence_accounts_for_legacy_link_only_importers_and_global_settings() {
    let patches = BTreeMap::new();
    for (runner, global, dedupe, reference, allowed) in [
        ("11.28.3", false, true, "link:lib", true),
        ("11.28.3", false, false, "link:lib", false),
        ("11.28.4", false, true, "link:lib", false),
        ("12.31.0", true, true, "link:lib", true),
        ("12.31.0", true, false, "file:lib", true),
    ] {
        let config = WorkspaceConfig::from_pnpm_version(
            &json!({"injectWorkspacePackages":global,"dedupeInjectedDeps":dedupe}),
            &runner.parse().unwrap(),
        )
        .unwrap();
        let root = json!({"dependencies":{"lib":"workspace:*"},"dependenciesMeta":{"lib":{"injected":!global}}});
        let manifests = BTreeMap::from([
            (".".into(), root.clone()),
            ("lib".into(), json!({"name":"lib","version":"1.0.0"})),
        ]);
        let mut doc = json!({"lockfileVersion":"9.0","importers":{
            ".":{"dependencies":{"lib":{"specifier":"workspace:*","version":reference}}},"lib":{}
        }});
        if global {
            doc["settings"] = json!({"injectWorkspacePackages":true});
            doc["importers"]["."]["dependenciesMeta"] = root["dependenciesMeta"].clone();
        }
        if reference == "file:lib" {
            doc["packages"] =
                json!({"lib@file:lib":{"resolution":{"type":"directory","directory":"lib"}}});
            doc["snapshots"] = json!({"lib@file:lib":{}});
        }
        let input = Lockfile::parse(&doc.to_string()).unwrap();
        let result = merge(
            &input,
            &input,
            &input,
            Some(&MergeContext {
                target: MergeTarget::Ours,
                manifests: &manifests,
                configurations: [&config; 3],
                configuration: &config,
                patches: &patches,
                registry: None,
            }),
        );
        if allowed {
            let merged = result.unwrap_or_else(|e| panic!("{runner} {reference}: {e}"));
            let project = &merged.project().unwrap()["importers"]["."];
            assert_eq!(project["dependencies"]["lib"]["version"], reference);
            assert_eq!(project["dependenciesMeta"], root["dependenciesMeta"]);
        } else {
            assert!(matches!(
                result,
                Err(locksmith::LockfileError::ResolutionRequired { .. })
            ));
        }
    }
}

#[test]
fn legacy_link_only_evidence_is_local_to_one_importer_and_source() {
    let config =
        WorkspaceConfig::from_pnpm_version(&json!({}), &"11.28.3".parse().unwrap()).unwrap();
    let patches = BTreeMap::new();
    let manifest = json!({
        "dependencies":{"lib":"workspace:^1","alias":"workspace:lib@^1"},
        "dependenciesMeta":{"lib":{"injected":true},"alias":{"injected":true}}
    });
    let manifests = BTreeMap::from([
        (".".into(), manifest.clone()),
        ("app".into(), manifest),
        ("a".into(), json!({"name":"lib","version":"1.0.0"})),
        ("b".into(), json!({"name":"lib","version":"1.1.0"})),
    ]);
    let links = |pin: &str| {
        json!({"dependencies":{
            "lib":{"specifier":"workspace:^1","version":pin},
            "alias":{"specifier":"workspace:lib@^1","version":pin}
        }})
    };
    let mut doc = json!({"lockfileVersion":"9.0","importers":{
        ".":links("link:a"),"app":links("link:../b"),"a":{},"b":{}
    }});
    let parent = Lockfile::parse(&doc.to_string()).unwrap();
    // Only the original source's app importer is mixed. Removing its obsolete
    // dev dependency cannot retroactively make its links evidence of injection.
    doc["importers"]["app"] = links("link:../a");
    doc["importers"]["app"]["devDependencies"] =
        json!({"old":{"specifier":"1.0.0","version":"1.0.0"}});
    doc["packages"] = json!({"old@1.0.0":{"resolution":{}}});
    doc["snapshots"] = json!({"old@1.0.0":{}});
    let text = doc.to_string();
    let mixed = Lockfile::parse(&text).unwrap();
    for result in [
        merge(
            &mixed,
            &mixed,
            &parent,
            Some(&MergeContext {
                target: MergeTarget::Ours,
                manifests: &manifests,
                configurations: [&config; 3],
                configuration: &config,
                patches: &patches,
                registry: None,
            }),
        ),
        repair(
            &text,
            &RepairContext {
                manifests: &manifests,
                configuration: &config,
                patches: &patches,
                parents: &[(&parent, &config)],
                registry: None,
                no_orphans: false,
            },
        ),
    ] {
        let result = result.unwrap();
        for id in [".", "app"] {
            assert_eq!(
                result.project().unwrap()["importers"][id]["dependencies"],
                parent.project().unwrap()["importers"][id]["dependencies"]
            );
        }
        result
            .validate_workspace(
                &manifests,
                &Default::default(),
                &config,
                &patches,
                Default::default(),
                |_| Ok(None),
            )
            .unwrap();
    }
}

#[test]
fn a_checked_implicit_link_cannot_fall_back_to_matching_specifier_text() {
    let patches = BTreeMap::new();
    for (runner, enabled, accepted) in [
        ("12.18.0", true, true),
        ("12.19.0", true, false),
        ("12.31.0", false, true),
        ("12.31.0", true, false),
    ] {
        let config = WorkspaceConfig::from_pnpm_version(
            &json!({"linkWorkspacePackages":enabled}),
            &runner.parse().unwrap(),
        )
        .unwrap();
        for (name, spec) in [("lib", "^1"), ("choice", "npm:lib@^1"), ("lib", "1")] {
            let manifests = BTreeMap::from([
                (".".into(), json!({"dependencies":{name:spec}})),
                ("lib".into(), json!({"name":"lib","version":"2.0.0"})),
            ]);
            let text = json!({"lockfileVersion":"9.0","importers":{
                ".":{"dependencies":{name:{"specifier":spec,"version":"link:lib"}}},"lib":{}
            }})
            .to_string();
            let input = Lockfile::parse(&text).unwrap();
            let checked = input.validate_workspace(
                &manifests,
                &Default::default(),
                &config,
                &patches,
                Default::default(),
                |_| Ok(None),
            );
            let repaired = repair(
                &text,
                &RepairContext {
                    manifests: &manifests,
                    configuration: &config,
                    patches: &patches,
                    parents: &[],
                    registry: None,
                    no_orphans: false,
                },
            );
            assert_eq!(
                checked.is_ok(),
                accepted,
                "{runner} {enabled} {spec}: {checked:?}"
            );
            assert_eq!(
                repaired.is_ok(),
                accepted,
                "{runner} {enabled} {spec}: {repaired:?}"
            );
            if let Ok(result) = repaired {
                assert_eq!(result.to_yaml(Default::default()).unwrap(), text);
            } else {
                assert!(matches!(
                    repaired,
                    Err(locksmith::LockfileError::ResolutionRequired { .. })
                ));
            }
        }
    }
}

#[test]
fn a_direct_numeric_request_uses_runner_identity_before_accepting_a_recorded_alias() {
    let patches = BTreeMap::new();
    for (runner, legacy) in [("10.34.9", true), ("11.1.0", false), ("12.31.0", false)] {
        let config =
            WorkspaceConfig::from_pnpm_version(&json!({}), &runner.parse().unwrap()).unwrap();
        for selector in ["npm:1", "npm:1.2", "npm:1.2.0"] {
            let manifests =
                BTreeMap::from([(".".into(), json!({"dependencies":{"tool":selector}}))]);
            let alias = selector.strip_prefix("npm:").unwrap();
            let make = |package: &str, pin: &str, version: &str| {
                let key = format!("{package}@{version}");
                Lockfile::parse(
                    &json!({"lockfileVersion":"9.0","importers":{
                    ".":{"dependencies":{"tool":{"specifier":selector,"version":pin}}}
                }, "packages":{&key:{"resolution":{}}}, "snapshots":{&key:{}}})
                    .to_string(),
                )
                .unwrap()
            };
            // Even identical version numbers cannot establish package identity.
            let own = make("tool", "1.2.0", "1.2.0");
            for version in ["1.2.0", "2.0.0"] {
                let named = make(alias, &format!("{alias}@{version}"), version);
                let (right, wrong) = if legacy {
                    (&named, &own)
                } else {
                    (&own, &named)
                };
                let context = RepairContext {
                    manifests: &manifests,
                    configuration: &config,
                    patches: &patches,
                    parents: &[],
                    registry: None,
                    no_orphans: true,
                };
                let text = wrong.to_yaml(Default::default()).unwrap();
                assert!(
                    matches!(
                        repair(&text, &context),
                        Err(locksmith::LockfileError::ResolutionRequired { .. })
                    ),
                    "{runner} {selector} {version}"
                );
                let recovered = repair(
                    &text,
                    &RepairContext {
                        parents: &[(right, &config)],
                        ..context
                    },
                )
                .unwrap();
                let merged = merge(
                    wrong,
                    wrong,
                    right,
                    Some(&MergeContext {
                        target: MergeTarget::Ours,
                        manifests: &manifests,
                        configurations: [&config; 3],
                        configuration: &config,
                        patches: &patches,
                        registry: None,
                    }),
                )
                .unwrap();
                for result in [&recovered, &merged] {
                    assert_eq!(
                        result.project().unwrap()["importers"],
                        right.project().unwrap()["importers"],
                        "{runner} {selector} {version}"
                    );
                    result
                        .validate_workspace(
                            &manifests,
                            &Default::default(),
                            &config,
                            &patches,
                            Default::default(),
                            |_| Ok(None),
                        )
                        .unwrap();
                }
            }
        }
    }
}

#[test]
fn a_catalog_link_records_the_authored_selector_when_the_runner_checks_it() {
    let patches = BTreeMap::new();
    for (runner, strict) in [
        ("12.25.0", false),
        ("12.26.0", true),
        ("12.30.1", true),
        ("12.31.0", true),
    ] {
        for (name, spec) in [
            ("lib", "^1"),
            ("alias", "npm:lib@^1"),
            ("alias", "workspace:lib@^1"),
        ] {
            let config = WorkspaceConfig::from_pnpm_version(
                &json!({"linkWorkspacePackages":true,"catalog":{name:spec}}),
                &runner.parse().unwrap(),
            )
            .unwrap();
            let manifests = BTreeMap::from([
                (".".into(), json!({"dependencies":{name:"catalog:"}})),
                ("lib".into(), json!({"name":"lib","version":"1.0.0"})),
            ]);
            let repair_context = RepairContext {
                manifests: &manifests,
                configuration: &config,
                patches: &patches,
                parents: &[],
                registry: None,
                no_orphans: false,
            };
            let check = |lock: &Lockfile| {
                lock.validate_workspace(
                    &manifests,
                    &Default::default(),
                    &config,
                    &patches,
                    Default::default(),
                    |_| Ok(None),
                )
            };
            for cached in [None, Some(spec), Some("1.0.0")] {
                let mut doc = json!({"lockfileVersion":"9.0","importers":{
                    ".":{"dependencies":{name:{"specifier":"catalog:","version":"link:lib"}}},"lib":{}
                }});
                if let Some(version) = cached {
                    doc["catalogs"]["default"][name] = json!({"specifier":spec,"version":version});
                }
                let text = doc.to_string();
                let lock = Lockfile::parse(&text).unwrap();
                let valid = !strict || cached.is_none_or(|v| v == spec);
                assert_eq!(check(&lock).is_ok(), valid, "{runner} {spec} {cached:?}");
                let fixed = repair(&text, &repair_context).unwrap();
                if valid {
                    assert_eq!(fixed.to_yaml(Default::default()).unwrap(), text);
                } else {
                    assert_eq!(
                        fixed.project().unwrap()["catalogs"]["default"][name]["version"],
                        spec
                    );
                }
                check(&fixed).unwrap();
                let merged = merge(
                    &lock,
                    &lock,
                    &lock,
                    Some(&MergeContext {
                        target: MergeTarget::Ours,
                        manifests: &manifests,
                        configurations: [&config; 3],
                        configuration: &config,
                        patches: &patches,
                        registry: None,
                    }),
                )
                .unwrap();
                check(&merged).unwrap();
                if strict
                    && let Some(header) = merged.project().unwrap()["catalogs"]["default"].get(name)
                {
                    assert_eq!(header["version"], spec);
                }
            }
        }
    }
}

#[test]
fn a_shared_catalog_cannot_overwrite_a_checked_link_with_a_registry_version() {
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"linkWorkspacePackages":true,"catalog":{"lib":"^1"}}),
        &"12.31.0".parse().unwrap(),
    )
    .unwrap();
    let app = json!({"dependencies":{"lib":"catalog:"}});
    let manifests = BTreeMap::from([
        (".".into(), app.clone()),
        ("other".into(), app),
        ("lib".into(), json!({"name":"lib","version":"1.0.0"})),
    ]);
    let mut doc = json!({"lockfileVersion":"9.0","importers":{
        ".":{"dependencies":{"lib":{"specifier":"catalog:","version":"link:lib"}}},"lib":{},
        "other":{"dependencies":{"lib":{"specifier":"catalog:","version":"1.0.0"}}}
    }, "packages":{"lib@1.0.0":{"resolution":{}}}, "snapshots":{"lib@1.0.0":{}}});
    let context = RepairContext {
        manifests: &manifests,
        configuration: &config,
        patches: &BTreeMap::new(),
        parents: &[],
        registry: None,
        no_orphans: false,
    };
    let text = doc.to_string();
    assert_eq!(
        repair(&text, &context)
            .unwrap()
            .to_yaml(Default::default())
            .unwrap(),
        text
    );
    for version in ["1.0.0", "^1"] {
        doc["catalogs"]["default"]["lib"] = json!({"specifier":"^1","version":version});
        assert!(matches!(
            repair(&doc.to_string(), &context),
            Err(locksmith::LockfileError::ResolutionRequired { .. })
        ));
    }
}

#[test]
fn workspace_wildcards_keep_fresh_choices_but_validate_the_authored_range() {
    let empty = Lockfile::parse("lockfileVersion: '9.0'\nimporters: {'.': {}, lib: {}}").unwrap();
    let patches = BTreeMap::new();
    for runner in ["12.30.1", "12.31.0"] {
        let config = WorkspaceConfig::from_pnpm_version(
            &json!({"linkWorkspacePackages":true}),
            &runner.parse().unwrap(),
        )
        .unwrap();
        for (spec, version, frozen) in [
            ("workspace:lib@x", "1.2.0-beta.1", false),
            ("workspace:lib@X", "1.2.0-beta.1", false),
            ("workspace:lib@x.x", "1.2.0-beta.1", false),
            ("workspace:lib@>=0", "1.2.0-beta.1", false),
            ("workspace:lib@x", "daily", false),
            ("workspace:lib@x", "x", true),
            ("workspace:lib@x", "1.2.0", true),
            ("workspace:lib@*", "1.2.0-beta.1", true),
            ("workspace:lib@nightly", "1.2.0-beta.1", true),
            ("x", "1.2.0-beta.1", false),
            ("x", "daily", false),
            ("x", "x", true),
            ("*", "1.2.0-beta.1", true),
        ] {
            let name = if spec.starts_with("workspace:") {
                "choice"
            } else {
                "lib"
            };
            let manifests = BTreeMap::from([
                (".".into(), json!({"dependencies":{name:spec}})),
                ("lib".into(), json!({"name":"lib","version":version})),
            ]);
            let context = MergeContext {
                target: MergeTarget::Ours,
                manifests: &manifests,
                configurations: [&config; 3],
                configuration: &config,
                patches: &patches,
                registry: None,
            };
            let merged = merge(&empty, &empty, &empty, Some(&context)).unwrap();
            let repaired = repair(
                &empty.to_yaml(Default::default()).unwrap(),
                &RepairContext {
                    manifests: &manifests,
                    configuration: &config,
                    patches: &patches,
                    parents: &[],
                    registry: None,
                    no_orphans: false,
                },
            )
            .unwrap();
            let converged = converge(
                &merged,
                &repaired,
                &[],
                ConvergeOptions {
                    configuration: Some(&config),
                    ..Default::default()
                },
            )
            .unwrap();
            for lock in [&merged, &repaired, &converged] {
                assert_eq!(
                    lock.project().unwrap()["importers"]["."]["dependencies"][name],
                    json!({"specifier":spec,"version":"link:lib"}),
                    "{runner} {spec} {version}"
                );
                let checked = lock.validate_workspace(
                    &manifests,
                    &Default::default(),
                    &config,
                    &patches,
                    Default::default(),
                    |_| Ok(None),
                );
                assert_eq!(
                    checked.is_ok(),
                    frozen,
                    "{runner} {spec} {version}: {checked:?}"
                );
            }
        }
    }
}

#[test]
fn catalog_registry_identity_agrees_across_all_operations() {
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"tool":"catalog:"}}))]);
    let patches = BTreeMap::new();
    for (runner, package, qualified, old, new) in [
        (None, "1", true, "2.0.1", "2.0.2"),
        (None, "tool", false, "1.0.1", "1.0.2"),
        (Some("9.15.9"), "1", true, "2.0.1", "2.0.2"),
        (Some("10.34.9"), "1", true, "2.0.1", "2.0.2"),
        (Some("11.1.0"), "tool", false, "1.0.1", "1.0.2"),
        (Some("12.21.0"), "tool", false, "1.0.1", "1.0.2"),
    ] {
        let raw = json!({"catalog":{"tool":"npm:1"}});
        let config = match runner {
            Some(runner) => WorkspaceConfig::from_pnpm_version(&raw, &runner.parse().unwrap()),
            None => WorkspaceConfig::from_pnpm(&raw),
        }
        .unwrap();
        let make = |release: &str| {
            let key = format!("{package}@{release}");
            let reference = if qualified { key.as_str() } else { release };
            Lockfile::parse(&json!({
                "lockfileVersion":"9.0",
                "catalogs":{"default":{"tool":{"specifier":"npm:1","version":release}}},
                "importers":{".":{"dependencies":{"tool":{"specifier":"catalog:","version":reference}}}},
                "packages":{&key:{"resolution":{}}},
                "snapshots":{&key:{}}
            }).to_string()).unwrap()
        };
        let validate = |lock: &Lockfile| {
            let checked = lock.validate_workspace(
                &manifests,
                &Default::default(),
                &config,
                &patches,
                Default::default(),
                |_| Ok(None),
            );
            assert!(checked.is_ok(), "{runner:?} {package}: {checked:?}");
        };
        let baseline = make(old);
        let installed = make(new);
        for input in [&baseline, &installed] {
            validate(input);
            let repaired = repair(
                &input.to_yaml(Default::default()).unwrap(),
                &RepairContext {
                    manifests: &manifests,
                    configuration: &config,
                    patches: &patches,
                    parents: &[],
                    registry: None,
                    no_orphans: false,
                },
            )
            .unwrap();
            assert_eq!(repaired.project(), input.project(), "{runner:?} repair");
        }
        let converged = converge(
            &baseline,
            &installed,
            &[],
            ConvergeOptions {
                configuration: Some(&config),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            converged.project(),
            baseline.project(),
            "{runner:?} converge"
        );
        validate(&converged);
        // Both inputs satisfy the same final configuration. The contextual
        // merge contract breaks this tie by target branch, not by whichever
        // valid catalog release the resolver happened to choose.
        for (target, expected) in [
            (MergeTarget::Ours, &baseline),
            (MergeTarget::Theirs, &installed),
        ] {
            let merged = merge(
                &baseline,
                &baseline,
                &installed,
                Some(&MergeContext {
                    target,
                    manifests: &manifests,
                    configurations: [&config; 3],
                    configuration: &config,
                    patches: &patches,
                    registry: None,
                }),
            )
            .unwrap();
            validate(&merged);
            for section in ["catalogs", "importers", "packages", "snapshots"] {
                assert_eq!(
                    merged.project().unwrap()[section],
                    expected.project().unwrap()[section],
                    "{runner:?} {section}"
                );
            }
        }
    }
}

#[test]
fn known_runner_policy_rejects_the_other_numeric_catalog_interpretation() {
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"tool":"catalog:"}}))]);
    let patches = BTreeMap::new();
    let raw = json!({"catalog":{"tool":"npm:1"}});
    for (runner, package, reference, release) in [
        ("10.34.9", "tool", "1.2.0", "1.2.0"),
        ("12.21.0", "1", "1@2.0.0", "2.0.0"),
    ] {
        let config = WorkspaceConfig::from_pnpm_version(&raw, &runner.parse().unwrap()).unwrap();
        let key = format!("{package}@{release}");
        let doc = json!({"lockfileVersion":"9.0",
            "catalogs":{"default":{"tool":{"specifier":"npm:1","version":release}}},
            "importers":{".":{"dependencies":{"tool":{"specifier":"catalog:","version":reference}}}},
            "packages":{&key:{"resolution":{}}},"snapshots":{&key:{}}});
        let input = Lockfile::parse(&doc.to_string()).unwrap();
        assert!(
            input
                .validate_workspace(
                    &manifests,
                    &Default::default(),
                    &config,
                    &patches,
                    Default::default(),
                    |_| Ok(None)
                )
                .is_err()
        );
        assert!(
            repair(
                &doc.to_string(),
                &RepairContext {
                    manifests: &manifests,
                    configuration: &config,
                    patches: &patches,
                    parents: &[],
                    registry: None,
                    no_orphans: false,
                }
            )
            .is_err()
        );
        assert!(
            converge(
                &input,
                &input,
                &[],
                ConvergeOptions {
                    configuration: Some(&config),
                    ..Default::default()
                }
            )
            .is_err()
        );
        assert!(
            merge(
                &input,
                &input,
                &input,
                Some(&MergeContext {
                    target: MergeTarget::Ours,
                    manifests: &manifests,
                    configurations: [&config; 3],
                    configuration: &config,
                    patches: &patches,
                    registry: None,
                })
            )
            .is_err()
        );
    }
}

#[test]
fn conflicting_unknown_runner_catalog_evidence_requires_configuration() {
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"tool":"catalog:"}}))]);
    let raw = json!({"catalog":{"tool":"npm:1"}});
    let config = WorkspaceConfig::from_pnpm(&raw).unwrap();
    let make = |package: &str, version: &str, pin: &str| {
        let key = format!("{package}@{version}");
        Lockfile::parse(
            &json!({"lockfileVersion":"9.0",
            "catalogs":{"default":{"tool":{"specifier":"npm:1","version":version}}},
            "importers":{".":{"dependencies":{"tool":{"specifier":"catalog:","version":pin}}}},
            "packages":{&key:{"resolution":{}}},"snapshots":{&key:{}}})
            .to_string(),
        )
        .unwrap()
    };
    let legacy = make("1", "2.0.0", "1@2.0.0");
    let modern = WorkspaceConfig::from_pnpm_version(&raw, &"12.21.0".parse().unwrap()).unwrap();
    for (source, release, reference) in [
        (&config, "1.2.0", "1.2.0"),
        // The stale release requires repair, but identifies the own-name package.
        (&config, "1.2.0", "2.0.0"),
        // Source runner identity is known regardless of qualified pin spelling.
        (&modern, "1.2.0", "tool@1.2.0"),
    ] {
        let shorthand = make("tool", release, reference);
        let result = merge(
            &legacy,
            &legacy,
            &shorthand,
            Some(&MergeContext {
                target: MergeTarget::Ours,
                manifests: &manifests,
                configurations: [&config, &config, source],
                configuration: &config,
                patches: &BTreeMap::new(),
                registry: None,
            }),
        );
        assert!(
            matches!(result, Err(locksmith::LockfileError::ResolutionRequired { path, .. }) if path == ["catalogs","default","tool"]),
            "source reference {reference}"
        );
    }
}

#[test]
fn a_shared_catalog_cannot_attest_two_incompatible_registry_identities() {
    let doc = json!({"lockfileVersion":"9.0",
        "catalogs":{"default":{"tool":{"specifier":"npm:1","version":"1.2.0"}}},
        "importers":{
            ".":{"dependencies":{"tool":{"specifier":"catalog:","version":"1@1.2.0"}}},
            "app":{"dependencies":{"tool":{"specifier":"catalog:","version":"1.2.0"}}}
        },
        "packages":{"1@1.2.0":{"resolution":{}},"tool@1.2.0":{"resolution":{}}},
        "snapshots":{"1@1.2.0":{},"tool@1.2.0":{}}
    });
    let lock = Lockfile::parse(&doc.to_string()).unwrap();
    let config = WorkspaceConfig::from_pnpm(&json!({"catalog":{"tool":"npm:1"}})).unwrap();
    let manifests = BTreeMap::from([
        (".".into(), json!({"dependencies":{"tool":"catalog:"}})),
        ("app".into(), json!({"dependencies":{"tool":"catalog:"}})),
    ]);
    let patches = BTreeMap::new();
    assert!(lock.validate(Default::default()).is_err());
    assert!(
        lock.validate_workspace(
            &manifests,
            &Default::default(),
            &config,
            &patches,
            Default::default(),
            |_| Ok(None)
        )
        .is_err()
    );
    assert!(
        repair(
            &doc.to_string(),
            &RepairContext {
                manifests: &manifests,
                configuration: &config,
                patches: &patches,
                parents: &[],
                registry: None,
                no_orphans: false,
            }
        )
        .is_err()
    );
    assert!(
        converge(
            &lock,
            &lock,
            &[],
            ConvergeOptions {
                configuration: Some(&config),
                ..Default::default()
            }
        )
        .is_err()
    );
    assert!(
        merge(
            &lock,
            &lock,
            &lock,
            Some(&MergeContext {
                target: MergeTarget::Ours,
                manifests: &manifests,
                configurations: [&config; 3],
                configuration: &config,
                patches: &patches,
                registry: None,
            })
        )
        .is_err()
    );
}

#[test]
fn stale_unused_catalog_header_requires_its_own_workspace_declaration() {
    let old = WorkspaceConfig::default();
    let new = WorkspaceConfig::from_pnpm(&json!({"catalog":{"tool":"1.2.0"}})).unwrap();
    let base = Lockfile::parse(
        &json!({"lockfileVersion":"9.0","importers":{".":{}},
            "catalogs":{"default":{"tool":{"specifier":"1.2.0","version":"1.2.0"}}}
        })
        .to_string(),
    )
    .unwrap();
    let installed = Lockfile::parse(
        &json!({"lockfileVersion":"9.0","importers":{".":{}},
            "catalogs":{"default":{"tool":{"specifier":"1.2.0","version":"1.2.0"}}}
        })
        .to_string(),
    )
    .unwrap();
    let result = converge(
        &base,
        &installed,
        &[],
        ConvergeOptions {
            baseline_configuration: Some(&old),
            configuration: Some(&new),
            ..Default::default()
        },
    );
    assert!(result.is_err());
}

#[test]
fn an_explicit_final_catalog_replaces_ambiguous_historical_evidence() {
    let before = WorkspaceConfig::from_pnpm(&json!({"catalog":{"tool":"npm:1"}})).unwrap();
    let after = WorkspaceConfig::from_pnpm(&json!({"catalog":{"tool":"npm:1@^2"}})).unwrap();
    let old = Lockfile::parse(
        &json!({"lockfileVersion":"9.0",
            "catalogs":{"default":{"tool":{"specifier":"npm:1","version":"1.2.0"}}},
            "importers":{
                ".":{"dependencies":{"tool":{"specifier":"catalog:","version":"1@1.2.0"}}},
                "app":{"dependencies":{"tool":{"specifier":"catalog:","version":"1.2.0"}}}
            },
            "packages":{"1@1.2.0":{"resolution":{}},"tool@1.2.0":{"resolution":{}}},
            "snapshots":{"1@1.2.0":{},"tool@1.2.0":{}}
        })
        .to_string(),
    )
    .unwrap();
    let installed = Lockfile::parse(
        &json!({"lockfileVersion":"9.0",
            "catalogs":{"default":{"tool":{"specifier":"npm:1@^2","version":"2.0.0"}}},
            "importers":{
                ".":{"dependencies":{"tool":{"specifier":"catalog:","version":"1@2.0.0"}}},
                "app":{"dependencies":{"tool":{"specifier":"catalog:","version":"1@2.0.0"}}}
            },
            "packages":{"1@2.0.0":{"resolution":{}}},"snapshots":{"1@2.0.0":{}}
        })
        .to_string(),
    )
    .unwrap();
    let manifests = BTreeMap::from([
        (".".into(), json!({"dependencies":{"tool":"catalog:"}})),
        ("app".into(), json!({"dependencies":{"tool":"catalog:"}})),
    ]);
    let result = merge(
        &old,
        &old,
        &installed,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&before, &before, &after],
            configuration: &after,
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap();
    assert_eq!(
        result.project().unwrap()["catalogs"],
        installed.project().unwrap()["catalogs"]
    );
    assert_eq!(
        result.project().unwrap()["importers"],
        installed.project().unwrap()["importers"]
    );
}

#[test]
fn final_catalog_identity_is_used_for_both_existing_and_new_consumers() {
    // Identical release numbers do not identify identical registry packages.
    // The final authored catalog and donor's qualified reference establish
    // package "1"; the baseline's own-name release is not transferable.
    let before = WorkspaceConfig::from_pnpm(&json!({"catalog":{"tool":"^1"}})).unwrap();
    let after = WorkspaceConfig::from_pnpm(&json!({"catalog":{"tool":"npm:1"}})).unwrap();
    let make = |spec: &str, package: &str, reference: &str| {
        let key = format!("{package}@1.2.0");
        Lockfile::parse(&json!({"lockfileVersion":"9.0",
            "catalogs":{"default":{"tool":{"specifier":spec,"version":"1.2.0"}}},
            "importers":{".":{"dependencies":{"tool":{"specifier":"catalog:","version":reference}}}},
            "packages":{&key:{"resolution":{}}},"snapshots":{&key:{}}}).to_string()).unwrap()
    };
    let base = make("^1", "tool", "1.2.0");
    let donor = make("npm:1", "1", "1@1.2.0");
    let manifests = BTreeMap::from([
        (".".into(), json!({"dependencies":{"tool":"catalog:"}})),
        ("app".into(), json!({"dependencies":{"tool":"catalog:"}})),
    ]);
    let patches = BTreeMap::new();
    let output = merge(
        &base,
        &base,
        &donor,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&before, &before, &after],
            configuration: &after,
            patches: &patches,
            registry: None,
        }),
    )
    .unwrap();
    for id in [".", "app"] {
        assert_eq!(
            output.project().unwrap()["importers"][id]["dependencies"]["tool"]["version"],
            "1@1.2.0"
        );
    }
    assert!(
        output.project().unwrap()["packages"]
            .get("1@1.2.0")
            .is_some()
    );
    assert!(
        output.project().unwrap()["packages"]
            .get("tool@1.2.0")
            .is_none()
    );
    output
        .validate_workspace(
            &manifests,
            &Default::default(),
            &after,
            &patches,
            Default::default(),
            |_| Ok(None),
        )
        .unwrap();
}

#[test]
fn repair_recovers_a_missing_catalog_consumer_from_qualified_parent_evidence() {
    let config = WorkspaceConfig::from_pnpm(&json!({"catalog":{"tool":"npm:1"}})).unwrap();
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"tool":"catalog:"}}))]);
    let parent = Lockfile::parse(&json!({"lockfileVersion":"9.0",
        "catalogs":{"default":{"tool":{"specifier":"npm:1","version":"2.0.0"}}},
        "importers":{".":{"dependencies":{"tool":{"specifier":"catalog:","version":"1@2.0.0"}}}},
        "packages":{"1@2.0.0":{"resolution":{}}},"snapshots":{"1@2.0.0":{}}
    }).to_string()).unwrap();
    let patches = BTreeMap::new();
    let repaired = repair(
        "lockfileVersion: '9.0'\nimporters:\n  .: {}\n",
        &RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &patches,
            parents: &[(&parent, &config)],
            registry: None,
            no_orphans: false,
        },
    )
    .unwrap();
    assert_eq!(repaired.project(), parent.project());
    repaired
        .validate_workspace(
            &manifests,
            &Default::default(),
            &config,
            &patches,
            Default::default(),
            |_| Ok(None),
        )
        .unwrap();
}

#[test]
fn malformed_catalog_importer_is_not_registry_identity_evidence() {
    let config = WorkspaceConfig::from_pnpm(&json!({"catalog":{"tool":"npm:1"}})).unwrap();
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"tool":"catalog:"}}))]);
    let valid = json!({"lockfileVersion":"9.0",
        "catalogs":{"default":{"tool":{"specifier":"npm:1","version":"1.2.0"}}},
        "importers":{".":{"dependencies":{"tool":{"specifier":"catalog:","version":"1.2.0"}}}},
        "packages":{"tool@1.2.0":{"resolution":{}}},"snapshots":{"tool@1.2.0":{}}
    });
    let parent = Lockfile::parse(&valid.to_string()).unwrap();
    let patches = BTreeMap::new();
    for malformed in [json!("broken"), json!("unrelated@2.0.0"), json!(true)] {
        let mut damaged = valid.clone();
        damaged["importers"]["."]["dependencies"]["tool"]["version"] = malformed;
        let repaired = repair(
            &damaged.to_string(),
            &RepairContext {
                manifests: &manifests,
                configuration: &config,
                patches: &patches,
                parents: &[(&parent, &config)],
                registry: None,
                no_orphans: true,
            },
        )
        .unwrap();
        assert_eq!(repaired.project(), parent.project());
    }
}

#[test]
fn retired_catalog_consumers_do_not_determine_surviving_identity() {
    let config = WorkspaceConfig::from_pnpm(&json!({"catalog":{"tool":"npm:1"}})).unwrap();
    let make = |id: &str, package: &str, version: &str, reference: &str| {
        let key = format!("{package}@{version}");
        Lockfile::parse(&json!({"lockfileVersion":"9.0",
            "catalogs":{"default":{"tool":{"specifier":"npm:1","version":version}}},
            "importers":{".":{"dependencies":{"helper":{"specifier":"1.0.0","version":"1.0.0"}}},(id):{"dependencies":{"tool":{"specifier":"catalog:","version":reference}}}},
            "packages":{&key:{"resolution":{}},"helper@1.0.0":{"resolution":{}}},"snapshots":{&key:{},"helper@1.0.0":{}}
        }).to_string()).unwrap()
    };
    let legacy = make("retired", "1", "2.0.0", "1@2.0.0");
    let shorthand = make("app", "tool", "1.2.0", "1.2.0");
    let patches = BTreeMap::new();
    for survives in [false, true] {
        let mut manifests =
            BTreeMap::from([(".".into(), json!({"dependencies":{"helper":"1.0.0"}}))]);
        if survives {
            manifests.insert("app".into(), json!({"dependencies":{"tool":"catalog:"}}));
        }
        let output = merge(
            &legacy,
            &legacy,
            &shorthand,
            Some(&MergeContext {
                target: MergeTarget::Ours,
                manifests: &manifests,
                configurations: [&config; 3],
                configuration: &config,
                patches: &patches,
                registry: None,
            }),
        )
        .unwrap();
        let project = output.project().unwrap();
        assert!(project["importers"].get("retired").is_none());
        if survives {
            for field in ["importers", "packages", "snapshots", "catalogs"] {
                assert_eq!(project[field], shorthand.project().unwrap()[field]);
            }
        } else {
            assert_eq!(
                project["importers"],
                json!({".":{"dependencies":{"helper":{"specifier":"1.0.0","version":"1.0.0"}}}})
            );
            assert!(project.get("catalogs").is_none());
            assert_eq!(
                project["packages"],
                json!({"helper@1.0.0":{"resolution":{}}})
            );
            assert_eq!(project["snapshots"], json!({"helper@1.0.0":{}}));
        }
        output
            .validate_workspace(
                &manifests,
                &Default::default(),
                &config,
                &patches,
                Default::default(),
                |_| Ok(None),
            )
            .unwrap();
    }
}

#[test]
fn moving_an_unchanged_direct_alias_into_a_catalog_keeps_its_registry_identity() {
    let raw = json!({"catalog":{"tool":"npm:1"}});
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"tool":"catalog:"}}))]);
    let patches = BTreeMap::new();
    for (runner, pin, package, version, repaired_header) in [
        (None, "1@2.0.0", "1@2.0.0", "2.0.0", "2.0.0"),
        (None, "1.2.0", "tool@1.2.0", "1.2.0", "1.0.0"),
        (Some("10.34.9"), "1@2.0.0", "1@2.0.0", "2.0.0", "2.0.0"),
        (Some("11.28.12"), "1.2.0", "tool@1.2.0", "1.2.0", "1.2.0"),
    ] {
        let configure = |raw: &serde_json::Value| match runner {
            Some(runner) => {
                WorkspaceConfig::from_pnpm_version(raw, &runner.parse().unwrap()).unwrap()
            }
            None => WorkspaceConfig::from_pnpm(raw).unwrap(),
        };
        let before = configure(&json!({}));
        let config = configure(&raw);
        let mut doc = json!({"lockfileVersion":"9.0",
            "importers":{".":{"dependencies":{"tool":{"specifier":"npm:1","version":pin}}}},
            "packages":{package:{"resolution":{}}},"snapshots":{package:{}}
        });
        let direct = Lockfile::parse(&doc.to_string()).unwrap();
        let output = merge(
            &direct,
            &direct,
            &direct,
            Some(&MergeContext {
                target: MergeTarget::Ours,
                manifests: &manifests,
                configurations: [&before; 3],
                configuration: &config,
                patches: &patches,
                registry: None,
            }),
        )
        .unwrap();
        // The cached declaration can witness the same package identity. A
        // runner that checks the bare release also needs the retained pin.
        doc["catalogs"] = json!({"default":{"tool":{"specifier":"^1","version":"1.0.0"}}});
        let repaired = repair(
            &doc.to_string(),
            &RepairContext {
                manifests: &manifests,
                configuration: &config,
                patches: &patches,
                parents: &[],
                registry: None,
                no_orphans: false,
            },
        )
        .unwrap();
        for (result, cached_release) in [(&output, version), (&repaired, repaired_header)] {
            let project = result.project().unwrap();
            assert_eq!(
                project["importers"]["."]["dependencies"]["tool"],
                json!({"specifier":"catalog:","version":pin}),
                "{runner:?}"
            );
            assert_eq!(
                project["catalogs"]["default"]["tool"],
                json!({"specifier":"npm:1","version":cached_release}),
                "{runner:?}"
            );
            assert_eq!(project["snapshots"], doc["snapshots"]);
            result
                .validate_workspace(
                    &manifests,
                    &Default::default(),
                    &config,
                    &patches,
                    Default::default(),
                    |_| Ok(None),
                )
                .unwrap();
        }
    }
}

#[test]
fn a_direct_catalog_transition_cannot_combine_conflicting_unknown_runner_identities() {
    let config = WorkspaceConfig::from_pnpm(&json!({"catalog":{"tool":"npm:1"}})).unwrap();
    let manifests = BTreeMap::from([
        (".".into(), json!({"dependencies":{"tool":"catalog:"}})),
        ("app".into(), json!({"dependencies":{"tool":"catalog:"}})),
    ]);
    let doc = json!({"lockfileVersion":"9.0",
        "catalogs":{"default":{"tool":{"specifier":"npm:1","version":"1.2.0"}}},
        "importers":{
            ".":{"dependencies":{"tool":{"specifier":"catalog:","version":"1.2.0"}}},
            "app":{"dependencies":{"tool":{"specifier":"npm:1","version":"1@2.0.0"}}}
        },
        "packages":{"tool@1.2.0":{"resolution":{}},"1@2.0.0":{"resolution":{}}},
        "snapshots":{"tool@1.2.0":{},"1@2.0.0":{}}
    });
    assert!(matches!(
        repair(&doc.to_string(), &RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: false,
        }),
        Err(locksmith::LockfileError::ResolutionRequired{path,..}) if path==["catalogs","default","tool"]
    ));
}

#[test]
fn repair_requires_a_shared_release_when_retained_catalog_consumers_disagree() {
    let source = json!({
        "lockfileVersion":"9.0",
        "catalogs":{"tools":{"dep":{"specifier":"^1","version":"1.0.1"}}},
        "importers":{
            ".":{"dependencies":{"dep":{"specifier":"catalog:tools","version":"1.0.1"}}},
            "app":{"dependencies":{"dep":{"specifier":"catalog:tools","version":"1.0.0"}}}
        },
        "packages":{"dep@1.0.0":{"resolution":{}},"dep@1.0.1":{"resolution":{}}},
        "snapshots":{"dep@1.0.0":{},"dep@1.0.1":{}}
    });
    let manifest = json!({"dependencies":{"dep":"catalog:tools"}});
    let manifests = BTreeMap::from([(".".into(), manifest.clone()), ("app".into(), manifest)]);
    for (runner, permits_split) in [("11.21.0", true), ("11.24.0", false)] {
        let config = WorkspaceConfig::from_pnpm_version(
            &json!({"catalogs":{"tools":{"dep":"^1"}}}),
            &runner.parse().unwrap(),
        )
        .unwrap();
        let fixed = repair(
            &source.to_string(),
            &RepairContext {
                manifests: &manifests,
                configuration: &config,
                patches: &BTreeMap::new(),
                parents: &[],
                registry: None,
                no_orphans: false,
            },
        );
        assert_eq!(fixed.is_ok(), permits_split, "{runner}: {fixed:?}");
    }
}

#[test]
fn repair_preserves_a_frozen_catalog_with_an_omitted_entry_and_an_npm_alias() {
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"catalogs":{"tools":{"cached":"^1","omitted":"^1","alias":"npm:child@^1"}}}),
        &"11.24.0".parse().unwrap(),
    )
    .unwrap();
    let source = json!({
        "lockfileVersion":"9.0",
        "catalogs":{"tools":{"cached":{"specifier":"^1","version":"1.0.1"},
                             "alias":{"specifier":"npm:child@^1","version":"1.0.1"}}},
        "importers":{".":{"dependencies":{
            "cached":{"specifier":"catalog:tools","version":"1.0.1"},
            "omitted":{"specifier":"catalog:tools","version":"1.0.0"},
            "alias":{"specifier":"catalog:tools","version":"child@1.0.0"}
        }}},
        "packages":{"cached@1.0.1":{"resolution":{}},"omitted@1.0.0":{"resolution":{}},"child@1.0.0":{"resolution":{}}},
        "snapshots":{"cached@1.0.1":{},"omitted@1.0.0":{},"child@1.0.0":{}}
    });
    let text = source.to_string();
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{
            "cached":"catalog:tools","omitted":"catalog:tools","alias":"catalog:tools"
        }}),
    )]);
    let fixed = repair(
        &text,
        &RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: false,
        },
    )
    .unwrap();
    assert!(fixed.documents_equal(&Lockfile::parse(&text).unwrap()));
}

#[test]
fn recovered_directory_checks_parent_agreement_only_for_reachable_records() {
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"dedupeInjectedDeps":false}),
        &"12.31.0".parse().unwrap(),
    )
    .unwrap();
    let meta = json!({"alias":{"injected":true}});
    let spec = "workspace:lib@^1";
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"dependencies":{"alias":spec},"dependenciesMeta":meta}),
        ),
        ("lib".into(), json!({"name":"lib","version":"1.0.0"})),
    ]);
    let key = "lib@file:lib";
    let project = json!({"lockfileVersion":"9.0","importers":{
        ".":{"dependencies":{"alias":{"specifier":spec,"version":key}},"dependenciesMeta":meta},"lib":{}},
        "packages":{key:{"resolution":{"type":"directory","directory":"lib"}}},
        "snapshots":{key:{}}});
    let parent = Lockfile::parse(&project.to_string()).unwrap();
    let mut damaged = project.clone();
    damaged["packages"] = json!({});
    damaged["snapshots"] = json!({"orphan@1.0.0":{}});
    let text = damaged.to_string();
    let run = |parents: &[(&Lockfile, &WorkspaceConfig)]| {
        repair(
            &text,
            &RepairContext {
                manifests: &manifests,
                configuration: &config,
                patches: &BTreeMap::new(),
                parents,
                registry: None,
                no_orphans: false,
            },
        )
    };
    let mut expected = project.clone();
    expected["snapshots"]["orphan@1.0.0"] = json!({});
    let full = (&parent, &config);
    assert_eq!(run(&[full, full]).unwrap().project(), Some(&expected));
    // Unrelated parents do not vote on a record they do not contain.
    // An unrelated named key in a different parent cannot change a
    // qualified file reference into an alias of an alias.
    let mut unrelated = damaged.clone();
    unrelated["snapshots"][format!("alias@{key}")] = json!({});
    let sparse = Lockfile::parse(&unrelated.to_string()).unwrap();
    let absent = (&sparse, &config);
    assert!(matches!(
        run(&[absent; 3]),
        Err(locksmith::LockfileError::ResolutionRequired { .. })
    ));
    for parents in [[absent, absent, full], [full, absent, absent]] {
        assert_eq!(run(&parents).unwrap().project(), Some(&expected));
    }
    for section in ["packages", "snapshots"] {
        let mut disagreement = project.clone();
        disagreement[section][key]["optional"] = json!(true);
        let other = Lockfile::parse(&disagreement.to_string()).unwrap();
        let parents = [full, full, (&other, &config)];
        for inputs in [&parents[1..], &parents[..]] {
            assert!(
                matches!(run(inputs), Err(locksmith::LockfileError::ResolutionRequired{path,..})
                if path == [section,key])
            );
        }
    }
}

#[test]
fn repair_requires_agreement_of_all_parents_that_supply_the_missing_record() {
    use locksmith::{LockfileError, RepairInput};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Parent {
        Absent,
        First,
        AlsoFirst,
        Second,
    }
    use Parent::*;

    let key = "tool@1.0.0";
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"tool":"1.0.0"}}))]);
    let parse = |doc: &serde_json::Value| Lockfile::parse(&doc.to_string()).unwrap();
    for (version, format, roots, edges) in [
        ("9.0", "v9", "importers", "snapshots"),
        ("13.0", "v13", "projects", "packages"),
    ] {
        let config = WorkspaceConfig::from_pnpm_version(
            &json!({"lockfile":{"format":format}}),
            &"12.31.0".parse().unwrap(),
        )
        .unwrap();
        let context: RepairContext = RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: false,
        };
        let absent = parse(&json!({"lockfileVersion":version, roots:{".":{}}}));
        let mut doc = json!({
            "lockfileVersion":version,
            roots:{".":{"dependencies":{"tool":{"specifier":"1.0.0","version":"1.0.0"}}}},
            "packages":{
                key:{"resolution":{"integrity":"sha512-tool"}},
                "leaf@1.0.0":{"resolution":{"integrity":"sha512-one"}},
                "leaf@1.1.0":{"resolution":{"integrity":"sha512-two"}}
            }
        });
        if edges == "snapshots" {
            doc["snapshots"] = json!({"leaf@1.0.0":{},"leaf@1.1.0":{}});
        }
        doc[edges][key]["dependencies"]["leaf"] = json!("1.0.0");
        let first = parse(&doc);
        let mut branch = doc.clone();
        branch[roots]["other"] = json!({});
        let also_first = parse(&branch);
        // v13 stores both records in one entry. The conflict must still
        // identify which logical record the parents disagree about.
        for (section, removed) in [("packages", "packages"), ("snapshots", edges)] {
            let mut alternative = doc.clone();
            if section == "packages" {
                alternative["packages"][key]["resolution"]["integrity"] = json!("sha512-other");
            } else {
                alternative[edges][key]["dependencies"]["leaf"] = json!("1.1.0");
            }
            let second = parse(&alternative);
            let mut damaged = doc.clone();
            damaged[removed]
                .as_object_mut()
                .unwrap()
                .remove(key)
                .unwrap();
            let input =
                RepairInput::parse_for_pnpm(&damaged.to_string(), config.pnpm_version.as_ref())
                    .unwrap();
            let source = |p| match p {
                Absent => &absent,
                First => &first,
                AlsoFirst => &also_first,
                Second => &second,
            };
            let check = |order: &[Parent]| {
                let parents: Vec<_> = order.iter().map(|&p| (source(p), &config)).collect();
                let result = input.apply(&context.with_parents(&parents));
                let label = format!("{version} {section} {order:?}");
                let has_first = order.contains(&First) || order.contains(&AlsoFirst);
                match (has_first, order.contains(&Second)) {
                    (true, true) | (false, false) => {
                        let Err(LockfileError::ResolutionRequired { path, request, .. }) = result
                        else {
                            panic!("{label}: {result:?}");
                        };
                        // Missing evidence can trigger a lookup. A conflict cannot.
                        let expected = if has_first { section } else { removed };
                        assert_eq!(path, [expected, key], "{label}");
                        assert_eq!(request.is_some(), !has_first, "{label}");
                    }
                    _ => {
                        let expected = if has_first { &first } else { &second };
                        let repaired = result.unwrap_or_else(|e| panic!("{label}: {e}"));
                        assert!(repaired.documents_equal(expected), "{label}");
                    }
                }
            };
            let choices = [Absent, First, AlsoFirst, Second];
            check(&[]);
            for a in choices {
                check(&[a]);
                for b in choices {
                    check(&[a, b]);
                    for c in choices {
                        check(&[a, b, c]);
                        for d in choices {
                            check(&[a, b, c, d]);
                        }
                    }
                }
            }
            // Exercise longer histories without fixing the positions of missing,
            // repeated, or contradictory evidence. The oracle depends only on
            // the distinct records present, never the first or last parent.
            proptest::proptest! {
                proptest::test_runner::Config::with_cases(32),
                |(mut order in proptest::collection::vec(proptest::sample::select(choices.to_vec()), 5..=32))| {
                    check(&order);
                    order.reverse();
                    check(&order);
                }
            }
        }
    }
}

#[test]
fn v13_recovery_rekeys_the_consumers_of_a_missing_peer_provider() {
    // Removing adapter shortens the key of consumer too. Both its direct
    // and forwarded bindings have to survive the second decode.
    for below in [false, true] {
        let config = WorkspaceConfig::from_pnpm_version(
            &json!({"lockfile":{"format":"v13"}}),
            &"12.31.0".parse().unwrap(),
        )
        .unwrap();
        let manifests = BTreeMap::from([(
            ".".into(),
            json!({"dependencies":{
                "consumer":"1.0.0","adapter":"1.0.0","host":"1.0.0"
            }}),
        )]);
        let mut doc = json!({
            "lockfileVersion":"13.0",
            "projects":{".":{"dependencies":{"consumer":"1.0.0","adapter":"1.0.0","host":"1.0.0"}}},
            "packages":{
                "consumer@1.0.0":{"integrity":"sha512-consumer","peerDependencies":{
                    "adapter":{"specifier":"*","version":"1.0.0"}
                }},
                "adapter@1.0.0":{"integrity":"sha512-adapter","peerDependencies":{
                    "host":{"specifier":"*","version":"1.0.0"}
                }},
                "host@1.0.0":{"integrity":"sha512-host"}
            }
        });
        if below {
            doc["packages"]["consumer@1.0.0"]["peerDependencies"]["adapter"] =
                json!({"version":"1.0.0","below":true});
            doc["packages"]["consumer@1.0.0"]["dependencies"] = json!({"reader":"1.0.0"});
            doc["packages"]["reader@1.0.0"] = json!({"integrity":"sha512-reader",
                "peerDependencies":{"adapter":{"specifier":"*","version":"1.0.0"}}
            });
        }
        // The wire selector is redundant while the consumer exists, but
        // distinguishes two witnesses if its provider is itself peer-bound.
        if !below {
            doc["projects"]["."]["dependencies"]["consumer"] = json!({
                "specifier":"1.0.0", "with":{"adapter":{"version":"1.0.0","with":{"host":"1.0.0"}}}
            });
            doc["packages"]["consumer@1.0.0"]["peerDependencies"]["adapter"]["with"] =
                json!({"host":"1.0.0"});
        }
        let parent = Lockfile::parse(&doc.to_string()).unwrap();
        assert_record_recovery(
            &parent,
            &RepairContext {
                manifests: &manifests,
                configuration: &config,
                patches: &BTreeMap::new(),
                parents: &[],
                registry: None,
                no_orphans: false,
            },
        );
    }
}

// Only the declared ranges belong in the manifests. The nested selectors
// and the selected instances must come from the wire graph and its parents.
fn peer_manifests(parent: &Lockfile) -> BTreeMap<String, serde_json::Value> {
    let mut manifests = BTreeMap::new();
    for (id, project) in parent.project().unwrap()["importers"].as_object().unwrap() {
        let mut manifest = json!({});
        for (name, pin) in project["dependencies"].as_object().into_iter().flatten() {
            manifest["dependencies"][name] = pin["specifier"].clone();
        }
        manifests.insert(id.clone(), manifest);
    }
    manifests
}

fn assert_v13_peer_recovery(parent: &Lockfile, configuration: &WorkspaceConfig) {
    parent.validate(Default::default()).unwrap();
    assert_record_recovery(
        parent,
        &RepairContext {
            manifests: &peer_manifests(parent),
            configuration,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: true,
        },
    );
}

#[test]
fn v13_recovery_keeps_distinct_consumers_when_a_selected_provider_is_missing() {
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"},"dedupePeers":false}),
        &"12.31.0".parse().unwrap(),
    )
    .unwrap();
    let provider = |host: &str| json!({"version":"1.0.0","with":{"host":host}});
    let project = |host: &str| {
        json!({"dependencies":{
            "host":host,
            "p":{"specifier":"1.0.0","with":{"host":host}},
            "q":{"specifier":"1.0.0","with":{"p":provider(host)}}
        }})
    };
    // Both q instances name p@1.0.0. Only the nested host selector
    // distinguishes their keys when one of the p instances is removed.
    let doc = json!({
        "lockfileVersion":"13.0",
        "settings":{"dedupePeers":false},
        "projects":{".":{},"left":project("1.0.0"),"right":project("2.0.0")},
        "packages":{
            "host@1.0.0":{"integrity":"sha512-one"},
            "host@2.0.0":{"integrity":"sha512-two"},
            "p@1.0.0":{"integrity":"sha512-p","peerDependencies":{"host":"*"},"snapshots":[
                {"peerDependencies":{"host":{"version":"1.0.0"}}},
                {"peerDependencies":{"host":{"version":"2.0.0"}}}
            ]},
            "q@1.0.0":{"integrity":"sha512-q","peerDependencies":{"p":"*"},"snapshots":[
                {"peerDependencies":{"p":provider("1.0.0")}},
                {"peerDependencies":{"p":provider("2.0.0")}}
            ]}
        }
    });
    let parent = Lockfile::parse(&doc.to_string()).unwrap();
    let importers = &parent.project().unwrap()["importers"];
    for (id, host) in [("left", "1.0.0"), ("right", "2.0.0")] {
        assert_eq!(
            importers[id]["dependencies"]["q"]["version"],
            format!("1.0.0(p@1.0.0(host@{host}))")
        );
    }
    assert_v13_peer_recovery(&parent, &config);

    let mut named = doc.clone();
    named["packages"]["p@1.0.0"]["snapshots"][0]["peerDependencies"]["host"]["version"] =
        json!("host@1.0.0");
    assert_v13_peer_recovery(&Lockfile::parse(&named.to_string()).unwrap(), &config);

    let mut named = doc;
    named["packages"]["q@1.0.0"]["snapshots"][0]["peerDependencies"]["p"]["with"]["host"] =
        json!("host@1.0.0");
    assert_v13_peer_recovery(&Lockfile::parse(&named.to_string()).unwrap(), &config);
}

#[test]
fn v13_an_empty_provider_selector_preserves_the_unbound_instance() {
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"}}),
        &"12.31.0".parse().unwrap(),
    )
    .unwrap();
    let doc = json!({"lockfileVersion":"13.0","projects":{
        ".":{"dependencies":{"p":"1.0.0","q":{"specifier":"1.0.0","with":{"p":{"version":"1.0.0","with":{}}}}}},
        "app":{"dependencies":{"host":"1.0.0","p":"1.0.0","q":{"specifier":"1.0.0","with":{"p":{"version":"1.0.0","with":{"host":"1.0.0"}}}}}}
    },"packages":{
        "host@1.0.0":{"integrity":"sha512-host"},
        "p@1.0.0":{"integrity":"sha512-p","peerDependencies":{"host":{"specifier":"*","optional":true}},
            "snapshots":[{},{"peerDependencies":{"host":{"version":"1.0.0"}}}]},
        "q@1.0.0":{"integrity":"sha512-q","peerDependencies":{"p":"*"},"snapshots":[
            {"peerDependencies":{"p":{"version":"1.0.0","with":{}}}},
            {"peerDependencies":{"p":{"version":"1.0.0","with":{"host":"1.0.0"}}}}
        ]}
    }});
    assert_v13_peer_recovery(&Lockfile::parse(&doc.to_string()).unwrap(), &config);
}

#[test]
fn v13_an_implicit_binding_can_satisfy_a_nested_selector_without_a_parent() {
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{
            "q":"1.0.0","p":"1.0.0","host":"1.0.0","engine":"1.0.0"
        }}),
    )]);
    let input = json!({"lockfileVersion":"13.0","projects":manifests,"packages":{
        "engine@1.0.0":{"integrity":"sha512-e"},
        "host@1.0.0":{"integrity":"sha512-h","peerDependencies":{"engine":{"version":"1.0.0","specifier":"*"}}},
        "p@1.0.0":{"integrity":"sha512-p","peerDependencies":{"host":{"version":"1.0.0","specifier":"*"}}},
        "q@1.0.0":{"integrity":"sha512-q","peerDependencies":{"p":{"specifier":"*","version":"1.0.0",
            "with":{"host":{"version":"1.0.0","with":{"engine":"1.0.0"}}}}}}
    }}).to_string();
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"}}),
        &"12.31.0".parse().unwrap(),
    )
    .unwrap();
    let lock = repair(
        &input,
        &RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: false,
        },
    )
    .unwrap();
    assert_eq!(lock.to_yaml(Default::default()).unwrap(), input);
    assert!(lock.documents_equal(&Lockfile::parse(&input).unwrap()));
}

#[test]
fn v13_an_explicit_incoming_selector_beats_a_parents_implicit_tie() {
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"}}),
        &"12.31.0".parse().unwrap(),
    )
    .unwrap();
    let mut doc = json!({"lockfileVersion":"13.0","projects":{
        ".":{"dependencies":{"host":"1.0.0","q":{"specifier":"1.0.0","with":{
            "p":{"version":"1.0.0","with":{"host":"1.0.0"}}
        }}}},
        "app":{"dependencies":{"p":"1.0.0","host":"2.0.0"}}
    },"packages":{
        "host@1.0.0":{"integrity":"sha512-one"},
        "host@2.0.0":{"integrity":"sha512-two"},
        "p@1.0.0":{"integrity":"sha512-p","peerDependencies":{"host":"*"},"snapshots":[
            {"peerDependencies":{"host":{"version":"1.0.0"}}},
            {"peerDependencies":{"host":{"version":"2.0.0"}}}
        ]},
        "q@1.0.0":{"integrity":"sha512-q","peerDependencies":{"p":{"specifier":"*","version":"1.0.0"}}}
    }});
    let parent = Lockfile::parse(&doc.to_string()).unwrap();
    let deps = &mut doc["projects"]["."]["dependencies"];
    deps["host"] = json!("2.0.0");
    deps["q"]["with"]["p"]["with"]["host"] = json!("2.0.0");
    doc["packages"]["p@1.0.0"]["snapshots"]
        .as_array_mut()
        .unwrap()
        .remove(0);
    doc["packages"]
        .as_object_mut()
        .unwrap()
        .remove("host@1.0.0");
    let text = doc.to_string();
    let current = Lockfile::parse(&text).unwrap();
    current.validate(Default::default()).unwrap();
    let repaired = repair(
        &text,
        &RepairContext {
            manifests: &peer_manifests(&current),
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[(&parent, &config)],
            registry: None,
            no_orphans: true,
        },
    )
    .unwrap();
    assert!(repaired.documents_equal(&current));
    assert_eq!(repaired.to_yaml(Default::default()).unwrap(), text);
}

#[test]
fn v13_a_new_nested_provider_beats_an_older_parent_with_both_variants() {
    let text = include_str!("fixtures/outer-renderer/v13-installed.yaml");
    let parent = Lockfile::parse(text).unwrap();
    let mut doc: serde_json::Value = serde_saphyr::from_str(text).unwrap();
    // The old card is gone because its consumer moved to engine 3.
    // Its surviving sibling and the parent's old choice have identical
    // host and renderer releases, but different nested engine instances.
    let seed = &mut doc["projects"]["apps/aa-seed"]["dependencies"];
    seed["engine"] = json!("3.0.0");
    seed["host"] = json!({"specifier":"2.0.0","with":{"renderer":{
        "version":"1.0.0","with":{"engine":"3.0.0"}
    }}});
    doc["packages"]["card@1.0.0"]["snapshots"]
        .as_array_mut()
        .unwrap()
        .remove(0);
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"resolvePeersFromWorkspaceRoot":false}),
        &"13.0.0-alpha.0".parse().unwrap(),
    )
    .unwrap();
    // A project without a visible host has no evidence to displace
    // the current card either. The remaining peer is supplied below it.
    for visible in [true, false] {
        if !visible {
            doc["projects"]["apps/aa-seed"]["dependencies"]
                .as_object_mut()
                .unwrap()
                .remove("host");
        }
        let text = doc.to_string();
        let current = Lockfile::parse(&text).unwrap();
        current.validate(Default::default()).unwrap();
        let repaired = repair(
            &text,
            &RepairContext {
                manifests: &peer_manifests(&current),
                configuration: &config,
                patches: &BTreeMap::new(),
                parents: &[(&parent, &config)],
                registry: None,
                no_orphans: false,
            },
        )
        .unwrap();
        assert_eq!(repaired.to_yaml(Default::default()).unwrap(), text);
    }
}

#[test]
fn v13_a_restored_ordinary_ancestor_supplies_the_selected_peer() {
    let mut doc: serde_json::Value =
        serde_saphyr::from_str(include_str!("fixtures/outer-renderer/v13-base.yaml")).unwrap();
    let deps = &mut doc["projects"]["apps/aaa-stable"]["dependencies"];
    doc["packages"]["bridge@1.0.0"] = json!({
        "integrity":"sha512-bridge",
        "dependencies":std::mem::replace(deps, json!({"bridge":"1.0.0"}))
    });
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"resolvePeersFromWorkspaceRoot":false}),
        &"13.0.0-alpha.0".parse().unwrap(),
    )
    .unwrap();
    let parent = Lockfile::parse(&doc.to_string()).unwrap();
    assert_v13_peer_recovery(&parent, &config);
}

#[test]
fn v13_recovery_preserves_outer_renderer_bindings_in_native_graphs() {
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"resolvePeersFromWorkspaceRoot":false}),
        &"13.0.0-alpha.0".parse().unwrap(),
    )
    .unwrap();
    for text in [
        include_str!("fixtures/outer-renderer/v13-base.yaml"),
        include_str!("fixtures/outer-renderer/v13-installed.yaml"),
        include_str!("fixtures/outer-renderer/v13-viewer-base.yaml"),
        include_str!("fixtures/outer-renderer/v13-viewer-installed.yaml"),
    ] {
        let parent = Lockfile::parse_for_pnpm(text, config.pnpm_version.as_ref()).unwrap();
        assert_v13_peer_recovery(&parent, &config);
    }
}

#[test]
fn v13_a_surviving_optional_peer_must_not_leak_into_another_workspace() {
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"}}),
        &"12.31.0".parse().unwrap(),
    )
    .unwrap();
    let manifests = BTreeMap::from([
        (".".into(), json!({"dependencies":{"plugin":"1.0.0"}})),
        (
            "with-host".into(),
            json!({"dependencies":{"plugin":"1.0.0","host":"1.0.0"}}),
        ),
    ]);
    let mut doc = json!({
        "lockfileVersion":"13.0",
        "projects":manifests,
        "packages":{
            "host@1.0.0":{"integrity":"sha512-host"},
            "plugin@1.0.0":{
                "integrity":"sha512-plugin",
                "peerDependencies":{"host":{"specifier":"*","optional":true}},
                "snapshots":[{},{"peerDependencies":{"host":{"version":"1.0.0"}}}]
            }
        }
    });
    let parent = Lockfile::parse(&doc.to_string()).unwrap();
    // An empty selector still prefers a version with fewer bindings.
    doc["projects"]["."]["dependencies"]["plugin"] = json!({"specifier":"1.0.0","with":{}});
    doc["packages"]["plugin@1.0.0"]["snapshots"]
        .as_array_mut()
        .unwrap()
        .remove(0);
    let restored = repair(
        &doc.to_string(),
        &RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[(&parent, &config)],
            registry: None,
            no_orphans: false,
        },
    )
    .unwrap();
    assert!(restored.documents_equal(&parent));
    let graph = parent.project().unwrap();
    assert_eq!(
        graph["importers"]["."]["dependencies"]["plugin"]["version"],
        "1.0.0"
    );
    assert_eq!(
        graph["importers"]["with-host"]["dependencies"]["plugin"]["version"],
        "1.0.0(host@1.0.0)"
    );
    assert_record_recovery(
        &parent,
        &RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: false,
        },
    );
}

#[test]
fn v13_repair_recomputes_inherited_peer_names_only_where_implicit() {
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"}}),
        &"12.31.0".parse().unwrap(),
    )
    .unwrap();
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"host":"1.0.0","explicit":"1.0.0"}}),
    )]);
    let doc = json!({
        "lockfileVersion":"13.0",
        "projects":manifests,
        "packages":{
            "host@1.0.0":{"integrity":"sha512-host", "dependencies":{"bridge":"1.0.0","plugin":"1.0.0"}},
            "plugin@1.0.0":{"integrity":"sha512-plugin","peerDependencies":{"host":{"specifier":"*","version":"1.0.0"}}},
            "explicit@1.0.0":{"integrity":"sha512-other","unboundPeerDependencies":[],"dependencies":{"bridge":"1.0.0"}},
            "bridge@1.0.0":{"integrity":"sha512-mid","dependencies":{"leaf":"leaf@1.0.0"}},
            "leaf@1.0.0":{"integrity":"sha512-leaf","peerDependencies":{"absent":{"specifier":"*","optional":true}}}
        }
    });
    let parent = Lockfile::parse(&doc.to_string()).unwrap();
    let snapshots = &parent.project().unwrap()["snapshots"];
    assert_eq!(
        snapshots["host@1.0.0"]["transitivePeerDependencies"],
        json!(["absent"])
    );
    assert!(
        snapshots["explicit@1.0.0"]
            .get("transitivePeerDependencies")
            .is_none()
    );
    assert_record_recovery(
        &parent,
        &RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: false,
        },
    );
}
