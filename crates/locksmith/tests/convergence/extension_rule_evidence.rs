use super::{lock, parse};
use locksmith::{Lockfile, LockfileError, converge};
use serde_json::json;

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
    rule: Option<(&str, &str)>,
) -> (locksmith::WorkspaceConfig, Lockfile) {
    let overrides = rule.map(|(selector, value)| json!({selector:value}));
    configured_edge("dependencies", Some(range), pin, overrides, false)
}

fn configured_edge(
    group: &str,
    extension: Option<&str>,
    pin: &str,
    overrides: Option<serde_json::Value>,
    peer: bool,
) -> (locksmith::WorkspaceConfig, Lockfile) {
    use md5::{Digest, Md5};
    let mut snapshots = json!({"host@1.0.0":{group:{"extra":pin}}});
    if !pin.starts_with("link:") {
        let release = if pin.contains('@') {
            pin.to_owned()
        } else {
            format!("extra@{pin}")
        };
        snapshots[release] = json!({});
    }
    let graph = lock(
        json!({".":{"dependencies":{"host":{"specifier":"1","version":"1.0.0"}}},"local":{},"wrong":{}}),
        snapshots,
    );
    let mut doc = graph.project().unwrap().clone();
    let mut settings = json!({});
    if let Some(spec) = extension {
        let rules = json!({"host@1": {group:{"extra":spec}}});
        doc["packageExtensionsChecksum"] = format!("{:x}", Md5::digest(rules.to_string())).into();
        settings["packageExtensions"] = rules;
    }
    if let Some(overrides) = overrides {
        doc["overrides"] = overrides.clone();
        settings["overrides"] = overrides;
    }
    if peer {
        doc["packages"]["host@1.0.0"]["peerDependencies"] = json!({"extra":"*"});
    }
    doc["packages"]["host@1.0.0"]["resolution"]["integrity"] = HOST_INTEGRITY.into();
    (
        locksmith::WorkspaceConfig::from_pnpm(&settings).unwrap(),
        parse(doc),
    )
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
    let (before, base) = extension_edge("^1", "3.0.0", Some(("host>extra", "3.0.0")));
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
    use locksmith::{ConvergeOptions, RegistryRequest};
    let (before, base) = extension_edge("npm:real@^1", "other@3.0.0", None);
    let request = RegistryRequest::Manifest {
        name: "host".into(),
        version: "1.0.0".into(),
    };
    let evidence = host_declaration(json!({"extra":"npm:other@^3"}));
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

fn host_declaration(dependencies: serde_json::Value) -> locksmith::RegistryMetadata {
    let mut evidence = locksmith::RegistryMetadata::default();
    let manifest = json!({"name":"host","version":"1.0.0","dependencies":dependencies,
        "dist":{"integrity":HOST_INTEGRITY,"tarball":"https://example.org/host.tgz"}});
    let request = locksmith::RegistryRequest::Manifest {
        name: "host".into(),
        version: "1.0.0".into(),
    };
    evidence
        .insert(&request, manifest, "https://example.org/", false)
        .unwrap();
    evidence
}

#[test]
fn a_link_extension_respects_published_dependencies_and_explicit_overrides() {
    use locksmith::{ConvergeOptions, RegistryRequest};
    let manifest = RegistryRequest::Manifest {
        name: "host".into(),
        version: "1.0.0".into(),
    };
    for (old_pin, installed, explicit, declaration, expected) in [
        ("3.0.0", "3.0.0", None, None, Some("3.0.0")),
        (
            "3.0.0",
            "3.0.0",
            None,
            Some(json!({"extra":"^3"})),
            Some("3.0.0"),
        ),
        (
            "3.0.0",
            "3.1.0",
            None,
            Some(json!({"extra":"^3"})),
            Some("3.0.0"),
        ),
        ("3.0.0", "3.0.0", None, Some(json!({})), None),
        ("1.0.0", "1.0.0", None, None, None),
        (
            "link:local",
            "3.0.0",
            Some(("host>extra", "link:local")),
            Some(json!({"extra":"^3"})),
            None,
        ),
        ("3.0.0", "3.1.0", None, None, None),
        (
            "1.0.0",
            "link:local",
            None,
            Some(json!({})),
            Some("link:local"),
        ),
        ("1.0.0", "link:wrong", None, Some(json!({})), None),
        (
            "link:local",
            "3.0.0",
            Some(("host>extra@^3", "link:local")),
            Some(json!({"extra":"^3"})),
            None,
        ),
        (
            "3.0.0",
            "3.0.0",
            Some(("host>extra@^1", "link:local")),
            Some(json!({"extra":"^3"})),
            Some("3.0.0"),
        ),
    ] {
        let (before, base) = extension_edge("^1", old_pin, explicit);
        let (after, candidate) = extension_edge("link:local", installed, explicit);
        let evidence = declaration.map(host_declaration);
        let result = converge(
            &base,
            &candidate,
            &[],
            ConvergeOptions {
                baseline_configuration: Some(&before),
                configuration: Some(&after),
                registry: evidence.as_ref(),
                ..Default::default()
            },
        );
        let case = format!(
            "baseline {old_pin}, installed {installed}, override {explicit:?}, evidence {evidence:?}"
        );
        if let Some(expected) = expected {
            assert_eq!(
                result.unwrap().project().unwrap()["snapshots"]["host@1.0.0"]["dependencies"]["extra"],
                expected,
                "{case}"
            );
        } else if evidence.is_none() {
            assert!(
                matches!(result, Err(LockfileError::ResolutionRequired { request: Some(r), .. }) if *r == manifest),
                "{case}"
            );
        } else {
            assert!(
                matches!(
                    result,
                    Err(LockfileError::ResolutionRequired { request: None, .. })
                ),
                "{case}"
            );
        }
    }
}

#[test]
fn compatible_overlapping_link_overrides_require_the_declared_target() {
    use locksmith::ConvergeOptions;
    let (before, base) = configured_edge("dependencies", None, "1.0.0", None, false);
    let manifest = locksmith::RegistryRequest::Manifest {
        name: "host".into(),
        version: "1.0.0".into(),
    };
    for (qualified, declaration, pin, expected) in [
        ("link:local", None, "1.0.0", Some(false)),
        ("link:local", None, "link:wrong", Some(false)),
        ("link:local", None, "link:local", Some(true)),
        ("link:./local", None, "link:local", Some(true)),
        ("link:wrong", None, "link:local", None),
        ("link:wrong", Some("^2"), "link:wrong", Some(true)),
        ("link:wrong", Some("^2"), "link:local", Some(false)),
        ("link:wrong", Some("^1"), "link:local", Some(true)),
    ] {
        let rules =
            json!({"extra@^3":"link:wrong","host>extra":"link:local","host>extra@^2":qualified});
        let (after, candidate) =
            configured_edge("dependencies", Some("^1"), pin, Some(rules), false);
        let evidence = declaration.map(|s| host_declaration(json!({"extra": s})));
        let result = converge(
            &base,
            &candidate,
            &[],
            ConvergeOptions {
                baseline_configuration: Some(&before),
                configuration: Some(&after),
                registry: evidence.as_ref(),
                ..Default::default()
            },
        );
        match expected {
            Some(true) => assert_eq!(result.unwrap().project(), candidate.project()),
            Some(false) => assert!(
                matches!(
                    &result,
                    Err(LockfileError::ResolutionRequired { request: None, .. })
                ),
                "{result:?}"
            ),
            None => assert!(
                matches!(&result,Err(LockfileError::ResolutionRequired{request:Some(r),..}) if **r==manifest),
                "{result:?}"
            ),
        }
    }
}

#[test]
fn a_package_extension_validates_the_local_target_of_a_peer_it_supplies() {
    use locksmith::ConvergeOptions;
    for peer in [true, false] {
        let (before, base) = configured_edge(
            "optionalDependencies",
            Some("link:local"),
            "link:local",
            None,
            peer,
        );
        for (pin, published) in [
            ("link:wrong", None),
            ("link:wrong", Some("link:local")),
            ("link:wrong", Some("link:wrong")),
            ("link:local", None),
        ] {
            let (after, candidate) =
                configured_edge("dependencies", Some("link:local"), pin, None, peer);
            let evidence = published.map(|s| host_declaration(json!({"extra":s})));
            let result = converge(
                &base,
                &candidate,
                &[],
                ConvergeOptions {
                    baseline_configuration: Some(&before),
                    configuration: Some(&after),
                    registry: evidence.as_ref(),
                    ..Default::default()
                },
            );
            if peer && pin == "link:wrong" && published != Some(pin) {
                assert!(
                    matches!(&result, Err(LockfileError::ResolutionRequired { .. })),
                    "{result:?}"
                );
            } else {
                let expected = published.unwrap_or("link:local");
                assert_eq!(
                    result.unwrap().project().unwrap()["snapshots"]["host@1.0.0"]["dependencies"]["extra"],
                    expected
                );
            }
        }
    }
}

#[test]
fn an_unchanged_published_alias_tag_retains_its_recorded_release() {
    use locksmith::{ConvergeOptions, RegistryRequest};
    let tag = RegistryRequest::Version {
        name: "real".into(),
        selector: "latest".into(),
    };
    let evidence = host_declaration(json!({"extra":"npm:real@latest"}));
    for (override_before, pin, retained) in [
        (None, "real@3.0.0", true),
        (None, "real@3.1.0", false),
        (Some(("host>extra", "npm:real@^3")), "real@3.0.0", false),
        (None, "other@3.0.0", false),
    ] {
        let (before, base) = extension_edge("npm:real@^1", "real@3.0.0", override_before);
        let (after, candidate) = extension_edge("npm:real@^2", pin, None);
        let result = converge(
            &base,
            &candidate,
            &[],
            ConvergeOptions {
                baseline_configuration: Some(&before),
                configuration: Some(&after),
                registry: Some(&evidence),
                ..Default::default()
            },
        );
        if retained {
            assert_eq!(result.unwrap().project(), candidate.project());
        } else if pin.starts_with("real@") {
            assert!(
                matches!(result, Err(LockfileError::ResolutionRequired { request:Some(r), .. }) if *r == tag)
            );
        } else {
            assert!(matches!(
                result,
                Err(LockfileError::ResolutionRequired { request: None, .. })
            ));
        }
    }
}

fn converge_edge(
    (before, base): &(locksmith::WorkspaceConfig, Lockfile),
    (after, candidate): &(locksmith::WorkspaceConfig, Lockfile),
    registry: Option<&locksmith::RegistryMetadata>,
) -> Result<Lockfile, LockfileError> {
    converge(
        base,
        candidate,
        &[],
        locksmith::ConvergeOptions {
            baseline_configuration: Some(before),
            configuration: Some(after),
            registry,
            ..Default::default()
        },
    )
}

#[test]
fn equivalent_workspace_link_spellings_retain_the_same_optional_edge() {
    let empty = host_declaration(json!({}));
    for (old, spec, pin, equal) in [
        ("link:local", "link:./local", "link:local", true),
        ("link:local", "link:nested/../local", "link:local", true),
        ("link:", "link:.", "link:", true),
        ("link:wrong", "link:./local", "link:wrong", false),
        ("link:/local", "link:./local", "link:/local", false),
    ] {
        let before = configured_edge("optionalDependencies", Some(old), pin, None, false);
        let after = configured_edge("optionalDependencies", Some(spec), pin, None, false);
        for registry in [None, Some(&empty)] {
            let result = converge_edge(&before, &after, registry);
            if equal {
                assert_eq!(result.unwrap().project(), after.1.project());
            } else {
                assert!(matches!(
                    result,
                    Err(LockfileError::ResolutionRequired { .. })
                ));
            }
        }
    }
}

#[test]
fn removing_an_override_needs_evidence_for_its_stale_pin() {
    use locksmith::RegistryRequest;
    let host = RegistryRequest::Manifest {
        name: "host".into(),
        version: "1.0.0".into(),
    };
    for (selector, replacement, old_pin, new_spec, new_pin, publication, published_pin) in [
        (
            "host>extra",
            "link:wrong",
            "link:wrong",
            "link:local",
            "link:local",
            "^2",
            "2.0.0",
        ),
        (
            "host>extra@^2",
            "link:wrong",
            "link:wrong",
            "link:local",
            "link:local",
            "^2",
            "2.0.0",
        ),
        (
            "host>extra",
            "npm:real@latest",
            "real@3.0.0",
            "npm:real@^2",
            "real@2.0.0",
            "npm:real@^2",
            "real@2.0.0",
        ),
    ] {
        let before = configured_edge(
            "dependencies",
            None,
            old_pin,
            Some(json!({selector:replacement})),
            false,
        );
        let valid = extension_edge(new_spec, new_pin, None);
        assert_eq!(
            converge_edge(&before, &valid, None).unwrap().project(),
            valid.1.project()
        );
        let stale = extension_edge(new_spec, old_pin, None);
        let result = converge_edge(&before, &stale, None);
        assert!(
            matches!(&result,Err(LockfileError::ResolutionRequired{request:Some(r),..}) if **r == host),
            "{selector} {replacement}: {result:?}"
        );
        let published = host_declaration(json!({"extra":publication}));
        assert!(matches!(
            converge_edge(&before, &stale, Some(&published)),
            Err(LockfileError::ResolutionRequired { request: None, .. })
        ));
        let repaired = extension_edge(new_spec, published_pin, None);
        assert_eq!(
            converge_edge(&before, &repaired, Some(&published))
                .unwrap()
                .project(),
            repaired.1.project()
        );
    }
}

#[test]
fn an_unchanged_fixed_alias_override_witnesses_its_locked_tag() {
    use locksmith::{RegistryMetadata, RegistryRequest};
    let tag = RegistryRequest::Version {
        name: "real".into(),
        selector: "latest".into(),
    };
    let mut moved = RegistryMetadata::default();
    moved
        .insert(
            &tag,
            json!({"name":"real","version":"4.0.0","dist":{
        "integrity": HOST_INTEGRITY, "tarball":"https://example.org/real.tgz"}}),
            "https://example.org/",
            false,
        )
        .unwrap();
    for (old, installed, frozen) in [
        ("npm:real@latest", "real@3.0.0", true),
        ("npm:real@next", "real@3.0.0", false),
        ("npm:real@latest", "real@4.0.0", false),
    ] {
        let before = extension_edge("^1", "real@3.0.0", Some(("host>extra", old)));
        let after = extension_edge("^2", installed, Some(("host>extra", "npm:real@latest")));
        let result = converge_edge(&before, &after, None);
        if frozen {
            assert_eq!(result.unwrap().project(), after.1.project());
            assert_eq!(
                converge_edge(&before, &after, Some(&moved))
                    .unwrap()
                    .project(),
                after.1.project()
            );
        } else {
            assert!(
                matches!(result,Err(LockfileError::ResolutionRequired{request:Some(r),..}) if *r==tag)
            );
            let selected = converge_edge(&before, &after, Some(&moved));
            if installed == "real@4.0.0" {
                assert_eq!(selected.unwrap().project(), after.1.project());
            } else {
                assert!(matches!(
                    selected,
                    Err(LockfileError::ResolutionRequired { request: None, .. })
                ));
            }
        }
    }
}
