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
    use md5::{Digest, Md5};
    let rules = json!({"host@1":{"dependencies":{"extra":range}}});
    let mut settings = json!({"packageExtensions":rules});
    if let Some((selector, value)) = rule {
        settings["overrides"] = json!({selector:value});
    }
    let config = locksmith::WorkspaceConfig::from_pnpm(&settings).unwrap();
    let mut snapshots = json!({"host@1.0.0":{"dependencies":{"extra":pin}}});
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
