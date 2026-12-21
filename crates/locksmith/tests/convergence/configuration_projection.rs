use super::{change, lock, parse};
use locksmith::{Lockfile, LockfileError, converge};
use serde_json::{Value, json};

#[test]
fn an_override_rebinds_nested_peer_instances_without_exposing_their_private_peers() {
    for old in ["1.0.0", "2.0.0"] {
        for new in ["1.0.0", "2.0.0"] {
            let bound_adapter = format!("1.0.0(host@{new})");
            for (roles, expected_consumer, expected_adapter) in [
                (
                    [true, true],
                    format!("1.0.0(adapter@{bound_adapter})"),
                    bound_adapter.as_str(),
                ),
                ([false, true], bound_adapter.clone(), bound_adapter.as_str()),
                ([true, false], "1.0.0(adapter@1.0.0)".into(), "1.0.0"),
                ([false, false], "1.0.0".into(), "1.0.0"),
            ] {
                let output = super::nested_peer_contract::project(roles, old, new).unwrap();
                let doc = output.project().unwrap();
                assert_eq!(
                    doc["importers"],
                    json!({
                        ".":{"dependencies":{"host":{"specifier":new,"version":new}}},
                        "app":{"dependencies":{
                            "consumer":{"specifier":"1.0.0","version":expected_consumer},
                            "adapter":{"specifier":"1.0.0","version":expected_adapter}
                        }}
                    })
                );
                let mut expected_body = json!({"dependencies":{"adapter":expected_adapter}});
                if roles == [false, true] {
                    expected_body["transitivePeerDependencies"] = json!(["host"]);
                }
                assert_eq!(
                    doc["snapshots"][format!("consumer@{expected_consumer}")],
                    expected_body
                );
                assert_eq!(
                    doc["snapshots"][format!("adapter@{expected_adapter}")],
                    json!({"dependencies":{"host":new}})
                );
                assert_eq!(doc["snapshots"][format!("host@{new}")], json!({}));
            }
        }
    }
}

#[test]
fn overrides_apply_before_manifest_comparison_including_removal_and_parent_rules() {
    let before = json!({"name":"app","version":"1.0.0","dependencies":{"foo":"^1","gone":"1.0.0"}});
    let after = json!({"name":"app","version":"1.0.0","dependencies":{"foo":"^1","gone":"1.0.0","bar":"1.0.0"}});
    let make = |added: bool| {
        let mut deps = json!({"foo":{"specifier":"3.0.0","version":"3.0.0"}});
        let mut snapshots = json!({"foo@3.0.0":{}});
        if added {
            deps["bar"] = json!({"specifier":"1.0.0","version":"1.0.0"});
            snapshots["bar@1.0.0"] = json!({});
        }
        let l = lock(json!({"app":{"dependencies":deps}}), snapshots);
        let mut p = l.project().unwrap().clone();
        p["overrides"] = json!({"foo":"2.0.0","app@^1>foo@^1":"3.0.0","gone":"-"});
        parse(p)
    };
    let base = make(false);
    let candidate = make(true);
    let configuration = locksmith::WorkspaceConfig::from_pnpm_context(
        &json!({"packageManager":"pnpm@9.15.9","overrides":base.project().unwrap()["overrides"]}),
        None,
        None,
    )
    .unwrap();
    for config in [None, Some(&configuration)] {
        assert_eq!(
            converge(
                &base,
                &candidate,
                &[change("app", &before, &after)],
                locksmith::ConvergeOptions {
                    baseline_configuration: config,
                    configuration: config,
                    ..Default::default()
                }
            )
            .unwrap()
            .project(),
            candidate.project()
        );
    }

    let invalid = |lock: &Lockfile| {
        let mut value = lock.project().unwrap().clone();
        value["overrides"]["app@^1>foo@^1"] = json!(3);
        parse(value)
    };
    let error = converge(
        &invalid(&base),
        &invalid(&candidate),
        &[change("app", &before, &after)],
        Default::default(),
    )
    .unwrap_err();
    assert!(matches!(error, LockfileError::InvalidDocument(reason)
        if reason.contains("app@^1>foo@^1") && reason.contains("string")));
}

#[test]
fn an_extension_preserves_siblings_and_stops_at_an_existing_peer_provider() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};
    use md5::{Digest, Md5};

    let spec = json!({"adapter@1.0.0":{"dependencies":{"renderer":"1.0.0"}}});
    // pnpm 9 writes the MD5 of the serialized extension rules.
    let checksum = format!("{:x}", Md5::digest(spec.to_string().as_bytes()));
    let before = WorkspaceConfig::default();
    let after = WorkspaceConfig::from_pnpm(&json!({"packageExtensions":spec})).unwrap();
    let options = ConvergeOptions {
        baseline_configuration: Some(&before),
        configuration: Some(&after),
        ..Default::default()
    };
    let make = |installed: bool| {
        let host = if installed {
            "1.0.0(theme@2.0.0)"
        } else {
            "1.0.0(theme@1.0.0)"
        };
        let theme = if installed { "2.0.0" } else { "1.0.0" };
        let adapter = if installed {
            "1.0.0(ui@1.0.0)"
        } else {
            "1.0.0"
        };
        let renderer = "1.0.0(ui@1.0.0)";
        let mut body = json!({"dependencies":{"theme":theme}});
        if installed {
            body["dependencies"]["renderer"] = renderer.into();
            body["transitivePeerDependencies"] = json!(["ui"]);
        }
        let lock = lock(
            json!({".":{"dependencies":{"host":{"specifier":"1.0.0","version":host}}}}),
            json!({
                format!("host@{host}"):{"dependencies":{"adapter":adapter,"renderer":renderer,"ui":"1.0.0","theme":theme}},
                format!("adapter@{adapter}"):body,
                format!("renderer@{renderer}"):{"dependencies":{"ui":"1.0.0"}},
                "ui@1.0.0":{},format!("theme@{theme}"): {}
            }),
        );
        let mut doc = lock.project().unwrap().clone();
        doc["packages"]["renderer@1.0.0"]["peerDependencies"] = json!({"ui":"1.0.0"});
        doc["packages"]["host@1.0.0"]["peerDependencies"] = json!({"theme":"*"});
        if installed {
            doc["packageExtensionsChecksum"] = checksum.clone().into();
        }
        parse(doc)
    };
    let base = make(false);
    let installed = make(true);
    let result = converge(&base, &installed, &[], options).unwrap();
    let doc = result.project().unwrap();
    assert_eq!(doc["importers"], base.project().unwrap()["importers"]);
    assert_eq!(doc["packages"], base.project().unwrap()["packages"]);
    assert_eq!(
        doc["snapshots"]["host@1.0.0(theme@1.0.0)"]["dependencies"],
        json!({"adapter":"1.0.0(ui@1.0.0)","renderer":"1.0.0(ui@1.0.0)","ui":"1.0.0","theme":"1.0.0"})
    );
    assert_eq!(
        doc["snapshots"]["adapter@1.0.0(ui@1.0.0)"]["dependencies"],
        json!({"theme":"1.0.0","renderer":"1.0.0(ui@1.0.0)"})
    );
    assert_eq!(
        doc["snapshots"].as_object().unwrap().len(),
        base.project().unwrap()["snapshots"]
            .as_object()
            .unwrap()
            .len()
    );

    let mut stale = base.project().unwrap().clone();
    assert!(converge(&base, &parse(stale.clone()), &[], options).is_err());
    stale["packageExtensionsChecksum"] = checksum.into();
    assert!(converge(&base, &parse(stale.clone()), &[], options).is_err());
    stale["snapshots"]["adapter@1.0.0"]["dependencies"]["renderer"] = "2.0.0".into();
    stale["snapshots"]["renderer@2.0.0"] = json!({});
    stale["packages"]["renderer@2.0.0"] = json!({"resolution":{"integrity":"sha512-test"}});
    assert!(converge(&base, &parse(stale), &[], options).is_err());
}

#[test]
fn editing_an_optional_extension_range_keeps_an_admissible_pin() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};
    use md5::{Digest, Md5};

    let make = |range: &str, pin: &str, catalog: &str| {
        let rules = json!({"host@1":{"optionalDependencies":{"extra":range}}});
        let checksum = format!("{:x}", Md5::digest(rules.to_string().as_bytes()));
        let config = WorkspaceConfig::from_pnpm(&json!({
            "packageExtensions":rules, "catalog":{"host":catalog}
        }))
        .unwrap();
        let mut doc = lock(
            json!({".":{"dependencies":{"host":{"specifier":"catalog:","version":"1.0.0"}}}}),
            json!({"host@1.0.0":{"optionalDependencies":{"extra":pin}}, format!("extra@{pin}"):{"optional":true}}),
        ).project().unwrap().clone();
        doc["packageExtensionsChecksum"] = checksum.into();
        (config, parse(doc))
    };
    let (before, base) = make("1.0.0", "1.0.0", "^1");
    let (after, installed) = make("^1", "1.1.0", "^1");
    let options = ConvergeOptions {
        baseline_configuration: Some(&before),
        configuration: Some(&after),
        ..Default::default()
    };
    let result = converge(&base, &installed, &[], options).unwrap();
    let doc = result.project().unwrap();
    assert_eq!(doc["snapshots"], base.project().unwrap()["snapshots"]);
    assert_eq!(doc["packages"], base.project().unwrap()["packages"]);
    assert_eq!(
        doc["packageExtensionsChecksum"],
        installed.project().unwrap()["packageExtensionsChecksum"]
    );
    assert!(doc.get("catalogs").is_none());

    let (before, base) = make("1.0.0", "1.0.0", "^2");
    let (after, installed) = make("^1", "1.1.0", "^2");
    let options = ConvergeOptions {
        baseline_configuration: Some(&before),
        configuration: Some(&after),
        ..Default::default()
    };
    assert!(converge(&base, &installed, &[], options).is_err());
}

#[test]
fn an_exact_override_restores_the_required_extension_in_each_consumers_peer_scope() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};
    use md5::{Digest, Md5};

    let extension = json!({"host@1.0.0":{"dependencies":{"addon":"1.0.0"}}});
    let overrides = json!({"addon":"2.0.0"});
    let before = WorkspaceConfig::from_pnpm(&json!({"overrides":overrides})).unwrap();
    let after =
        WorkspaceConfig::from_pnpm(&json!({"overrides":overrides, "packageExtensions":extension}))
            .unwrap();
    let options = ConvergeOptions {
        baseline_configuration: Some(&before),
        configuration: Some(&after),
        ..Default::default()
    };
    let make = |installed: bool, second_witness: bool| {
        let mut importers = json!({});
        let mut snapshots = json!({});
        for (i, ui) in [("a", "1.0.0"), ("b", "2.0.0")] {
            let host = format!("1.0.0(ui@{ui})");
            let addon = format!("2.0.0(ui@{ui})");
            importers[i] = json!({"dependencies":{"host":{"specifier":"1.0.0","version":host}}});
            let mut deps = json!({"ui":ui});
            if installed && i == "a" {
                deps["addon"] = "1.0.0".into();
                snapshots["addon@1.0.0"] = json!({});
            }
            snapshots[format!("host@{host}")] = json!({"dependencies":deps});
            snapshots[format!("ui@{ui}")] = json!({});
            if i == "a" || second_witness {
                importers[i]["dependencies"]["addon"] =
                    json!({"specifier":"2.0.0","version":addon});
                snapshots[format!("addon@{addon}")] = json!({"dependencies":{"ui":ui}});
            }
        }
        let mut doc = lock(importers, snapshots).project().unwrap().clone();
        doc["overrides"] = overrides.clone();
        for pkg in ["addon@2.0.0", "host@1.0.0"] {
            doc["packages"][pkg]["peerDependencies"] = json!({"ui":"*"});
        }
        if installed {
            doc["packageExtensionsChecksum"] =
                format!("{:x}", Md5::digest(extension.to_string())).into();
        }
        parse(doc)
    };
    let base = make(false, true);
    let installed = make(true, true);
    let result = converge(&base, &installed, &[], options).unwrap();
    result
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    for ui in ["1.0.0", "2.0.0"] {
        assert_eq!(
            result.project().unwrap()["snapshots"][format!("host@1.0.0(ui@{ui})")]["dependencies"],
            json!({"ui":ui,"addon":format!("2.0.0(ui@{ui})")})
        );
    }
    assert_eq!(
        converge(&base, &result, &[], options)
            .unwrap()
            .to_yaml(locksmith::FormatOptions::default())
            .unwrap(),
        result.to_yaml(locksmith::FormatOptions::default()).unwrap()
    );

    let global = |mut config: WorkspaceConfig| {
        config
            .resolution
            .parameters
            .insert("globalPnpmfile".into(), json!("policy.cjs"));
        config
    };
    let before_hook = global(before.clone());
    let after_hook = global(after.clone());
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let host_integrity = |lock: &Lockfile| {
        let mut doc = lock.project().unwrap().clone();
        doc["packages"]["host@1.0.0"]["resolution"]["integrity"] = json!(integrity);
        parse(doc)
    };
    let check = |registry: Option<&locksmith::RegistryMetadata>| {
        converge(
            &host_integrity(&base),
            &host_integrity(&installed),
            &[],
            ConvergeOptions {
                baseline_configuration: Some(&before_hook),
                configuration: Some(&after_hook),
                registry,
                ..Default::default()
            },
        )
    };
    assert!(check(None).is_err());
    for keeps_edge in [true, false] {
        let mut effective = locksmith::RegistryMetadata::for_pnpmfile();
        let mut raw = json!({"name":"host","version":"1.0.0","peerDependencies":{"ui":"*"},
            "dist":{"integrity":integrity,"tarball":"https://example.org/host/-/host-1.0.0.tgz"}});
        if keeps_edge {
            raw["dependencies"] = json!({"addon":"1.0.0"});
        }
        effective
            .insert(
                &locksmith::RegistryRequest::Manifest {
                    name: "host".into(),
                    version: "1.0.0".into(),
                },
                raw,
                "https://example.org/",
                false,
            )
            .unwrap();
        let got = check(Some(&effective));
        if keeps_edge {
            let out = got.unwrap();
            for ui in ["1.0.0", "2.0.0"] {
                assert_eq!(
                    out.project().unwrap()["snapshots"][format!("host@1.0.0(ui@{ui})")]["dependencies"]
                        ["addon"],
                    format!("2.0.0(ui@{ui})")
                );
            }
            after_hook
                .verify_converged_publications(
                    &out,
                    &host_integrity(&base),
                    &host_integrity(&installed),
                    Some(&effective),
                )
                .unwrap();
        } else {
            assert!(got.is_err());
        }
    }
    let base = make(false, false);
    let installed = make(true, false);
    installed
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    assert!(
        matches!(converge(&base,&installed,&[],options), Err(LockfileError::ResolutionRequired { path, .. }) if path.last().is_some_and(|n| n=="addon"))
    );
}

#[test]
fn an_unchanged_override_keeps_the_installed_correction_and_its_required_subtree() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};
    use md5::{Digest, Md5};

    let extension = json!({"host@1.0.0":{"dependencies":{"addon":"1.0.0"}}});
    let overrides = json!({"host>addon":"2.0.0"});
    let config =
        WorkspaceConfig::from_pnpm(&json!({"overrides":overrides,"packageExtensions":extension}))
            .unwrap();
    let options = ConvergeOptions {
        baseline_configuration: Some(&config),
        configuration: Some(&config),
        ..Default::default()
    };
    let make = |installed: bool| {
        let drift = if installed { "1.1.0" } else { "1.0.0" };
        let (addon, body) = if installed {
            ("2.0.0", json!({"dependencies":{"leaf":"3.0.0"}}))
        } else {
            ("1.0.0", json!({}))
        };
        let mut snaps = json!({"host@1.0.0":{"dependencies":{"addon":addon,"drift":drift}},
            format!("addon@{addon}"):body,format!("drift@{drift}"):{}});
        if installed {
            snaps["leaf@3.0.0"] = json!({});
        }
        let source = lock(
            json!({".":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"}}}}),
            snaps,
        );
        let mut doc = source.project().unwrap().clone();
        doc["overrides"] = overrides.clone();
        doc["packageExtensionsChecksum"] =
            format!("{:x}", Md5::digest(extension.to_string())).into();
        parse(doc)
    };
    let base = make(false);
    let installed = make(true);
    let result = converge(&base, &installed, &[], options).unwrap();
    assert_eq!(
        result.project().unwrap()["snapshots"],
        json!({
            "host@1.0.0":{"dependencies":{"addon":"2.0.0","drift":"1.0.0"}},
            "addon@2.0.0":{"dependencies":{"leaf":"3.0.0"}},
            "drift@1.0.0":{}, "leaf@3.0.0":{}
        })
    );
    result
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    assert_eq!(
        converge(&base, &result, &[], options)
            .unwrap()
            .to_yaml(locksmith::FormatOptions::default())
            .unwrap(),
        result.to_yaml(locksmith::FormatOptions::default()).unwrap()
    );
}

#[test]
fn the_runner_controls_override_ranges_on_the_parent_and_the_declared_child() {
    use locksmith::{ConvergeOptions, RegistryMetadata, RegistryRequest, WorkspaceConfig};

    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let mut registry = RegistryMetadata::default();
    registry
        .insert(
            &RegistryRequest::Manifest {
                name: "parent".into(),
                version: "1.0.0".into(),
            },
            json!({"name":"parent","version":"1.0.0","dependencies":{"child":"1.2.0"},
                "dist":{"integrity":integrity,"tarball":"https://example.org/parent.tgz"}}),
            "https://example.org/",
            false,
        )
        .unwrap();
    let make = |child: &str, overrides: &Value| {
        let mut doc = json!({
            "lockfileVersion":"9.0",
            "importers":{".":{"dependencies":{
                "parent":{"specifier":"1.0.0","version":"1.0.0"},
                "other":{"specifier":"1.0.0","version":"1.0.0"}}}},
            "packages":{"parent@1.0.0":{"resolution":{"integrity":integrity}},
                "other@1.0.0":{"resolution":{"integrity":integrity}},
                "child@1.2.0":{"resolution":{"integrity":integrity}},
                format!("child@{child}"):{"resolution":{"integrity":integrity}}},
            "snapshots":{"parent@1.0.0":{"dependencies":{"child":child}},
                "other@1.0.0":{"dependencies":{"child":"1.2.0"}},"child@1.2.0":{},format!("child@{child}"):{}}
        });
        if !overrides.is_null() {
            doc["overrides"] = overrides.clone();
        }
        parse(doc)
    };
    let base = make("1.2.0", &Value::Null);
    for (runner, pin) in [
        (Some("9.15.9"), "1.5.0"),
        (Some("10.34.9"), "1.5.0"),
        (Some("11.28.12"), "1.5.0"),
        (Some("12.21.0"), "1.2.0"),
        (None, "1.2.0"),
    ] {
        let root = runner.map(|v| json!({"packageManager":format!("pnpm@{v}")}));
        let config =
            |value| WorkspaceConfig::from_pnpm_context(&value, root.as_ref(), None).unwrap();
        let before = config(json!({}));
        for selector in ["parent@1>child@> =1.0.0", "parent@> =0.9.0>child"] {
            let overrides = json!({selector:"1.5.0"});
            let after = config(json!({"overrides":overrides}));
            let project = |candidate: &str, publications| {
                let installed = make(candidate, &overrides);
                converge(
                    &base,
                    &installed,
                    &[],
                    ConvergeOptions {
                        baseline_configuration: Some(&before),
                        configuration: Some(&after),
                        registry: publications,
                        ..Default::default()
                    },
                )
                .map(|result| {
                    let snapshots = &result.project().unwrap()["snapshots"];
                    assert_eq!(snapshots["other@1.0.0"]["dependencies"]["child"], "1.2.0");
                    snapshots["parent@1.0.0"]["dependencies"]["child"].clone()
                })
            };
            for publications in [None, Some(&registry)] {
                assert_eq!(
                    project(pin, publications)
                        .unwrap_or_else(|error| panic!("{runner:?} {selector}: {error}")),
                    pin,
                    "{runner:?} {selector}",
                );
            }
            let opposite = if pin == "1.2.0" { "1.5.0" } else { "1.2.0" };
            if let Ok(corrected) = project(opposite, Some(&registry)) {
                assert_eq!(
                    corrected, pin,
                    "{runner:?} {selector} kept the wrong installed witness"
                );
            }
        }
    }
}

#[test]
fn unchanged_installed_pins_under_competing_overrides_require_the_authored_declaration() {
    use locksmith::{ConvergeOptions, RegistryMetadata, RegistryRequest, WorkspaceConfig};
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let base = lock(
        json!({".":{"dependencies":{"parent":{"specifier":"1.0.0","version":"1.0.0"}}}}),
        json!({"parent@1.0.0":{"dependencies":{"child":"1.2.0"}},"child@1.2.0":{}}),
    );
    let mut before_doc = base.project().unwrap().clone();
    before_doc["packages"]["parent@1.0.0"]["resolution"]["integrity"] = integrity.into();
    let base = parse(before_doc);
    let overrides = json!({"parent>child":"1.2.0","parent>child@^2":"1.5.0"});
    let before = WorkspaceConfig::default();
    let after = WorkspaceConfig::from_pnpm(&json!({"overrides":overrides})).unwrap();
    let mut installed = base.project().unwrap().clone();
    installed["overrides"] = overrides;
    let installed = parse(installed);
    let request = RegistryRequest::Manifest {
        name: "parent".into(),
        version: "1.0.0".into(),
    };
    let run = |registry: Option<&RegistryMetadata>| {
        converge(
            &base,
            &installed,
            &[],
            ConvergeOptions {
                baseline_configuration: Some(&before),
                configuration: Some(&after),
                registry,
                ..Default::default()
            },
        )
    };
    assert!(matches!(run(None),
        Err(LockfileError::ResolutionRequired {request: Some(actual), ..})
        if *actual == request));
    let mut registry = RegistryMetadata::default();
    registry.insert(&request, json!({
        "name":"parent","version":"1.0.0","dependencies":{"child":"^1"},
        "dist":{"integrity":integrity,"tarball":"https://example.org/parent/-/parent-1.0.0.tgz"}
    }), "https://example.org/", false).unwrap();
    let result = run(Some(&registry)).unwrap();
    assert_eq!(result.project(), installed.project());
    result.validate(Default::default()).unwrap();
}

#[test]
fn a_qualified_override_can_retain_a_baseline_pin_using_the_hook_processed_declaration() {
    use locksmith::{ConvergeOptions, RegistryMetadata, RegistryRequest, WorkspaceConfig};
    let before = WorkspaceConfig::from_pnpm(&json!({"pnpmfileChecksum":"hook"})).unwrap();
    let overrides = json!({"parent>child@^1":"^1"});
    let after =
        WorkspaceConfig::from_pnpm(&json!({"pnpmfileChecksum":"hook","overrides":overrides}))
            .unwrap();
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let make = |child: &str, updated: bool| {
        let mut doc = json!({"lockfileVersion":"9.0","pnpmfileChecksum":"hook","importers":{".":{"dependencies":{"parent":{"specifier":"1","version":"1.0.0"}}}},
            "packages":{"parent@1.0.0":{"resolution":{"integrity":integrity}},format!("child@{child}"):{"resolution":{"integrity":integrity}}},
            "snapshots":{"parent@1.0.0":{"dependencies":{"child":child}},format!("child@{child}"): {}}});
        if updated {
            doc["overrides"] = overrides.clone();
        }
        parse(doc)
    };
    let base = make("1.0.0", false);
    let candidate = make("1.1.0", true);
    let req = RegistryRequest::Manifest {
        name: "parent".into(),
        version: "1.0.0".into(),
    };
    let mut effective = RegistryMetadata::for_pnpmfile();
    let run = |registry: &RegistryMetadata| {
        converge(
            &base,
            &candidate,
            &[],
            ConvergeOptions {
                baseline_configuration: Some(&before),
                configuration: Some(&after),
                registry: Some(registry),
                ..Default::default()
            },
        )
    };
    assert!(
        matches!(run(&effective), Err(LockfileError::ResolutionRequired{request:Some(r),..}) if *r==req)
    );
    let raw = json!({"name":"parent","version":"1.0.0","dependencies":{"child":"^1"},"dist":{"integrity":integrity,"tarball":"https://example.org/parent/-/parent-1.0.0.tgz"}});
    for (mut registry, pin) in [
        (RegistryMetadata::default(), "1.1.0"),
        (effective.clone(), "1.0.0"),
    ] {
        registry
            .insert(&req, raw.clone(), "https://example.org/", false)
            .unwrap();
        assert_eq!(
            run(&registry).unwrap().project().unwrap()["snapshots"]["parent@1.0.0"]["dependencies"]
                ["child"],
            pin
        );
    }
    effective.skip_manifest("parent", "1.0.0");
    assert_eq!(
        run(&effective).unwrap().project().unwrap()["snapshots"]["parent@1.0.0"]["dependencies"]["child"],
        "1.1.0"
    );
}
#[test]
fn a_relative_link_override_cannot_reach_the_workspace_from_an_external_project() {
    let mut data = lock(json!({"../external":{}}), json!({}))
        .project()
        .unwrap()
        .clone();
    data["overrides"] = json!({"foo":"link:internal"});
    let baseline = parse(data.clone());
    data["importers"]["../external"]["dependencies"] =
        json!({"foo":{"specifier":"link:internal","version":"link:internal"}});
    let donor = parse(data);
    let result = converge(
        &baseline,
        &donor,
        &[change(
            "../external",
            &json!({}),
            &json!({"dependencies":{"foo":"^1.0"}}),
        )],
        Default::default(),
    );
    assert!(
        matches!(result, Err(LockfileError::ResolutionRequired{path,..}) if path==["importers","../external","foo"])
    );
}

#[test]
fn a_recorded_catalog_override_can_supply_the_manifest_specifier() {
    let mut source = lock(json!({"app":{}}), json!({}))
        .project()
        .unwrap()
        .clone();
    source["overrides"] = json!({"foo":"catalog:"});
    source["catalogs"] = json!({"default":{"foo":{"specifier":"2.0.0","version":"2.0.0"}}});
    let baseline = parse(source.clone());
    source["importers"]["app"]["dependencies"] =
        json!({"foo":{"specifier":"2.0.0","version":"2.0.0"}});
    source["packages"]["foo@2.0.0"] = json!({"resolution":{}});
    source["snapshots"]["foo@2.0.0"] = json!({});
    let candidate = parse(source);
    let result = converge(
        &baseline,
        &candidate,
        &[change(
            "app",
            &json!({}),
            &json!({"dependencies":{"foo":"^1"}}),
        )],
        Default::default(),
    )
    .unwrap();
    assert_eq!(result.project(), candidate.project());
}

#[test]
fn changing_an_unrelated_override_keeps_a_range_compatible_baseline_pin() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};
    let base = lock(
        json!({"app":{"dependencies":{"foo":{"specifier":"^1","version":"1.1.0"}}}}),
        json!({"foo@1.1.0":{}}),
    );
    let mut installed = lock(
        json!({"app":{"dependencies":{"foo":{"specifier":"^1.1","version":"1.2.0"}}}}),
        json!({"foo@1.2.0":{}}),
    )
    .project()
    .unwrap()
    .clone();
    installed["overrides"] = json!({"unused":"2.0.0"});
    let candidate = parse(installed);
    let before = WorkspaceConfig::default();
    let after = WorkspaceConfig::from_pnpm(&json!({"overrides":{"unused":"2.0.0"}})).unwrap();
    let result = converge(
        &base,
        &candidate,
        &[change(
            "app",
            &json!({"dependencies":{"foo":"^1"}}),
            &json!({"dependencies":{"foo":"^1.1"}}),
        )],
        ConvergeOptions {
            baseline_configuration: Some(&before),
            configuration: Some(&after),
            ..Default::default()
        },
    )
    .unwrap();
    let output = result.project().unwrap();
    assert_eq!(
        output["importers"]["app"]["dependencies"]["foo"],
        json!({"specifier":"^1.1","version":"1.1.0"})
    );
    assert_eq!(output["overrides"], json!({"unused":"2.0.0"}));
    assert_eq!(output["snapshots"], base.project().unwrap()["snapshots"]);
}

#[test]
fn an_authored_range_change_shadowed_by_an_override_keeps_the_lock_unchanged() {
    let baseline = Lockfile::parse(
        "lockfileVersion: '9.0'\noverrides: {foo: 1.5.0}\nimporters:\n  .:\n    dependencies:\n      foo: {specifier: 1.5.0, version: 1.5.0}\npackages:\n  foo@1.5.0: {resolution: {}}\nsnapshots:\n  foo@1.5.0: {}\n",
    ).unwrap();
    let result = converge(
        &baseline,
        &baseline,
        &[change(
            ".",
            &json!({"dependencies":{"foo":"^1"}}),
            &json!({"dependencies":{"foo":"^2"}}),
        )],
        Default::default(),
    )
    .unwrap();
    assert_eq!(
        result.to_yaml(Default::default()).unwrap(),
        baseline.to_yaml(Default::default()).unwrap()
    );
}

#[test]
fn a_projected_extension_must_have_a_valid_package_record_even_with_independent_edits() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};
    use md5::{Digest, Md5};
    let extension = json!({"host@1":{"dependencies":{"child":"1.0.0"}}});
    let base = lock(
        json!({"app":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"}}}}),
        json!({"host@1.0.0":{}}),
    );
    let mut installed=lock(json!({"app":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"},"added":{"specifier":"1.0.0","version":"1.0.0"}}}}),
      json!({"host@1.0.0":{"dependencies":{"child":"1.0.0"}},"child@1.0.0":{},"added@1.0.0":{}})).project().unwrap().clone();
    installed["packageExtensionsChecksum"] =
        json!(format!("{:x}", Md5::digest(extension.to_string())));
    installed["packages"]["child@1.0.0"] = json!({});
    let before = WorkspaceConfig::default();
    let after = WorkspaceConfig::from_pnpm(&json!({"packageExtensions":extension})).unwrap();
    let result = converge(
        &base,
        &parse(installed),
        &[change(
            "app",
            &json!({"dependencies":{"host":"1.0.0"}}),
            &json!({"dependencies":{"host":"1.0.0","added":"1.0.0"}}),
        )],
        ConvergeOptions {
            baseline_configuration: Some(&before),
            configuration: Some(&after),
            ..Default::default()
        },
    );
    assert!(
        matches!(&result,Err(LockfileError::InvalidGraph(issues)) if issues.iter().any(|issue| issue.path == ["packages","child@1.0.0","resolution"])),
        "{result:?}"
    );
}

#[test]
fn a_projected_runner_keeps_its_native_compiler_only_in_the_matching_importer_scope() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};

    // Removing the loader override introduces a forwarded compiler peer.
    // The native loader requires compiler 2 although its workspace root installs 1.
    let source = |upgraded: bool, project_compiler: &str| {
        let (runner, loader) = if upgraded {
            ("1.0.0(compiler@2.0.0)", "2.0.0(compiler@2.0.0)")
        } else {
            ("1.0.0", "1.0.0")
        };
        let mut snapshots = json!({
            format!("runner@{runner}"): {"dependencies": {"loader": loader}},
            format!("loader@{loader}"): {"dependencies": {"compiler": "2.0.0"}},
            format!("compiler@{project_compiler}"): {}, "compiler@2.0.0": {}
        });
        if upgraded {
            snapshots[format!("runner@{runner}")]["transitivePeerDependencies"] =
                json!(["compiler"]);
        }
        let input = lock(
            json!({
                ".": {"dependencies": {"compiler": {"specifier":">=1 <3","version":project_compiler}}},
                "app": {"dependencies": {"runner": {"specifier":"1.0.0","version":runner}}},
                "tools": {"dependencies": {
                    "loader": {"specifier":"*","version":loader},
                    "compiler": {"specifier":"2.0.0","version":"2.0.0"}
                }}
            }),
            snapshots,
        );
        let mut doc = input.project().unwrap().clone();
        let rules = if upgraded {
            json!({})
        } else {
            json!({"loader@^1":"^1"})
        };
        if upgraded {
            doc["packages"]["loader@2.0.0"]["peerDependencies"] = json!({"compiler":"^2"});
            doc["packages"]["loader@2.0.0"]["peerDependenciesMeta"] =
                json!({"compiler":{"optional":true}});
            doc["snapshots"][format!("loader@{loader}")] =
                json!({"optionalDependencies":{"compiler":"2.0.0"}});
        } else {
            doc["overrides"] = rules.clone();
        }
        let config = WorkspaceConfig::from_pnpm(&json!({"overrides":rules})).unwrap();
        (parse(doc), config)
    };
    for (baseline_compiler, expected) in [("1.0.0", "2.0.0"), ("2.1.0", "2.1.0")] {
        let (base, before) = source(false, baseline_compiler);
        let (native, after) = source(true, "1.0.0");
        let options = ConvergeOptions {
            baseline_configuration: Some(&before),
            configuration: Some(&after),
            ..Default::default()
        };
        let result = converge(&base, &native, &[], options).unwrap();
        let doc = result.project().unwrap();
        assert_eq!(
            doc["importers"]["."]["dependencies"]["compiler"]["version"],
            baseline_compiler
        );
        assert_eq!(
            doc["importers"]["app"]["dependencies"]["runner"]["version"],
            format!("1.0.0(compiler@{expected})")
        );
        assert_eq!(
            doc["snapshots"][format!("loader@2.0.0(compiler@{expected})")]["optionalDependencies"]
                ["compiler"],
            expected
        );
        assert_eq!(
            converge(&base, &result, &[], options).unwrap().project(),
            result.project()
        );
    }
}
