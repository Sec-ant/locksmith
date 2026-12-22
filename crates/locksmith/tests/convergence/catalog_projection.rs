mod missing_provider;
use super::{change, lock, parse};
use locksmith::{Lockfile, LockfileError, converge};
use serde_json::{Value, json};

#[test]
fn projecting_a_catalog_tag_keeps_the_release_witnessed_by_the_selected_entry() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};
    use std::collections::BTreeMap;
    let make = |slot: &str, target: &str, tag: &str, version: &str, edited| {
        let name = "autorest";
        let declared = if target == name {
            tag.to_owned()
        } else {
            format!("npm:{target}@{tag}")
        };
        let spec = if slot == "default" {
            "catalog:".to_owned()
        } else {
            format!("catalog:{slot}")
        };
        let reference = if target == name {
            version.to_owned()
        } else {
            format!("{target}@{version}")
        };
        let settings = if slot == "default" {
            json!({"packages":["app"],"catalog":{name:declared}})
        } else {
            json!({"packages":["app"],"catalogs":{slot:{name:declared}}})
        };
        let config =
            WorkspaceConfig::from_pnpm_version(&settings, &"10.10.0".parse().unwrap()).unwrap();
        let mut root = json!({"devDependencies":{name:spec}});
        let app = json!({"dependencies":{name:spec}});
        let importer = json!({"specifier":spec,"version":reference});
        let mut doc = json!({"lockfileVersion":"9.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "catalogs":{slot:{name:{"specifier":declared,"version":version}}},
            "importers":{".":{"devDependencies":{name:importer}},"app":{"dependencies":{name:importer}}},
            "packages":{format!("{target}@{version}"):{"resolution":{"integrity":"sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU="}}},
            "snapshots":{format!("{target}@{version}"):{}}
        });
        if edited {
            root["dependencies"]["added"] = "1.0.0".into();
            doc["importers"]["."]["dependencies"]["added"] =
                json!({"specifier":"1.0.0","version":"1.0.0"});
            doc["packages"]["added@1.0.0"] = json!({"resolution":{"integrity":"sha256-LPJNul+wow4m6DsqxbninhsWHlwfp0JecwQzYpOLmCQ="}});
            doc["snapshots"]["added@1.0.0"] = json!({});
        }
        (parse(doc), config, root, app)
    };
    for (slot, package, tag, different_pin, expected) in [
        ("default", "autorest", "latest", false, "3.7.1"),
        ("default", "autorest", "latest", true, "3.7.1"),
        ("default", "autorest", "previous", false, "3.7.2"),
        ("default", "different-tool", "latest", false, "3.7.2"),
        ("other", "autorest", "latest", false, "3.7.2"),
    ] {
        let (mut base, before, mut old_root, old_app) = make(slot, package, tag, "3.7.1", false);
        if different_pin {
            // This importer previously used a different concrete release
            // directly. Only the other consumer witnesses the selected tag.
            let mut doc = base.project().unwrap().clone();
            old_root["devDependencies"]["autorest"] = "3.7.0".into();
            doc["importers"]["."]["devDependencies"]["autorest"] =
                json!({"specifier":"3.7.0","version":"3.7.0"});
            doc["packages"]["autorest@3.7.0"] = doc["packages"]["autorest@3.7.1"].clone();
            doc["snapshots"]["autorest@3.7.0"] = json!({});
            base = parse(doc);
        }
        let (installed, after, new_root, new_app) =
            make("default", "autorest", "latest", "3.7.2", true);
        let opts = ConvergeOptions {
            baseline_configuration: Some(&before),
            configuration: Some(&after),
            ..Default::default()
        };
        let changes = [
            change(".", &old_root, &new_root),
            change("app", &old_app, &new_app),
        ];
        let out = converge(&base, &installed, &changes, opts).unwrap();
        let doc = out.project().unwrap();
        assert_eq!(doc["catalogs"]["default"]["autorest"]["version"], expected);
        assert_eq!(
            doc["importers"]["."]["devDependencies"]["autorest"]["version"],
            expected
        );
        assert_eq!(
            doc["importers"]["app"]["dependencies"]["autorest"]["version"],
            expected
        );
        assert!(
            converge(&base, &out, &changes, opts)
                .unwrap()
                .documents_equal(&out)
        );
        out.validate_workspace(
            &BTreeMap::from([(".".into(), new_root), ("app".into(), new_app)]),
            &Default::default(),
            &after,
            &Default::default(),
            Default::default(),
            |_| Ok(None),
        )
        .unwrap();
    }
}

#[test]
fn frozen_catalog_validation_uses_the_runners_release_and_alias_rules() {
    use locksmith::WorkspaceConfig;
    use std::collections::BTreeMap;

    for (runner, rejects_bare, rejects_alias) in [
        ("11.21.0", false, false),
        ("11.22.0", true, false),
        ("12.25.1", false, false),
        ("12.26.0", true, true),
    ] {
        for alias in [false, true] {
            let package = if alias { "real-tool" } else { "tool" };
            let spec = if alias { "npm:real-tool@^1" } else { "^1" };
            let config = WorkspaceConfig::from_pnpm_version(
                &json!({"packages":["app"],"catalogs":{"tools":{"tool":spec}}}),
                &runner.parse().unwrap(),
            )
            .unwrap();
            for split in [false, true] {
                let mut doc = json!({
                    "lockfileVersion":"9.0",
                    "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
                    "catalogs":{"tools":{"tool":{"specifier":spec,"version":"1.0.1"}}}
                });
                let mut manifests = BTreeMap::new();
                for (id, host, version) in [
                    (".", "1.0.0", "1.0.1"),
                    ("app", "2.0.0", if split { "1.0.0" } else { "1.0.1" }),
                ] {
                    let instance = format!("{version}(host@{host})");
                    let pin = if alias {
                        format!("{package}@{instance}")
                    } else {
                        instance.clone()
                    };
                    manifests.insert(
                        id.into(),
                        json!({"dependencies":{"host":host,"tool":"catalog:tools"}}),
                    );
                    doc["importers"][id]["dependencies"] = json!({
                        "host":{"specifier":host,"version":host},
                        "tool":{"specifier":"catalog:tools","version":pin}});
                    doc["packages"][format!("host@{host}")] =
                        json!({"resolution":{"integrity":"sha512-host"}});
                    doc["snapshots"][format!("host@{host}")] = json!({});
                    doc["packages"][format!("{package}@{version}")] = json!({"resolution":{"integrity":"sha512-tool"},"peerDependencies":{"host":"*"}});
                    doc["snapshots"][format!("{package}@{instance}")] =
                        json!({"dependencies":{"host":host}});
                }
                let result = parse(doc).validate_workspace(
                    &manifests,
                    &Default::default(),
                    &config,
                    &Default::default(),
                    Default::default(),
                    |_| Ok(None),
                );
                if split && if alias { rejects_alias } else { rejects_bare } {
                    assert!(
                        matches!(result, Err(LockfileError::InvalidGraph(ref issues)) if issues.iter().any(|i| i.path == ["importers","app","dependencies","tool"])),
                        "{runner}: {result:?}"
                    );
                } else {
                    result
                        .unwrap_or_else(|e| panic!("{runner}, alias={alias}, split={split}: {e}"));
                }
            }
        }
    }
}

#[test]
fn a_new_consumer_can_reuse_an_exact_catalog_release_without_adding_a_catalog_record() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};
    let make = |installed: bool| {
        let spec = if installed {
            "catalog:toolchain"
        } else {
            "2.8.1"
        };
        let manifest = json!({"dependencies":{"tslib":spec}});
        let lock = lock(
            json!({"app":{"dependencies":{"tslib":{"specifier":spec,"version":"2.8.1"}}}}),
            json!({"tslib@2.8.1":{}}),
        );
        let mut doc = lock.project().unwrap().clone();
        let mut config = json!({"catalogs":{"toolchain":{"tslib":"2.8.1"}}});
        if installed {
            config["overrides"] = json!({"unused":"1.0.0"});
            doc["overrides"] = config["overrides"].clone();
            doc["catalogs"] =
                json!({"toolchain":{"tslib":{"specifier":"2.8.1","version":"2.8.1"}}});
        }
        (
            WorkspaceConfig::from_pnpm(&config).unwrap(),
            manifest,
            parse(doc),
        )
    };
    let (before, old, base) = make(false);
    let (after, new, installed) = make(true);
    let changes = [change("app", &old, &new)];
    let opts = ConvergeOptions {
        baseline_configuration: Some(&before),
        configuration: Some(&after),
        ..Default::default()
    };
    let result = converge(&base, &installed, &changes, opts).unwrap();
    let doc = result.project().unwrap();
    assert_eq!(doc["importers"], installed.project().unwrap()["importers"]);
    assert_eq!(doc["snapshots"], base.project().unwrap()["snapshots"]);
    assert!(doc.get("catalogs").is_none());
    assert_eq!(
        converge(&base, &result, &changes, opts)
            .unwrap()
            .to_yaml(locksmith::FormatOptions::default())
            .unwrap(),
        result.to_yaml(locksmith::FormatOptions::default()).unwrap()
    );
}

#[test]
fn a_raised_peer_minimum_moves_the_catalog_and_all_of_its_consumers_together() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"catalog":{"host":"^1.0.0"}}),
        &"12.30.1".parse().unwrap(),
    )
    .unwrap();
    let options = ConvergeOptions {
        baseline_configuration: Some(&config),
        configuration: Some(&config),
        ..Default::default()
    };
    let legacy = json!({"dependencies":{"host":"catalog:","other":"^1"}});
    let app = json!({"dependencies":{"host":"catalog:","plugin":"1.0.0"}});
    let make = |existing: bool, wants: Option<&str>| {
        let version = if wants.is_some() { "1.1.0" } else { "1.0.0" };
        let host = json!({"specifier":"catalog:","version":version});
        let mut projects = json!({"app":{},"legacy":{"dependencies":{
            "host":host,"other":{"specifier":"^1","version":version}
        }}});
        if existing || wants.is_some() {
            projects["app"]["dependencies"]["host"] = host;
        }
        let mut snapshots = json!({format!("host@{version}"): {}, format!("other@{version}"):{}});
        if wants.is_some() {
            let reference = format!("1.0.0(host@{version})");
            projects["app"]["dependencies"]["plugin"] =
                json!({"specifier":"1.0.0","version":reference});
            snapshots[format!("plugin@{reference}")] = json!({"dependencies":{"host":version}});
        }
        let mut doc = lock(projects, snapshots).project().unwrap().clone();
        doc["catalogs"] = json!({"default":{"host":{"specifier":"^1.0.0","version":version}}});
        if let Some(range) = wants {
            doc["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"host":range});
        }
        parse(doc)
    };
    for existing in [false, true] {
        let before = if existing {
            json!({"dependencies":{"host":"catalog:"}})
        } else {
            json!({})
        };
        let changes = [
            change("app", &before, &app),
            change("legacy", &legacy, &legacy),
        ];
        let baseline = make(existing, None);
        for (range, expected) in [("^1.1.0", "1.1.0"), ("^1.0.0", "1.0.0")] {
            let candidate = make(existing, Some(range));
            let result = converge(&baseline, &candidate, &changes, options).unwrap();
            let doc = result.project().unwrap();
            assert_eq!(doc["catalogs"]["default"]["host"]["version"], expected);
            for id in ["app", "legacy"] {
                assert_eq!(
                    doc["importers"][id]["dependencies"]["host"]["version"],
                    expected
                );
            }
            assert_eq!(
                doc["importers"]["legacy"]["dependencies"]["other"]["version"],
                "1.0.0"
            );
            assert_eq!(
                doc["importers"]["app"]["dependencies"]["plugin"]["version"],
                format!("1.0.0(host@{expected})")
            );
            let again = converge(&baseline, &result, &changes, options).unwrap();
            assert_eq!(again.project(), result.project());
        }
    }
}

#[test]
fn a_catalog_consumer_keeps_its_compatible_pin_when_the_cached_release_changes() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};

    let manifest = json!({"dependencies":{"tool":"catalog:tools"}});
    let range = "npm:@scope/tool@^1.0.0";
    let config = json!({"catalogs":{"tools":{"tool":range}}});
    let before = WorkspaceConfig::from_pnpm(&config).unwrap();
    let mut changed = config;
    changed["catalog"] = json!({"unrelated":"2.0.0"});
    let after = WorkspaceConfig::from_pnpm(&changed).unwrap();
    let options = ConvergeOptions {
        baseline_configuration: Some(&before),
        configuration: Some(&after),
        ..Default::default()
    };
    let make = |cached: &str, imported: &str| {
        let source = lock(
            json!({
                "app":{"dependencies":{"tool":{"specifier":"catalog:tools","version":imported}}},
                "second":{"dependencies":{"tool":{"specifier":"catalog:tools","version":"@scope/tool@1.0.0"}}}
            }),
            json!({"@scope/tool@1.0.0":{},"@scope/tool@1.0.1":{},"@scope/tool@2.0.0":{},"other@1.0.1":{}}),
        );
        let mut doc = source.project().unwrap().clone();
        doc["catalogs"] = json!({"tools":{"tool":{"specifier":range,"version":cached}}});
        parse(doc)
    };
    let base = make("1.0.1", "@scope/tool@1.0.1");
    let installed = make("1.0.0", "@scope/tool@1.0.1");
    let changes = [
        change("app", &manifest, &manifest),
        change("second", &manifest, &manifest),
    ];
    let result = converge(&base, &installed, &changes, options).unwrap();
    assert_eq!(
        result.project().unwrap()["importers"],
        base.project().unwrap()["importers"]
    );
    assert_eq!(
        result.project().unwrap()["catalogs"],
        base.project().unwrap()["catalogs"]
    );
    installed
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    assert_eq!(
        converge(&base, &result, &changes, options)
            .unwrap()
            .to_yaml(locksmith::FormatOptions::default())
            .unwrap(),
        result.to_yaml(locksmith::FormatOptions::default()).unwrap()
    );

    for (cached, imported) in [
        ("1.0.0", "@scope/tool@2.0.0"),
        ("1.0.0", "other@1.0.1"),
        ("2.0.0", "@scope/tool@1.0.1"),
    ] {
        let invalid = make(cached, imported);
        assert!(
            invalid
                .validate(locksmith::ValidateOptions::default())
                .is_err()
        );
        assert!(converge(&base, &invalid, &changes, options).is_err());
    }
}

#[test]
fn converge_adds_and_removes_catalog_entries_when_workspace_config_is_unchanged() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};

    let config =
        WorkspaceConfig::from_pnpm(&json!({"catalogs":{"tools":{"pkg":"^1.0.0"}}})).unwrap();

    let without_consumer = parse(json!({
        "lockfileVersion": "9.0",
        "importers": {".": {}, "app": {}},
        "packages": {},
        "snapshots": {}
    }));
    let with_consumer = parse(json!({
        "lockfileVersion": "9.0",
        "catalogs": {"tools": {"pkg": {"specifier": "^1.0.0", "version": "1.0.1"}}},
        "importers": {".": {}, "app": {"dependencies": {"pkg": {"specifier": "catalog:tools", "version": "1.0.1"}}}},
        "packages": {"pkg@1.0.1": {"resolution": {"integrity": "sha512-pkg"}}},
        "snapshots": {"pkg@1.0.1": {}}
    }));

    let unused_manifest = json!({});
    let consumer_manifest = json!({"dependencies": {"pkg": "catalog:tools"}});

    for baseline_configuration in [Some(&config), None] {
        let options = ConvergeOptions {
            baseline_configuration,
            configuration: Some(&config),
            ..Default::default()
        };
        let added = converge(
            &without_consumer,
            &with_consumer,
            &[change("app", &unused_manifest, &consumer_manifest)],
            options,
        )
        .unwrap();
        assert_eq!(
            added.project().unwrap()["catalogs"],
            json!({"tools": {"pkg": {"specifier": "^1.0.0", "version": "1.0.1"}}})
        );

        let removed = converge(
            &with_consumer,
            &without_consumer,
            &[change("app", &consumer_manifest, &unused_manifest)],
            options,
        )
        .unwrap();
        assert!(removed.project().unwrap().get("catalogs").is_none());
    }
}

#[test]
fn converge_adds_a_catalog_consumer_linked_to_another_importer() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};

    let config = WorkspaceConfig::from_pnpm(
        &json!({"catalogs":{"tools":{"pkg":"^1.0.0"}}, "linkWorkspacePackages":true}),
    )
    .unwrap();
    let options = ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };
    let baseline = parse(json!({
        "lockfileVersion": "9.0", "importers": {".": {}, "app": {}, "packages/pkg": {}}
    }));
    let mut installed = json!({
        "lockfileVersion": "9.0",
        "catalogs": {"tools": {"pkg": {"specifier": "^1.0.0", "version": "1.0.1"}}},
        "importers": {".": {}, "packages/pkg": {}, "app": {"dependencies": {
            "pkg": {"specifier": "catalog:tools", "version": "link:../packages/pkg"}
        }}}
    });
    let before = json!({});
    let after = json!({"dependencies":{"pkg":"catalog:tools"}});
    let changes = [change("app", &before, &after)];
    let linked = converge(&baseline, &parse(installed.clone()), &changes, options).unwrap();
    assert_eq!(
        linked.project().unwrap()["importers"]["app"]["dependencies"]["pkg"]["version"],
        "link:../packages/pkg"
    );
    assert_eq!(linked.project().unwrap()["catalogs"], installed["catalogs"]);
    linked
        .validate(locksmith::ValidateOptions::default())
        .unwrap();

    installed["importers"]["app"]["dependencies"]["pkg"]["version"] = "link:../missing".into();
    assert!(converge(&baseline, &parse(installed), &changes, options).is_err());
}

#[test]
fn inferred_catalog_refresh_keeps_the_baseline_pin_with_equivalent_settings() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};
    let config = WorkspaceConfig::from_pnpm(&json!({"catalog":{"dep":"^1"}})).unwrap();
    let options = ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };
    let project = |version: &str| {
        json!({
            "lockfileVersion":"9.0",
            "catalogs":{"default":{"dep":{"specifier":"^1","version":version}}},
            "importers":{".":{"dependencies":{"dep":{"specifier":"catalog:","version":version}}}},
            "packages":{format!("dep@{version}"):{"resolution":{}}},
            "snapshots":{format!("dep@{version}"):{}}
        })
    };
    let baseline = parse(project("1.0.1"));
    let mut donor = project("1.0.2");
    donor["settings"] = json!({"autoInstallPeers":true,"excludeLinksFromLockfile":false});
    let converged = converge(&baseline, &parse(donor.clone()), &[], options).unwrap();
    assert_eq!(converged.project(), baseline.project());
    donor["settings"]["autoInstallPeers"] = false.into();
    assert!(matches!(converge(&baseline, &parse(donor), &[], options),
        Err(LockfileError::ResolutionRequired { path, .. }) if path == ["configuration"]
    ));
}

#[test]
fn inferred_catalog_projection_checks_the_retained_bootstrap_graph() {
    use locksmith::{ConvergeOptions, DocumentKind, WorkspaceConfig};
    let config = WorkspaceConfig::from_pnpm(&json!({"catalog":{"dep":"^1"}})).unwrap();
    let options = ConvergeOptions {
        configuration: Some(&config),
        ..Default::default()
    };
    let lock = |version: &str, broken: bool| {
        let environment = json!({
            "lockfileVersion":"9.0",
            "importers":{".":{"configDependencies":{}}},
            "packages":{"env@1.0.0":{"resolution":{}}},
            "snapshots":{"env@1.0.0": if broken { json!({"dependencies":{"missing":"1.0.0"}}) } else { json!({}) }}
        });
        let project = json!({
            "lockfileVersion":"9.0",
            "catalogs":{"default":{"dep":{"specifier":"^1","version":version}}},
            "importers":{".":{"dependencies":{"dep":{"specifier":"catalog:","version":version}}}},
            "packages":{format!("dep@{version}"):{"resolution":{}}},
            "snapshots":{format!("dep@{version}"):{}}
        });
        Lockfile::parse(&format!("{environment}\n---\n{project}\n")).unwrap()
    };
    let baseline = lock("1.0.1", false);
    let donor = lock("1.0.2", false);
    let result = converge(&baseline, &donor, &[], options).unwrap();
    assert_eq!(result.environment(), baseline.environment());
    assert!(matches!(
        converge(&lock("1.0.1", true), &donor, &[], options),
        Err(LockfileError::InvalidGraph(issues)) if issues.iter().any(|issue| issue.document == DocumentKind::Environment && issue.path == ["snapshots", "env@1.0.0", "missing"])
    ));
}

#[test]
fn catalog_projection_rejects_links_to_the_wrong_existing_destination() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};
    for (runner, root_relative) in [((11, 28, 12), false), ((12, 21, 0), true)] {
        let config = |destination| {
            WorkspaceConfig::from_pnpm_version(
                &json!({"catalog": {"dep":format!("workspace:./packages/{destination}")}}),
                &runner.into(),
            )
            .unwrap()
        };
        let [before, after] = [config("old"), config("new")];
        let options = ConvergeOptions {
            baseline_configuration: Some(&before),
            configuration: Some(&after),
            ..Default::default()
        };
        let reference = |destination| {
            let prefix = if root_relative { "../" } else { "" };
            format!("link:{prefix}packages/{destination}")
        };
        let lock = |destination, pin| {
            let spec = format!("workspace:./packages/{destination}");
            parse(json!({
                "lockfileVersion":"9.0",
                "catalogs":{"default":{"dep":{"specifier":spec,"version":spec}}},
                "importers":{
                    ".":{},"packages/old":{},"packages/new":{},"app/packages/old":{},"app/packages/new":{},
                    "app":{"dependencies":{"dep":{"specifier":"catalog:","version":pin}}}
                }
            }))
        };
        let base = lock("old", reference("old"));
        let result = converge(&base, &lock("new", reference("new")), &[], options).unwrap();
        assert_eq!(
            result.project().unwrap()["importers"]["app"]["dependencies"]["dep"]["version"],
            reference("new")
        );
        assert!(matches!(
            converge(&base, &lock("new", reference("old")), &[], options),
            Err(LockfileError::ResolutionRequired { path, .. }) if path == ["importers", "app", "dependencies", "dep"]
        ));
    }
}

#[test]
fn ambiguous_catalog_consumers_follow_the_final_registry_identity_even_for_equal_headers() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};

    let spec = "npm:1";
    let config = WorkspaceConfig::from_pnpm(&json!({"catalog":{"leaf":spec}})).unwrap();
    let manifest = json!({"dependencies":{"leaf":"catalog:"}});
    let changes = [change("app", &manifest, &manifest)];
    let make = |alias: bool, version: &str| {
        let name = if alias { "1" } else { "leaf" };
        let reference = if alias {
            format!("{name}@{version}")
        } else {
            version.to_owned()
        };
        let source = lock(
            json!({"app":{"dependencies":{"leaf":{"specifier":"catalog:","version":reference}}}}),
            json!({format!("{name}@{version}"): {}}),
        );
        let mut doc = source.project().unwrap().clone();
        doc["catalogs"] = json!({"default":{"leaf":{"specifier":spec,"version":version}}});
        parse(doc)
    };
    for donor_alias in [false, true] {
        for source_version in ["1.1.0", "1.2.0"] {
            let base = make(!donor_alias, source_version);
            let installed = make(donor_alias, "1.2.0");
            for explicit_baseline in [false, true] {
                let result = converge(
                    &base,
                    &installed,
                    &changes,
                    ConvergeOptions {
                        baseline_configuration: explicit_baseline.then_some(&config),
                        configuration: Some(&config),
                        ..Default::default()
                    },
                )
                .unwrap();
                let doc = result.project().unwrap();
                let donor = installed.project().unwrap();
                assert_eq!(doc["importers"], donor["importers"]);
                assert_eq!(doc["catalogs"], donor["catalogs"]);
                assert_eq!(doc["snapshots"], donor["snapshots"]);
            }
        }
    }
}

#[test]
fn convergence_rejects_inconsistent_installed_catalog_identities() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};

    let config = WorkspaceConfig::from_pnpm(&json!({"catalog":{"leaf":"npm:1"}})).unwrap();
    let manifest = json!({"dependencies":{"leaf":"catalog:"}});
    let changes = [
        change("app", &manifest, &manifest),
        change("other", &manifest, &manifest),
    ];
    let make = |other: &str| {
        let source = lock(
            json!({
                "app":{"dependencies":{"leaf":{"specifier":"catalog:","version":"1.2.0"}}},
                "other":{"dependencies":{"leaf":{"specifier":"catalog:","version":other}}}
            }),
            json!({"leaf@1.2.0":{},"1@1.2.0":{}}),
        );
        let mut doc = source.project().unwrap().clone();
        doc["catalogs"] = json!({"default":{"leaf":{"specifier":"npm:1","version":"1.2.0"}}});
        parse(doc)
    };
    let baseline = make("1.2.0");
    let inconsistent = make("1@1.2.0");
    assert!(matches!(
        converge(&baseline, &inconsistent, &changes, ConvergeOptions {
            baseline_configuration: Some(&config),
            configuration: Some(&config),
            ..Default::default()
        }),
        Err(LockfileError::ResolutionRequired { path, .. }) if path == ["catalogs", "default", "leaf"]
    ));
}

#[test]
fn convergence_requires_a_declaration_for_an_installed_catalog_consumer() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};

    let before = WorkspaceConfig::from_pnpm(&json!({"catalog":{"leaf":"^1.0.0"}})).unwrap();
    let after = WorkspaceConfig::from_pnpm(&json!({})).unwrap();
    let manifest = json!({"dependencies":{"leaf":"catalog:"}});
    let changes = [change("app", &manifest, &manifest)];
    let source = lock(
        json!({"app":{"dependencies":{"leaf":{"specifier":"catalog:","version":"1.2.0"}}}}),
        json!({"leaf@1.2.0":{}}),
    );
    let mut doc = source.project().unwrap().clone();
    doc["catalogs"] = json!({"default":{"leaf":{"specifier":"^1.0.0","version":"1.2.0"}}});
    let baseline = parse(doc);
    assert!(matches!(
        converge(&baseline, &source, &changes, ConvergeOptions {
            baseline_configuration: Some(&before),
            configuration: Some(&after),
            ..Default::default()
        }),
        Err(LockfileError::ResolutionRequired { path, .. }) if path == ["catalogs", "default", "leaf"]
    ));
}

#[test]
fn a_catalog_provider_update_keeps_the_installed_reader_peer_context() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};
    const INTEGRITY: &str = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let config = |rollup: &str, vite: &str| {
        WorkspaceConfig::from_pnpm_version(
            &json!({"autoInstallPeers":false,"packages":["app","api"],"catalog":{
                "rollup":rollup,"vite":vite,"plugin":"1.0.0"
            }}),
            &"10.27.0".parse().unwrap(),
        )
        .unwrap()
    };
    let make = |rollup: &str, vite: &str| -> Value {
        let plugin = format!("1.0.0(rollup@{rollup})");
        let plugin_key = format!("plugin@{plugin}");
        json!({
            "lockfileVersion":"9.0",
            "settings":{"autoInstallPeers":false,"excludeLinksFromLockfile":false},
            "catalogs":{"default":{
                "rollup":{"specifier":rollup,"version":rollup},
                "vite":{"specifier":vite,"version":vite},
                "plugin":{"specifier":"1.0.0","version":"1.0.0"}
            }},
            "importers":{
                ".":{"dependencies":{}},
                "app":{"devDependencies":{
                    "vite":{"specifier":"catalog:","version":vite},
                    "plugin":{"specifier":"catalog:","version":plugin}
                }},
                "api":{"dependencies":{"rollup":{"specifier":"catalog:","version":rollup}}}
            },
            "packages":{
                format!("rollup@{rollup}"):{"resolution":{"integrity":INTEGRITY}},
                format!("vite@{vite}"):{"resolution":{"integrity":INTEGRITY}},
                "plugin@1.0.0":{
                    "resolution":{"integrity":INTEGRITY},
                    "peerDependencies":{"rollup":"^1"},
                    "peerDependenciesMeta":{"rollup":{"optional":true}}
                }
            },
            "snapshots":{
                format!("rollup@{rollup}"):{},
                format!("vite@{vite}"):{"dependencies":{"rollup":rollup}},
                plugin_key:{"optionalDependencies":{"rollup":rollup}}
            }
        })
    };
    let before = config("1.0.0", "1.0.0");
    let after = config("1.1.0", "1.1.0");
    let base = parse(make("1.0.0", "1.0.0"));
    let installed = parse(make("1.1.0", "1.1.0"));
    let root = json!({"name":"root","private":true});
    let app = json!({"name":"app","devDependencies":{"vite":"catalog:","plugin":"catalog:"}});
    let api = json!({"name":"api","dependencies":{"rollup":"catalog:"}});
    let changes = [
        change(".", &root, &root),
        change("app", &app, &app),
        change("api", &api, &api),
    ];
    let out = converge(
        &base,
        &installed,
        &changes,
        ConvergeOptions {
            baseline_configuration: Some(&before),
            configuration: Some(&after),
            ..Default::default()
        },
    )
    .unwrap();
    let doc = out.project().unwrap();
    assert_eq!(
        doc["importers"]["app"]["devDependencies"]["plugin"]["version"],
        "1.0.0(rollup@1.1.0)"
    );
    assert_eq!(
        doc["importers"]["api"]["dependencies"]["rollup"]["version"],
        "1.1.0"
    );
    assert!(doc["snapshots"].get("plugin@1.0.0(rollup@1.0.0)").is_none());
    out.validate_workspace(
        &std::collections::BTreeMap::from([
            (".".into(), root.clone()),
            ("app".into(), app.clone()),
            ("api".into(), api.clone()),
        ]),
        &Default::default(),
        &after,
        &Default::default(),
        Default::default(),
        |_| Ok(None),
    )
    .unwrap();
}
