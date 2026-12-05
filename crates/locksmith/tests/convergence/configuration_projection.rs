use super::{change, lock, parse};
use locksmith::{Lockfile, LockfileError, converge};
use serde_json::json;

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
    assert_eq!(
        converge(
            &make(false),
            &make(true),
            &[change("app", &before, &after)],
            locksmith::ConvergeOptions::default()
        )
        .unwrap()
        .project(),
        make(true).project()
    );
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
fn an_override_can_switch_between_a_registry_snapshot_and_a_local_link() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};
    let before = WorkspaceConfig::default();
    let overrides = json!({"is-odd>is-number":"link:./local"});
    let after = WorkspaceConfig::from_pnpm(&json!({"overrides":overrides})).unwrap();
    let importers =
        json!({".":{"dependencies":{"is-odd":{"specifier":"3.0.1","version":"3.0.1"}}},"local":{}});
    let base = lock(
        importers.clone(),
        json!({
            "is-odd@3.0.1":{"dependencies":{"is-number":"6.0.0"}}, "is-number@6.0.0":{}
        }),
    );
    let make_link = |path: &str| {
        let link = lock(
            importers.clone(),
            json!({"is-odd@3.0.1":{"dependencies":{"is-number":path}}}),
        );
        let mut doc = link.project().unwrap().clone();
        doc["overrides"] = overrides.clone();
        parse(doc)
    };
    let installed = make_link("link:local");
    for (base, donor, from, to) in [
        (&base, &installed, &before, &after),
        (&installed, &base, &after, &before),
    ] {
        let out = converge(
            base,
            donor,
            &[],
            ConvergeOptions {
                baseline_configuration: Some(from),
                configuration: Some(to),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(out.project(), donor.project());
    }
    let options = ConvergeOptions {
        baseline_configuration: Some(&before),
        configuration: Some(&after),
        ..Default::default()
    };
    assert!(matches!(
        converge(&base, &make_link("link:wrong"), &[], options),
        Err(LockfileError::ResolutionRequired { .. })
    ));
}

const HOST_INTEGRITY: &str = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";

fn extension_edge(
    range: &str,
    pin: &str,
    before_override: Option<&str>,
) -> (locksmith::WorkspaceConfig, Lockfile) {
    use md5::{Digest, Md5};
    let rules = json!({"host@1":{"dependencies":{"extra":range}}});
    let mut settings = json!({"packageExtensions":rules});
    if let Some(value) = before_override {
        settings["overrides"] = json!({"host>extra":value});
    }
    let config = locksmith::WorkspaceConfig::from_pnpm(&settings).unwrap();
    let release = if pin.contains('@') {
        pin.to_owned()
    } else {
        format!("extra@{pin}")
    };
    let graph = lock(
        json!({".":{"dependencies":{"host":{"specifier":"1","version":"1.0.0"}}}}),
        json!({"host@1.0.0":{"dependencies":{"extra":pin}},release: {}}),
    );
    let mut doc = graph.project().unwrap().clone();
    if let Some(overrides) = settings.get("overrides") {
        doc["overrides"] = overrides.clone();
    }
    doc["packages"]["host@1.0.0"]["resolution"]["integrity"] = HOST_INTEGRITY.into();
    doc["packageExtensionsChecksum"] = format!("{:x}", Md5::digest(rules.to_string())).into();
    (config, parse(doc))
}

#[test]
fn an_existing_extension_edge_needs_publication_evidence_to_change_outside_its_range() {
    use locksmith::{ConvergeOptions, RegistryMetadata, RegistryRequest};
    let (before, base) = extension_edge("^1", "1.0.0", None);
    let (after, candidate) = extension_edge("^2", "3.0.0", None);
    let run = |candidate: &Lockfile, registry: Option<&RegistryMetadata>| {
        converge(
            &base,
            candidate,
            &[],
            ConvergeOptions {
                baseline_configuration: Some(&before),
                configuration: Some(&after),
                registry,
                ..Default::default()
            },
        )
    };
    let request = RegistryRequest::Manifest {
        name: "host".into(),
        version: "1.0.0".into(),
    };
    let (_, stale) = extension_edge("^2", "1.0.0", None);
    for lock in [&candidate, &stale] {
        assert!(
            matches!(run(lock, None), Err(LockfileError::ResolutionRequired{request: Some(actual),..}) if *actual == request)
        );
    }
    for (dependencies, expected) in [
        (json!({}), None),
        (json!({"extra":"^3"}), Some("3.0.0")),
        (json!({"extra":"*"}), Some("1.0.0")),
    ] {
        let mut registry = RegistryMetadata::default();
        let publication = json!({"name":"host","version":"1.0.0","dependencies":dependencies,
            "dist":{"integrity":HOST_INTEGRITY,"tarball":"https://example.org/host/-/host-1.0.0.tgz"}});
        registry
            .insert(&request, publication, "https://example.org/", false)
            .unwrap();
        let out = run(&candidate, Some(&registry));
        match expected {
            Some(pin) => assert_eq!(
                out.unwrap().project().unwrap()["snapshots"]["host@1.0.0"]["dependencies"]["extra"],
                pin
            ),
            None => assert!(matches!(
                out,
                Err(LockfileError::ResolutionRequired { request: None, .. })
            )),
        }
    }
}

#[test]
fn removing_an_override_checks_the_previous_effective_extension_range() {
    use locksmith::{ConvergeOptions, RegistryRequest};
    let (before, base) = extension_edge("^1", "3.0.0", Some("3.0.0"));
    for installed in ["2.0.0", "3.0.0"] {
        let (after, candidate) = extension_edge("^2", installed, None);
        let result = converge(
            &base,
            &candidate,
            &[],
            ConvergeOptions {
                baseline_configuration: Some(&before),
                configuration: Some(&after),
                ..Default::default()
            },
        );
        if installed == "3.0.0" {
            assert!(
                matches!(&result, Err(LockfileError::ResolutionRequired{request: Some(r),..})
                if **r == RegistryRequest::Manifest { name:"host".into(), version:"1.0.0".into() }),
                "{result:?}"
            );
        } else {
            assert_eq!(result.unwrap().project(), candidate.project());
        }
    }
}

#[test]
fn a_link_override_checks_the_target_of_a_peer_edge() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};
    let overrides = json!({"is-odd>is-number":"link:./local"});
    let before = WorkspaceConfig::default();
    let after = WorkspaceConfig::from_pnpm(&json!({"overrides":overrides})).unwrap();
    let make = |pin: &str, updated: bool| {
        let mut snapshots = json!({"is-odd@3.0.1":{"dependencies":{"is-number":pin}}});
        if !updated {
            snapshots["is-number@6.0.0"] = json!({});
        }
        let binding = lock(
            json!({".":{"dependencies":{"is-odd":{"specifier":"3.0.1","version":"3.0.1"}}},"local":{},"wrong":{}}),
            snapshots,
        );
        let mut doc = binding.project().unwrap().clone();
        doc["packages"]["is-odd@3.0.1"]["peerDependencies"] = json!({"is-number":"*"});
        if updated {
            doc["overrides"] = overrides.clone();
        }
        parse(doc)
    };
    let base = make("6.0.0", false);
    for target in ["link:local", "link:wrong"] {
        let installed = make(target, true);
        let result = converge(
            &base,
            &installed,
            &[],
            ConvergeOptions {
                baseline_configuration: Some(&before),
                configuration: Some(&after),
                ..Default::default()
            },
        );
        if target == "link:local" {
            assert!(result.is_ok(), "{result:?}");
        } else {
            assert!(
                matches!(result, Err(LockfileError::ResolutionRequired { .. })),
                "{result:?}"
            );
        }
    }
}

#[test]
fn a_published_alias_checks_its_target_and_selected_version() {
    use locksmith::{ConvergeOptions, RegistryMetadata, RegistryRequest};
    let (before, base) = extension_edge("npm:real@^1", "real@1.0.0", None);
    let host = RegistryRequest::Manifest {
        name: "host".into(),
        version: "1.0.0".into(),
    };
    let tag = RegistryRequest::Version {
        name: "real".into(),
        selector: "latest".into(),
    };
    let dist = json!({"integrity": HOST_INTEGRITY, "tarball": "https://example.org/pkg.tgz"});
    for (declaration, pin, selected, accepted) in [
        ("npm:real@latest", "real@3.0.0", None, false),
        ("npm:real@latest", "real@3.0.0", Some("3.0.0"), true),
        ("npm:real@latest", "real@3.0.0", Some("4.0.0"), false),
        ("npm:real@latest", "other@3.0.0", Some("3.0.0"), false),
        ("npm:real@^3", "real@3.0.0", None, true),
        ("npm:real@^3", "real@4.0.0", None, false),
    ] {
        let (after, candidate) = extension_edge("npm:real@^2", pin, None);
        let mut registry = RegistryMetadata::default();
        let publication = json!({"name":"host", "version":"1.0.0", "dist":dist,
            "dependencies":{"extra":declaration}});
        registry
            .insert(&host, publication, "https://example.org/", false)
            .unwrap();
        if let Some(version) = selected {
            let release = json!({"name":"real","version":version,"dist":dist});
            registry
                .insert(&tag, release, "https://example.org/", false)
                .unwrap();
        }
        let result = converge(
            &base,
            &candidate,
            &[],
            ConvergeOptions {
                baseline_configuration: Some(&before),
                configuration: Some(&after),
                registry: Some(&registry),
                ..Default::default()
            },
        );
        if accepted {
            assert_eq!(result.unwrap().project(), candidate.project());
        } else if declaration == "npm:real@latest" && selected.is_none() {
            assert!(
                matches!(result, Err(LockfileError::ResolutionRequired { request: Some(r), .. }) if *r == tag)
            );
        } else {
            assert!(matches!(
                result,
                Err(LockfileError::ResolutionRequired { request: None, .. })
            ));
        }
    }
}

#[test]
fn a_published_dependency_can_shadow_an_alias_tag_extension() {
    use locksmith::{ConvergeOptions, RegistryMetadata, RegistryRequest};
    let (before, base) = extension_edge("npm:real@^1", "other@3.0.0", None);
    let request = RegistryRequest::Manifest {
        name: "host".into(),
        version: "1.0.0".into(),
    };
    let mut evidence = RegistryMetadata::default();
    let published = json!({"name":"host","version":"1.0.0","dependencies":{"extra":"npm:other@^3"},
        "dist":{"integrity": HOST_INTEGRITY,"tarball":"https://example.org/host.tgz"}});
    evidence
        .insert(&request, published, "https://example.org/", false)
        .unwrap();
    for installed in ["other@3.1.0", "other@3.0.0"] {
        let (after, candidate) = extension_edge("npm:real@latest", installed, None);
        let run = |registry| {
            converge(
                &base,
                &candidate,
                &[],
                ConvergeOptions {
                    baseline_configuration: Some(&before),
                    configuration: Some(&after),
                    registry,
                    ..Default::default()
                },
            )
        };
        if installed == "other@3.0.0" {
            assert!(run(None).is_ok());
        } else {
            assert!(
                matches!(run(None), Err(LockfileError::ResolutionRequired {request:Some(r),..}) if *r==request)
            );
        }
        let result = run(Some(&evidence)).unwrap();
        assert_eq!(
            result.project().unwrap()["snapshots"]["host@1.0.0"]["dependencies"]["extra"],
            "other@3.0.0"
        );
    }
}
