use super::{change, lock, parse};
use locksmith::{Lockfile, LockfileError, converge};
use serde_json::json;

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
