use super::{lock, parse};
use locksmith::{Lockfile, LockfileError, RegistryMetadata, RegistryRequest, converge};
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

#[derive(Debug)]
enum EdgeOutcome {
    Installed,
    Pin(&'static str),
    Request(RegistryRequest),
    Reject,
}

impl EdgeOutcome {
    #[track_caller]
    fn check(self, case: &str, result: Result<Lockfile, LockfileError>, installed: &Lockfile) {
        match (self, result) {
            (Self::Installed, Ok(output)) => {
                assert_eq!(output.project(), installed.project(), "{case}");
            }
            (Self::Pin(pin), Ok(output)) => {
                assert_eq!(
                    output.project().unwrap()["snapshots"]["host@1.0.0"]["dependencies"]["extra"],
                    pin,
                    "{case}"
                );
            }
            (
                Self::Request(expected),
                Err(LockfileError::ResolutionRequired {
                    request: Some(actual),
                    ..
                }),
            ) => {
                assert_eq!(*actual, expected, "{case}");
            }
            (Self::Reject, Err(LockfileError::ResolutionRequired { request: None, .. })) => {}
            (expected, actual) => panic!("{case}: expected {expected:?}, got {actual:?}"),
        }
    }
}

fn host_manifest() -> RegistryRequest {
    RegistryRequest::Manifest {
        name: "host".into(),
        version: "1.0.0".into(),
    }
}

#[derive(Clone, Copy, Debug)]
enum Publication {
    Unknown,
    OmitsExtra,
    Declares(&'static str),
}

impl Publication {
    fn evidence(self) -> Option<RegistryMetadata> {
        match self {
            Self::Unknown => None,
            Self::OmitsExtra => Some(host_declaration(json!({}))),
            Self::Declares(spec) => Some(host_declaration(json!({"extra":spec}))),
        }
    }
}

#[test]
fn an_existing_extension_edge_needs_publication_evidence_to_change_outside_its_range() {
    use EdgeOutcome::{Pin, Reject, Request};
    use Publication::{Declares, OmitsExtra, Unknown};

    let before = extension_edge("^1", "1.0.0", None);
    for (installed, publication, expected) in [
        ("3.0.0", Unknown, Request(host_manifest())),
        ("1.0.0", Unknown, Request(host_manifest())),
        ("3.0.0", OmitsExtra, Reject),
        ("3.0.0", Declares("^3"), Pin("3.0.0")),
        ("3.0.0", Declares("*"), Pin("1.0.0")),
    ] {
        let after = extension_edge("^2", installed, None);
        let result = converge_edge(&before, &after, publication.evidence().as_ref());
        expected.check(
            &format!("installed {installed}, publication {publication:?}"),
            result,
            &after.1,
        );
    }
}

#[test]
fn removing_an_override_checks_the_previous_effective_extension_range() {
    use EdgeOutcome::{Installed, Request};
    let before = extension_edge("^1", "3.0.0", Some(("host>extra", "3.0.0")));
    for (pin, expected) in [("2.0.0", Installed), ("3.0.0", Request(host_manifest()))] {
        let after = extension_edge("^2", pin, None);
        expected.check(pin, converge_edge(&before, &after, None), &after.1);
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
    for (target, expected) in [
        ("link:local", EdgeOutcome::Installed),
        ("link:wrong", EdgeOutcome::Reject),
    ] {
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
        expected.check(target, result, &installed);
    }
}

#[test]
fn a_published_alias_checks_its_target_and_selected_version() {
    use EdgeOutcome::{Installed, Reject, Request};

    let before = extension_edge("npm:real@^1", "real@1.0.0", None);
    let tag = RegistryRequest::Version {
        name: "real".into(),
        selector: "latest".into(),
    };
    for (declaration, pin, selected, expected) in [
        ("npm:real@latest", "real@3.0.0", None, Request(tag.clone())),
        ("npm:real@latest", "real@3.0.0", Some("3.0.0"), Installed),
        ("npm:real@latest", "real@3.0.0", Some("4.0.0"), Reject),
        ("npm:real@latest", "other@3.0.0", Some("3.0.0"), Reject),
        ("npm:real@^3", "real@3.0.0", None, Installed),
        ("npm:real@^3", "real@4.0.0", None, Reject),
    ] {
        let after = extension_edge("npm:real@^2", pin, None);
        let mut registry = host_declaration(json!({"extra":declaration}));
        if let Some(version) = selected {
            let release = json!({"name":"real","version":version,
                "dist":{"integrity": HOST_INTEGRITY, "tarball": "https://example.org/pkg.tgz"}});
            registry
                .insert(&tag, release, "https://example.org/", false)
                .unwrap();
        }
        let result = converge_edge(&before, &after, Some(&registry));
        expected.check(
            &format!("declaration {declaration}, installed {pin}, tag selection {selected:?}"),
            result,
            &after.1,
        );
    }
}

#[test]
fn a_published_dependency_can_shadow_an_alias_tag_extension() {
    use EdgeOutcome::{Pin, Request};
    let before = extension_edge("npm:real@^1", "other@3.0.0", None);
    let evidence = host_declaration(json!({"extra":"npm:other@^3"}));
    for (installed, without_manifest) in [
        ("other@3.0.0", Pin("other@3.0.0")),
        ("other@3.1.0", Request(host_manifest())),
    ] {
        let after = extension_edge("npm:real@latest", installed, None);
        without_manifest.check(installed, converge_edge(&before, &after, None), &after.1);
        Pin("other@3.0.0").check(
            installed,
            converge_edge(&before, &after, Some(&evidence)),
            &after.1,
        );
    }
}

fn host_declaration(dependencies: serde_json::Value) -> RegistryMetadata {
    host_publication(dependencies, HOST_INTEGRITY)
}

fn host_publication(dependencies: serde_json::Value, integrity: &str) -> RegistryMetadata {
    let mut evidence = RegistryMetadata::default();
    let manifest = json!({"name":"host","version":"1.0.0","dependencies":dependencies,
        "dist":{"integrity":integrity,"tarball":"https://example.org/host.tgz"}});
    evidence
        .insert(&host_manifest(), manifest, "https://example.org/", false)
        .unwrap();
    evidence
}

#[test]
fn only_the_locked_release_can_supply_a_shadowing_declaration() {
    let before = extension_edge("^1", "1.0.0", None);
    let after = extension_edge("^2", "3.0.0", None);
    let different_integrity = "sha256-LXEWQrcmsEQBYnyp+6wy9chTD7GQPMTbAiWHF5IaSIE=";
    for (integrity, expected) in [
        (HOST_INTEGRITY, EdgeOutcome::Pin("3.0.0")),
        (different_integrity, EdgeOutcome::Reject),
    ] {
        let publication = host_publication(json!({"extra":"^3"}), integrity);
        expected.check(
            integrity,
            converge_edge(&before, &after, Some(&publication)),
            &after.1,
        );
    }
}

#[test]
fn a_link_extension_respects_published_dependencies_and_explicit_overrides() {
    use EdgeOutcome::{Pin, Reject, Request};
    use Publication::{Declares, OmitsExtra, Unknown};

    let local = "link:local";
    let fixed = Some(("host>extra", local));
    let applies = Some(("host>extra@^3", local));
    let unrelated = Some(("host>extra@^1", local));
    let published = Declares("^3");
    for (old_pin, installed, rule, publication, expected) in [
        ("3.0.0", "3.0.0", None, Unknown, Pin("3.0.0")),
        ("1.0.0", "1.0.0", None, Unknown, Request(host_manifest())),
        ("3.0.0", "3.1.0", None, Unknown, Request(host_manifest())),
        ("3.0.0", "3.0.0", None, published, Pin("3.0.0")),
        ("3.0.0", "3.1.0", None, published, Pin("3.0.0")),
        ("3.0.0", "3.0.0", None, OmitsExtra, Reject),
        ("1.0.0", local, None, OmitsExtra, Pin(local)),
        ("1.0.0", "link:wrong", None, OmitsExtra, Reject),
        (local, "3.0.0", fixed, published, Reject),
        (local, local, fixed, published, Pin(local)),
        (local, "3.0.0", applies, published, Reject),
        (local, local, applies, published, Pin(local)),
        ("3.0.0", "3.0.0", unrelated, published, Pin("3.0.0")),
    ] {
        let before = extension_edge("^1", old_pin, rule);
        let after = extension_edge(local, installed, rule);
        let result = converge_edge(&before, &after, publication.evidence().as_ref());
        let case = format!(
            "baseline {old_pin}, installed {installed}, override {rule:?}, publication {publication:?}"
        );
        expected.check(&case, result, &after.1);
    }
}

#[test]
fn compatible_overlapping_link_overrides_require_the_declared_target() {
    use EdgeOutcome::{Installed, Reject, Request};
    use Publication::{Declares, Unknown};

    let before = configured_edge("dependencies", None, "1.0.0", None, false);
    let local = "link:local";
    let wrong = "link:wrong";
    for (qualified_target, publication, pin, expected) in [
        (local, Unknown, "1.0.0", Reject),
        (local, Unknown, wrong, Reject),
        (local, Unknown, local, Installed),
        ("link:./local", Unknown, local, Installed),
        (wrong, Unknown, local, Request(host_manifest())),
        (wrong, Declares("^2"), wrong, Installed),
        (wrong, Declares("^2"), local, Reject),
        (wrong, Declares("^1"), local, Installed),
    ] {
        let rules = json!({"extra@^3":wrong,"host>extra":local,"host>extra@^2":qualified_target});
        let after = configured_edge("dependencies", Some("^1"), pin, Some(rules), false);
        let result = converge_edge(&before, &after, publication.evidence().as_ref());
        let case = format!(
            "qualified override {qualified_target}, publication {publication:?}, installed {pin}"
        );
        expected.check(&case, result, &after.1);
    }
}

#[test]
fn a_package_extension_validates_the_local_target_of_a_peer_it_supplies() {
    use EdgeOutcome::{Pin, Reject, Request};
    use Publication::{Declares, Unknown};

    let local = "link:local";
    let wrong = "link:wrong";
    for (installed, publication, ordinary_edge, peer_edge) in [
        (wrong, Unknown, Pin(local), Request(host_manifest())),
        (wrong, Declares(local), Pin(local), Reject),
        (wrong, Declares(wrong), Pin(wrong), Pin(wrong)),
        (local, Unknown, Pin(local), Pin(local)),
    ] {
        for (peer, expected) in [(false, ordinary_edge), (true, peer_edge)] {
            let before = configured_edge("optionalDependencies", Some(local), local, None, peer);
            let after = configured_edge("dependencies", Some(local), installed, None, peer);
            let result = converge_edge(&before, &after, publication.evidence().as_ref());
            let case = format!("peer {peer}, installed {installed}, publication {publication:?}");
            expected.check(&case, result, &after.1);
        }
    }
}

#[test]
fn an_unchanged_published_alias_tag_retains_its_recorded_release() {
    use EdgeOutcome::{Installed, Reject, Request};

    let tag = RegistryRequest::Version {
        name: "real".into(),
        selector: "latest".into(),
    };
    let evidence = host_declaration(json!({"extra":"npm:real@latest"}));
    for (override_before, pin, expected) in [
        (None, "real@3.0.0", Installed),
        (None, "real@3.1.0", Request(tag.clone())),
        (
            Some(("host>extra", "npm:real@^3")),
            "real@3.0.0",
            Request(tag),
        ),
        (None, "other@3.0.0", Reject),
    ] {
        let before = extension_edge("npm:real@^1", "real@3.0.0", override_before);
        let after = extension_edge("npm:real@^2", pin, None);
        let result = converge_edge(&before, &after, Some(&evidence));
        expected.check(
            &format!("previous override {override_before:?}, installed {pin}"),
            result,
            &after.1,
        );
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
    use EdgeOutcome::{Installed, Reject, Request};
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
    for (old, installed, without_tag, with_moved_tag) in [
        ("npm:real@latest", "real@3.0.0", Installed, Installed),
        ("npm:real@next", "real@3.0.0", Request(tag.clone()), Reject),
        ("npm:real@latest", "real@4.0.0", Request(tag), Installed),
    ] {
        let before = extension_edge("^1", "real@3.0.0", Some(("host>extra", old)));
        let after = extension_edge("^2", installed, Some(("host>extra", "npm:real@latest")));
        let case = format!("previous override {old}, installed {installed}");
        without_tag.check(
            &format!("{case}, no tag selection"),
            converge_edge(&before, &after, None),
            &after.1,
        );
        with_moved_tag.check(
            &format!("{case}, tag now selects 4.0.0"),
            converge_edge(&before, &after, Some(&moved)),
            &after.1,
        );
    }
}

#[test]
fn equal_conditional_override_pins_are_independent_of_unrelated_registry_evidence() {
    // The authored range ^1 matches neither rule. Both installed graphs
    // witness the same pin, regardless of unrelated registry publications.
    let before = configured_edge(
        "dependencies",
        None,
        "1.0.0",
        Some(json!({"host>extra@^2":"2.0.0"})),
        false,
    );
    let after = configured_edge(
        "dependencies",
        None,
        "1.0.0",
        Some(json!({"host>extra@^2":"2.1.0"})),
        false,
    );
    let mut partial = RegistryMetadata::default();
    partial.insert(
        &RegistryRequest::Manifest {name:"unrelated".into(),version:"1.0.0".into()},
        json!({"name":"unrelated","version":"1.0.0","dist":{"integrity":HOST_INTEGRITY,"tarball":"https://example.org/unrelated.tgz"}}),
        "https://example.org/", false,
    ).unwrap();
    let mut unavailable = partial.clone();
    unavailable.skip_manifest("host", "1.0.0");
    let matching = host_declaration(json!({"extra":"^1"}));
    for registry in [None, Some(&partial), Some(&unavailable), Some(&matching)] {
        EdgeOutcome::Installed.check(
            "equal noncompeting pins",
            converge_edge(&before, &after, registry),
            &after.1,
        );
    }
    // Actual evidence must still be checked; equal pins alone cannot replace
    // the known declaration when the rule requires a different release.
    let contradictory = host_declaration(json!({"extra":"^2"}));
    EdgeOutcome::Reject.check(
        "contradictory publication",
        converge_edge(&before, &after, Some(&contradictory)),
        &after.1,
    );
    // The installed pin changed, so missing publication remains a request
    // rather than silently retaining or accepting it.
    let changed = configured_edge(
        "dependencies",
        None,
        "1.1.0",
        Some(json!({"host>extra@^2":"2.1.0"})),
        false,
    );
    EdgeOutcome::Request(host_manifest()).check(
        "changed conditional pin",
        converge_edge(&before, &changed, Some(&partial)),
        &changed.1,
    );
    let competing = configured_edge(
        "dependencies",
        None,
        "1.0.0",
        Some(json!({"host>extra":"1.0.0","host>extra@^2":"2.1.0"})),
        false,
    );
    for registry in [None, Some(&partial)] {
        EdgeOutcome::Request(host_manifest()).check(
            "competing rules",
            converge_edge(&before, &competing, registry),
            &competing.1,
        );
    }
    EdgeOutcome::Installed.check(
        "competing rules with verified declaration",
        converge_edge(&before, &competing, Some(&matching)),
        &competing.1,
    );
    EdgeOutcome::Reject.check(
        "competing rules with contradictory declaration",
        converge_edge(&before, &competing, Some(&contradictory)),
        &competing.1,
    );
}

#[test]
fn competing_overrides_verify_the_published_role_without_trusting_the_installed_group() {
    let before = configured_edge("dependencies", None, "1.0.0", None, false);
    let rules = json!({"host>extra":"1.0.0","host>extra@^2":"2.0.0"});
    for extension in [None, Some("^1")] {
        for (authored_group, selector) in [
            ("dependencies", "^1"),
            ("dependencies", "^2"),
            ("optionalDependencies", "^1"),
        ] {
            let mut publication = RegistryMetadata::default();
            publication
                .insert(
                    &host_manifest(),
                    json!({"name":"host","version":"1.0.0",(authored_group):{"extra":selector},
                        "dist":{"integrity":HOST_INTEGRITY,"tarball":"https://example.org/host.tgz"}}),
                    "https://example.org/",
                    false,
                )
                .unwrap();
            for candidate_group in ["dependencies", "optionalDependencies"] {
                // The extension, when present, is a dependency declaration.
                // A changed installed group cannot decide which published
                // selector actually received the competing override.
                let (cfg, candidate) = configured_edge(
                    "dependencies",
                    extension,
                    "1.0.0",
                    Some(rules.clone()),
                    false,
                );
                let mut doc = candidate.project().unwrap().clone();
                doc["snapshots"]["host@1.0.0"] = json!({(candidate_group):{"extra":"1.0.0"}});
                if candidate_group == "optionalDependencies" {
                    doc["snapshots"]["extra@1.0.0"]["optional"] = json!(true);
                }
                let candidate = (cfg, parse(doc));
                let expected = if authored_group == candidate_group && selector == "^1" {
                    EdgeOutcome::Installed
                } else {
                    EdgeOutcome::Reject
                };
                expected.check(
                    &format!("{extension:?}, {authored_group}, {selector}, {candidate_group}"),
                    converge_edge(&before, &candidate, Some(&publication)),
                    &candidate.1,
                );
            }
        }
    }
    // The same publication is insufficient after a patch: the patch may
    // have changed the package's authored selector. An unchanged recorded
    // hash does not establish which competing final rule is applicable.
    let patch = |(mut config, lock): (locksmith::WorkspaceConfig, Lockfile)| {
        let mut doc = lock.project().unwrap().clone();
        let snapshot = doc["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove("host@1.0.0")
            .unwrap();
        doc["snapshots"]["host@1.0.0(patch_hash=abc)"] = snapshot;
        doc["importers"]["."]["dependencies"]["host"]["version"] = "1.0.0(patch_hash=abc)".into();
        doc["patchedDependencies"] = json!({"host@1.0.0":{"hash":"abc","path":"host.patch"}});
        config.patches = Some(std::collections::BTreeMap::from([(
            "host@1.0.0".into(),
            "host.patch".into(),
        )]));
        (config, parse(doc))
    };
    let patched_before = patch(before);
    let patched_candidate = patch(configured_edge(
        "dependencies",
        Some("^1"),
        "1.0.0",
        Some(rules),
        false,
    ));
    let raw = host_declaration(json!({"extra":"^1"}));
    let error = converge_edge(&patched_before, &patched_candidate, Some(&raw)).unwrap_err();
    assert!(
        matches!(&error,
            LockfileError::ResolutionRequired { request: None, path, message }
            if path == &["snapshots","host@1.0.0(patch_hash=abc)","extra"]
                && message == "package declaration is needed to verify a pin outside the extension constraint"
        ),
        "{error}"
    );
    // A group-qualified change takes the direct publication-role path,
    // rather than the competing extension verification path above. Both
    // require the actual instance's declaration, never the unpatched one.
    let runner: node_semver::Version = "12.25.1".parse().unwrap();
    let mut group_base = patched_before.clone();
    group_base.0.pnpm_version = Some(runner.clone());
    for selector in ["host>extra:optional", "host>extra:prod"] {
        let mut group_candidate = patch(configured_edge(
            "dependencies",
            None,
            "1.0.0",
            Some(json!({selector:"2.0.0"})),
            false,
        ));
        group_candidate.0.pnpm_version = Some(runner.clone());
        assert!(
            matches!(converge_edge(&group_base,&group_candidate,Some(&raw)),
            Err(LockfileError::ResolutionRequired { request:None,path,.. }) if path == ["snapshots","host@1.0.0(patch_hash=abc)","extra"])
        );
    }
}

#[test]
fn competing_override_removal_requires_the_proven_absent_ordinary_edge() {
    let before = configured_edge(
        "dependencies",
        None,
        "1.0.0",
        Some(json!({"host>extra":"1.0.0"})),
        false,
    );
    let rules = json!({"host>extra":"1.0.0","host>extra@^2":"-"});
    let retained = configured_edge("dependencies", None, "1.0.0", Some(rules), false);
    let publication = host_declaration(json!({"extra":"^2"}));
    EdgeOutcome::Reject.check(
        "retained edge contradicts the publication-proven removal",
        converge_edge(&before, &retained, Some(&publication)),
        &retained.1,
    );
    let mut doc = retained.1.project().unwrap().clone();
    doc["snapshots"]["host@1.0.0"] = json!({});
    for section in ["packages", "snapshots"] {
        doc[section].as_object_mut().unwrap().remove("extra@1.0.0");
    }
    let removed = (retained.0, parse(doc));
    let output = converge_edge(&before, &removed, Some(&publication)).unwrap();
    assert_eq!(
        output.project().unwrap()["snapshots"]["host@1.0.0"],
        json!({})
    );
    output.validate(Default::default()).unwrap();
}

#[test]
fn a_published_ordinary_declaration_can_supply_a_recorded_peer() {
    let before = configured_edge("dependencies", None, "1.0.0", None, true);
    let after = configured_edge(
        "dependencies",
        None,
        "2.0.0",
        Some(json!({"host>extra@^1":"2.0.0"})),
        true,
    );
    let publication = host_declaration(json!({"extra":"^1"}));
    let result = converge_edge(&before, &after, Some(&publication)).unwrap();
    assert_eq!(result.project(), after.1.project());
}

#[test]
fn removing_a_shadowed_extension_does_not_remove_the_published_edge() {
    let before = extension_edge("^2", "3.0.0", None);
    let after = extension_edge("^1", "3.0.0", Some(("host>extra@^1", "-")));
    for (publication, expected) in [
        (Publication::Unknown, EdgeOutcome::Request(host_manifest())),
        (Publication::Declares("^3"), EdgeOutcome::Pin("3.0.0")),
        (Publication::OmitsExtra, EdgeOutcome::Reject),
    ] {
        expected.check(
            &format!("{publication:?}"),
            converge_edge(&before, &after, publication.evidence().as_ref()),
            &after.1,
        );
    }
}

#[test]
fn changed_group_rules_verify_equal_and_absent_installed_pins() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};
    let runner = "12.25.1".parse().unwrap();
    let before = WorkspaceConfig::from_pnpm_version(&json!({}), &runner).unwrap();
    let rules = json!({"host>extra:prod":"2.0.0"});
    let after = WorkspaceConfig::from_pnpm_version(&json!({"overrides":rules}), &runner).unwrap();
    let (_, baseline) = configured_edge("dependencies", None, "1.0.0", None, false);
    let mut donor = baseline.project().unwrap().clone();
    donor["overrides"] = rules;
    let stale = parse(donor.clone());
    let mut registry = RegistryMetadata::default();
    registry
        .insert(
            &host_manifest(),
            json!({"name":"host","version":"1.0.0","dependencies":{"extra":"^1"},
        "dist":{"integrity":HOST_INTEGRITY,"tarball":"https://example.org/host/-/host-1.0.0.tgz"}}),
            "https://example.org/",
            false,
        )
        .unwrap();
    let check = |base: &Lockfile, installed: &Lockfile, from: &WorkspaceConfig, evidence| {
        converge(
            base,
            installed,
            &[],
            ConvergeOptions {
                baseline_configuration: Some(from),
                configuration: Some(&after),
                registry: evidence,
                ..Default::default()
            },
        )
    };
    let mut removed = baseline.project().unwrap().clone();
    removed["overrides"] = json!({"host>extra:prod":"-"});
    removed["snapshots"]["host@1.0.0"] = json!({});
    let removed_config =
        WorkspaceConfig::from_pnpm_version(&json!({"overrides":removed["overrides"]}), &runner)
            .unwrap();
    donor["snapshots"]["host@1.0.0"] = json!({});
    let removed = parse(removed);
    let missing = parse(donor);
    // A new production rule cannot restore an edge that was never declared.
    // There is no old removal to undo and no installed edge to rewrite.
    let mut unrelated = removed.project().unwrap().clone();
    unrelated.as_object_mut().unwrap().remove("overrides");
    let unrelated = parse(unrelated);
    let mut unavailable = RegistryMetadata::default();
    unavailable.skip_manifest("host", "1.0.0");
    for evidence in [None, Some(&unavailable)] {
        EdgeOutcome::Installed.check(
            "unrelated package",
            check(&unrelated, &missing, &before, evidence),
            &missing,
        );
    }
    // A verified publication can contradict the apparent absence.
    EdgeOutcome::Reject.check(
        "required by the publication",
        check(&unrelated, &missing, &before, Some(&registry)),
        &missing,
    );
    for (case, base, installed, from) in [
        ("stale pin", &baseline, &stale, &before),
        ("missing pin", &removed, &missing, &removed_config),
    ] {
        EdgeOutcome::Request(host_manifest()).check(
            case,
            check(base, installed, from, None),
            installed,
        );
        let error = check(base, installed, from, Some(&registry)).unwrap_err();
        assert!(
            matches!(&error,
                LockfileError::ResolutionRequired { request: None, path, .. }
                    if path == &["snapshots", "host@1.0.0", "extra"]
            ),
            "{case}: {error}"
        );
    }
}

#[test]
fn changed_group_override_keeps_an_unbound_optional_peer_role() {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest("provider@1.0.0");
    let hash: String = digest[..16].iter().map(|x| format!("{x:02x}")).collect();
    let lockfile = |version: &str, hashed: bool| {
        let mut overrides = json!({"overrides":{"host>extra:peer":version}});
        let mut doc = lock(
            json!({".":{"dependencies":{"host":{"specifier":"1","version":"1.0.0"}}}}),
            json!({"host@1.0.0":{}}),
        )
        .project()
        .unwrap()
        .clone();
        doc["overrides"] = overrides["overrides"].clone();
        if hashed {
            overrides["peersSuffixMaxLength"] = json!(4);
            doc["settings"]["peersSuffixMaxLength"] = json!(4);
            doc["importers"]["."]["dependencies"]["host"]["version"] =
                format!("1.0.0({hash})").into();
            doc["importers"]["."]["dependencies"]["provider"] =
                json!({"specifier":"1.0.0","version":"1.0.0"});
            doc["snapshots"]
                .as_object_mut()
                .unwrap()
                .remove("host@1.0.0");
            doc["snapshots"][format!("host@1.0.0({hash})")] =
                json!({"dependencies":{"provider":"1.0.0"}});
            doc["snapshots"]["provider@1.0.0"] = json!({});
            doc["packages"]["provider@1.0.0"] = json!({"resolution":{}});
        }
        doc["packages"]["host@1.0.0"]["resolution"]["integrity"] = HOST_INTEGRITY.into();
        doc["packages"]["host@1.0.0"]["peerDependencies"] = json!({"extra":version});
        if hashed {
            doc["packages"]["host@1.0.0"]["peerDependencies"]["provider"] = "^1".into();
        }
        doc["packages"]["host@1.0.0"]["peerDependenciesMeta"] = json!({"extra":{"optional":true}});
        (
            locksmith::WorkspaceConfig::from_pnpm_version(&overrides, &"12.25.1".parse().unwrap())
                .unwrap(),
            parse(doc),
        )
    };
    let mut registry = RegistryMetadata::default();
    registry.insert(&host_manifest(),json!({"name":"host","version":"1.0.0","peerDependencies":{"extra":"^1"},
        "peerDependenciesMeta":{"extra":{"optional":true}},"dist":{"integrity":HOST_INTEGRITY,"tarball":"https://example.org/host.tgz"}}),"https://example.org/",false).unwrap();
    let before = lockfile("^1", false);
    let after = lockfile("^2", false);
    EdgeOutcome::Installed.check(
        "unbound optional peer",
        converge_edge(&before, &after, Some(&registry)),
        &after.1,
    );
    for peer in [json!({"extra":"^1"}), json!({})] {
        let mut drift = after.1.project().unwrap().clone();
        drift["packages"]["host@1.0.0"]["peerDependencies"] = peer;
        assert!(matches!(
            converge_edge(&before, &(after.0.clone(), parse(drift)), Some(&registry)),
            Err(LockfileError::ResolutionRequired { request: None, .. })
        ));
    }
    let mut drift = after.1.project().unwrap().clone();
    drift["packages"]["host@1.0.0"]["peerDependenciesMeta"]["extra"]["extra"] = true.into();
    EdgeOutcome::Reject.check(
        "new peer metadata outside the verified optional flag",
        converge_edge(&before, &(after.0.clone(), parse(drift)), Some(&registry)),
        &after.1,
    );
    let before = lockfile("^1", true);
    let after = lockfile("^2", true);
    let mut registry = RegistryMetadata::default();
    registry.insert(&host_manifest(),json!({"name":"host","version":"1.0.0","peerDependencies":{"extra":"^1","provider":"^1"},
        "peerDependenciesMeta":{"extra":{"optional":true}},"dist":{"integrity":HOST_INTEGRITY,"tarball":"https://example.org/host.tgz"}}),"https://example.org/",false).unwrap();
    EdgeOutcome::Installed.check(
        "unbound optional peer with an unrelated hashed binding",
        converge_edge(&before, &after, Some(&registry)),
        &after.1,
    );
}

#[test]
fn changed_peer_overrides_use_the_publication_role_even_for_bound_peers() {
    use sha2::{Digest, Sha256};
    let settings = |range: &str, remove_prod: bool, hashed: bool| {
        let mut settings = json!({"overrides":{"host>extra:peer":range}});
        if remove_prod {
            settings["overrides"]["host>extra:prod"] = "-".into();
        }
        if hashed {
            settings["peersSuffixMaxLength"] = json!(4);
        }
        settings
    };
    let candidate = |range: &str, pin: &str, remove_prod: bool, hashed: bool| {
        let config = settings(range, remove_prod, hashed);
        let suffix = if hashed {
            let digest = Sha256::digest(format!("extra@{pin}").as_bytes());
            digest[..16]
                .iter()
                .map(|x| format!("{x:02x}"))
                .collect::<String>()
        } else {
            format!("extra@{pin}")
        };
        let key = format!("host@1.0.0({suffix})");
        let mut doc = lock(
            json!({".":{"dependencies":{"host":{"specifier":"1","version":format!("1.0.0({suffix})")},"extra":{"specifier":pin,"version":pin}}}}),
            json!({(&key):{"optionalDependencies":{"extra":pin}}, format!("extra@{pin}"): {}}),
        ).project().unwrap().clone();
        doc["overrides"] = config["overrides"].clone();
        if hashed {
            doc["settings"]["peersSuffixMaxLength"] = json!(4);
        }
        doc["packages"]["host@1.0.0"]["resolution"]["integrity"] = HOST_INTEGRITY.into();
        doc["packages"]["host@1.0.0"]["peerDependencies"] = json!({"extra":range});
        doc["packages"]["host@1.0.0"]["peerDependenciesMeta"] = json!({"extra":{"optional":true}});
        (
            locksmith::WorkspaceConfig::from_pnpm_version(&config, &"12.25.1".parse().unwrap())
                .unwrap(),
            parse(doc),
        )
    };
    let mut registry = RegistryMetadata::default();
    registry
        .insert(
            &host_manifest(),
            json!({"name":"host","version":"1.0.0","dependencies":{"extra":"^1"},
        "peerDependencies":{"extra":"^1"},"peerDependenciesMeta":{"extra":{"optional":true}},
        "dist":{"integrity":HOST_INTEGRITY,"tarball":"https://example.org/host.tgz"}}),
            "https://example.org/",
            false,
        )
        .unwrap();
    for remove_prod in [true, false] {
        for hashed in [false, true] {
            let before = candidate("^1", "1.0.0", remove_prod, hashed);
            let after = candidate("^2", "2.0.0", remove_prod, hashed);
            EdgeOutcome::Installed.check(
                &format!("bound peer remove={remove_prod} hash={hashed}"),
                converge_edge(&before, &after, Some(&registry)),
                &after.1,
            );
            if remove_prod {
                let mut missing_edge = after.1.project().unwrap().clone();
                let host = missing_edge["snapshots"]
                    .as_object_mut()
                    .unwrap()
                    .iter_mut()
                    .find(|(key, _)| key.starts_with("host@"))
                    .unwrap()
                    .1;
                host.as_object_mut().unwrap().remove("optionalDependencies");
                let damaged = (after.0.clone(), parse(missing_edge));
                let result = converge_edge(&before, &damaged, Some(&registry));
                let expected = if hashed {
                    "peer bindings cannot be verified"
                } else {
                    "recorded peer binding has no snapshot edge"
                };
                assert!(
                    matches!(result, Err(LockfileError::ResolutionRequired { ref message, .. })
                    if message.contains(expected)),
                    "{result:?}"
                );
            }
        }
    }
}

#[test]
fn a_convergence_extension_requires_a_dependency_specifier() {
    use md5::{Digest, Md5};
    let baseline = configured_edge("dependencies", None, "1.0.0", None, false);
    let rules = json!({"host@1":{"dependencies":{"extra":false}}});
    let settings =
        locksmith::WorkspaceConfig::from_pnpm(&json!({"packageExtensions":rules})).unwrap();
    let mut doc = baseline.1.project().unwrap().clone();
    doc["packageExtensionsChecksum"] = format!("{:x}", Md5::digest(rules.to_string())).into();
    let invalid = (settings, parse(doc));
    let error = converge_edge(&baseline, &invalid, None).unwrap_err();
    assert!(
        matches!(error, LockfileError::ResolutionRequired { ref message, .. }
        if message.contains("expected a dependency specifier")),
        "{error}"
    );
}

#[test]
fn verified_ordinary_tag_can_supply_a_same_name_peer_and_peer_removal_is_authoritative() {
    use locksmith::WorkspaceConfig;
    let runner = "12.29.0".parse().unwrap();
    let before = (
        WorkspaceConfig::from_pnpm_version(&json!({}), &runner).unwrap(),
        configured_edge("dependencies", None, "1.0.0", None, true).1,
    );
    let rules = json!({"host>extra:prod":"npm:real@latest"});
    let after_cfg =
        WorkspaceConfig::from_pnpm_version(&json!({"overrides":rules}), &runner).unwrap();
    let mut candidate = configured_edge("dependencies", None, "real@2.0.0", None, true)
        .1
        .project()
        .unwrap()
        .clone();
    candidate["overrides"] = rules;
    let after = (after_cfg, parse(candidate));
    let mut registry = RegistryMetadata::default();
    registry
        .insert(
            &host_manifest(),
            json!({"name":"host","version":"1.0.0",
        "dependencies":{"extra":"^1"},"peerDependencies":{"extra":"*"},"peerDependenciesMeta":{"extra":{"optional":false}},
        "dist":{"integrity":HOST_INTEGRITY,"tarball":"https://example.org/host.tgz"}}),
            "https://example.org/",
            false,
        )
        .unwrap();
    let tag = RegistryRequest::Version {
        name: "real".into(),
        selector: "latest".into(),
    };
    registry.insert(&tag,json!({"name":"real","version":"2.0.0","dist":{"integrity":HOST_INTEGRITY,"tarball":"https://example.org/real.tgz"}}),
        "https://example.org/",false).unwrap();
    assert_eq!(
        converge_edge(&before, &after, Some(&registry))
            .unwrap()
            .project(),
        after.1.project()
    );
    let removal_rules = json!({"host>extra:peer":"-"});
    let removal_config =
        WorkspaceConfig::from_pnpm_version(&json!({"overrides":removal_rules}), &runner).unwrap();
    let mut stale = before.1.project().unwrap().clone();
    stale["overrides"] = removal_rules;
    let mut clean = stale.clone();
    clean["packages"]["host@1.0.0"]
        .as_object_mut()
        .unwrap()
        .remove("peerDependencies");
    let valid = (removal_config.clone(), parse(clean));
    let invalid = (removal_config, parse(stale));
    assert_eq!(
        converge_edge(&before, &valid, Some(&registry))
            .unwrap()
            .project(),
        valid.1.project()
    );
    assert!(matches!(
        converge_edge(&before, &invalid, Some(&registry)),
        Err(LockfileError::ResolutionRequired { request: None, .. })
    ));
}

#[test]
fn an_unchanged_tag_survives_an_unrelated_hashed_peer_context() {
    use sha2::{Digest, Sha256};
    let candidate = |extension: &str| {
        let settings = json!({"packageExtensions":{"host@1":{"dependencies":{"extra":extension}}},"peersSuffixMaxLength":4});
        let suffix = Sha256::digest(b"a@1.0.0")[..16]
            .iter()
            .map(|x| format!("{x:02x}"))
            .collect::<String>();
        let key = format!("host@1.0.0({suffix})");
        let mut doc = lock(json!({".":{"dependencies":{"host":{"specifier":"1","version":format!("1.0.0({suffix})")},"a":{"specifier":"1","version":"1.0.0"}}}}),
            json!({(&key):{"dependencies":{"a":"1.0.0","extra":"real@3.0.0"}},"a@1.0.0":{},"real@3.0.0":{}})).project().unwrap().clone();
        doc["settings"]["peersSuffixMaxLength"] = 4.into();
        doc["packageExtensionsChecksum"] = format!(
            "{:x}",
            md5::Md5::digest(settings["packageExtensions"].to_string())
        )
        .into();
        doc["packages"]["host@1.0.0"]["peerDependencies"] = json!({"a":"*","extra":"*"});
        doc["packages"]["host@1.0.0"]["resolution"]["integrity"] = HOST_INTEGRITY.into();
        (
            locksmith::WorkspaceConfig::from_pnpm(&settings).unwrap(),
            parse(doc),
        )
    };
    let mut registry = RegistryMetadata::default();
    registry.insert(&host_manifest(),json!({"name":"host","version":"1.0.0","dependencies":{"extra":"npm:real@latest"},"peerDependencies":{"a":"*","extra":"*"},"dist":{"integrity":HOST_INTEGRITY,"tarball":"https://example.org/host.tgz"}}),"https://example.org/",false).unwrap();
    let before = candidate("npm:real@^1");
    let after = candidate("npm:real@^2");
    EdgeOutcome::Installed.check(
        "historical local tag with unrelated hashed peer",
        converge_edge(&before, &after, Some(&registry)),
        &after.1,
    );
}

#[test]
fn changed_optional_file_selector_preserves_the_matching_local_artifact() {
    use locksmith::{ConvergeOptions, MergeContext, MergeTarget, WorkspaceConfig, merge};
    use std::collections::BTreeMap;
    let runner = "12.29.0".parse().unwrap();
    let before_settings = json!({"overrides":{"host>leaf:optional":"^1"}});
    let before_cfg = WorkspaceConfig::from_pnpm_version(&before_settings, &runner).unwrap();
    let importers = json!({".":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"}}}});
    let mut base = lock(
        importers.clone(),
        json!({"host@1.0.0":{"optionalDependencies":{"leaf":"1.0.0"}},"leaf@1.0.0":{}}),
    )
    .project()
    .unwrap()
    .clone();
    base["overrides"] = before_settings["overrides"].clone();
    base["packages"]["host@1.0.0"]["resolution"]["integrity"] = HOST_INTEGRITY.into();
    let base = parse(base);
    let mut registry = RegistryMetadata::default();
    registry.insert(&host_manifest(),json!({"name":"host","version":"1.0.0","optionalDependencies":{"leaf":"^1"},"dist":{"integrity":HOST_INTEGRITY,"tarball":"https://example.org/host.tgz"}}),"https://example.org/",false).unwrap();
    for (declared, file, resolution) in [
        (
            "vendor/leaf",
            "vendor/leaf",
            json!({"type":"directory","directory":"vendor/leaf"}),
        ),
        (
            "vendor/leaf.tgz",
            "vendor/leaf.tgz",
            json!({"tarball":"file:vendor/leaf.tgz","integrity":HOST_INTEGRITY}),
        ),
        (
            "/work/vendor/./leaf.tgz",
            "/work/vendor/leaf.tgz",
            json!({"tarball":"file:/work/vendor/leaf.tgz","integrity":HOST_INTEGRITY}),
        ),
    ] {
        let selector = format!("file:{declared}");
        let pin = format!("file:{file}");
        let settings = json!({"overrides":{"host>leaf:optional":selector}});
        let config = WorkspaceConfig::from_pnpm_version(&settings, &runner).unwrap();
        let local = format!("leaf@{pin}");
        let mut doc = lock(
            importers.clone(),
            json!({"host@1.0.0":{"optionalDependencies":{"leaf":pin}},(&local):{}}),
        )
        .project()
        .unwrap()
        .clone();
        doc["overrides"] = settings["overrides"].clone();
        doc["packages"]["host@1.0.0"]["resolution"]["integrity"] = HOST_INTEGRITY.into();
        doc["packages"][&local] = json!({"version":"2.0.0","resolution":resolution});
        let candidate = parse(doc.clone());
        let options = ConvergeOptions {
            baseline_configuration: Some(&before_cfg),
            configuration: Some(&config),
            registry: Some(&registry),
            ..Default::default()
        };
        let result = converge(&base, &candidate, &[], options).unwrap();
        assert_eq!(
            result.project().unwrap()["snapshots"]["host@1.0.0"],
            candidate.project().unwrap()["snapshots"]["host@1.0.0"]
        );
        // The native target exists as a separate direct dependency in the
        // old lock, even when no host instance records that final selector.
        let mut source = base.project().unwrap().clone();
        source["importers"]["."]["dependencies"]["local-leaf"] =
            json!({"specifier":selector,"version":local});
        source["packages"][&local] = doc["packages"][&local].clone();
        source["snapshots"][&local] = json!({});
        let source = parse(source);
        let manifests = BTreeMap::from([(
            ".".into(),
            json!({"dependencies":{"host":"1.0.0","local-leaf":selector}}),
        )]);
        let merged = merge(
            &source,
            &source,
            &source,
            Some(&MergeContext {
                target: MergeTarget::Ours,
                manifests: &manifests,
                configurations: [&before_cfg; 3],
                configuration: &config,
                patches: &BTreeMap::new(),
                registry: Some(&registry),
            }),
        )
        .unwrap();
        assert_eq!(
            merged.project().unwrap()["snapshots"]["host@1.0.0"],
            candidate.project().unwrap()["snapshots"]["host@1.0.0"]
        );
        let resolution = &mut doc["packages"][&local]["resolution"];
        if resolution["type"] == "directory" {
            resolution["directory"] = "vendor/elsewhere".into();
        } else {
            resolution["tarball"] = "file:vendor/elsewhere.tgz".into();
        }
        assert!(converge(&base, &parse(doc), &[], options).is_err());
    }
}

#[test]
fn file_overrides_match_the_archive_relative_to_the_lockfile_directory() {
    use locksmith::{ConvergeOptions, FileRoots, WorkspaceConfig, converge_in};
    let parent = std::env::temp_dir();
    let home = parent.join("user-home");
    let root = parent.join("project");
    let roots = FileRoots {
        lockfile_dir: &root,
        home_dir: Some(&home),
    };
    let absolute = format!("file:{}/vendor/leaf.tgz", home.display());
    let evidence = host_declaration(json!({"extra":"^1"}));
    let (_, baseline) = configured_edge("dependencies", None, "1.0.0", None, false);
    for invalid in [
        FileRoots {
            lockfile_dir: std::path::Path::new("project"),
            ..roots
        },
        FileRoots {
            home_dir: Some(std::path::Path::new("user-home")),
            ..roots
        },
    ] {
        assert!(matches!(
            converge_in(invalid, &baseline, &baseline, &[], Default::default()),
            Err(LockfileError::InvalidDocument(_))
        ));
    }
    for (version, selector, spec, accepted) in [
        ("12.29.0", "host>extra:prod", absolute.as_str(), true),
        ("11.28.13", "host>extra", "file:~/vendor/leaf.tgz", true),
        ("11.29.0", "host>extra", "file:~/vendor/leaf.tgz", false),
        ("12.22.0", "host>extra:prod", "file:~/vendor/leaf.tgz", true),
        (
            "12.23.0",
            "host>extra:prod",
            "file:~/vendor/leaf.tgz",
            false,
        ),
    ] {
        let runner = version.parse().unwrap();
        let settings = json!({"overrides":{selector:spec}});
        let before = WorkspaceConfig::from_pnpm_version(&json!({}), &runner).unwrap();
        let after = WorkspaceConfig::from_pnpm_version(&settings, &runner).unwrap();
        let options = ConvergeOptions {
            baseline_configuration: Some(&before),
            configuration: Some(&after),
            registry: Some(&evidence),
            ..Default::default()
        };
        for (pin, correct) in [
            ("file:../user-home/vendor/leaf.tgz", true),
            ("file:vendor/leaf.tgz", false),
        ] {
            let (_, installed) = configured_edge(
                "dependencies",
                None,
                pin,
                Some(settings["overrides"].clone()),
                false,
            );
            let mut doc = installed.project().unwrap().clone();
            doc["packages"][format!("extra@{pin}")] =
                json!({"version":"1.0.0","resolution":{"tarball":pin,"integrity":HOST_INTEGRITY}});
            let installed = parse(doc);
            assert!(converge(&baseline, &installed, &[], options).is_err());
            let result = converge_in(roots, &baseline, &installed, &[], options);
            assert_eq!(
                result.is_ok(),
                accepted && correct,
                "{version} {spec} {pin}: {result:?}"
            );
            if let Ok(output) = result {
                assert_eq!(
                    output.project().unwrap()["snapshots"]["host@1.0.0"]["dependencies"]["extra"],
                    pin
                );
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn a_drive_like_directory_in_a_file_override_is_relative_on_posix() {
    use EdgeOutcome::{Installed, Reject};
    let evidence = host_declaration(json!({"extra":"^1"}));
    let mut baseline = configured_edge("dependencies", None, "1.0.0", None, false);
    let path = "file:a:/../x.tgz";
    for (version, spec, pin, expected) in [
        ("12.22.0", path, "file:a:/x.tgz", Reject),
        ("12.22.0", path, "file:x.tgz", Installed),
        ("11.29.0", path, "file:x.tgz", Reject),
        ("12.23.0", path, "file:x.tgz", Reject),
        ("12.23.0", "file:./a:/../x.tgz", "file:x.tgz", Installed),
        (
            "12.23.0",
            "file:a:/sub/../x.tgz",
            "file:a:/x.tgz",
            Installed,
        ),
    ] {
        let runner = version.parse().unwrap();
        baseline.0 = locksmith::WorkspaceConfig::from_pnpm_version(&json!({}), &runner).unwrap();
        let overrides = json!({"host>extra":spec});
        let config =
            locksmith::WorkspaceConfig::from_pnpm_version(&json!({"overrides":overrides}), &runner)
                .unwrap();
        let (_, lock) = configured_edge("dependencies", None, pin, Some(overrides), false);
        let mut doc = lock.project().unwrap().clone();
        doc["packages"][format!("extra@{pin}")] =
            json!({"version":"1.0.0","resolution":{"tarball":pin,"integrity":HOST_INTEGRITY}});
        let installed = (config, parse(doc));
        expected.check(
            pin,
            converge_edge(&baseline, &installed, Some(&evidence)),
            &installed.1,
        );
    }
}

#[cfg(unix)]
fn file_snapshot(pin: &str, version: &str) -> serde_json::Value {
    json!({
        "lockfileVersion":"9.0",
        "importers":{".":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "packages":{
            "host@1.0.0":{"resolution":{"integrity":HOST_INTEGRITY}},
            (format!("leaf@{pin}")):{"version":version,"resolution":{"tarball":pin,"integrity":HOST_INTEGRITY}}
        },
        "snapshots":{"host@1.0.0":{"dependencies":{"leaf":pin}},(format!("leaf@{pin}")):{}}
    })
}

#[cfg(unix)]
#[test]
fn competing_archives_must_match_the_winning_override_for_the_published_group_and_range() {
    use EdgeOutcome::{Installed, Reject, Request};
    let runner = "12.29.0".parse().unwrap();
    let path = "file:a:/../x.tgz";
    // Both releases can freeze the nested archive, but a clean installation
    // selects it only for a matching range on the declared dependency group.
    for (rules, accepts_one) in [
        (
            json!({"host>leaf@^3":path,"host>leaf":"file:a:/x.tgz"}),
            true,
        ),
        (
            json!({"host>leaf:prod":path,"host>leaf@^1:prod":"file:./a:/x.tgz"}),
            true,
        ),
        (
            json!({"host>leaf:prod":path,"host>leaf:peer":"file:./a:/x.tgz"}),
            false,
        ),
        (
            json!({"host>leaf:prod":path,"host>leaf":"file:./a:/x.tgz"}),
            false,
        ),
    ] {
        let cfg =
            locksmith::WorkspaceConfig::from_pnpm_version(&json!({"overrides":rules}), &runner)
                .unwrap();
        let mut nested = file_snapshot("file:a:/x.tgz", "8.0.0");
        nested["overrides"] = rules;
        let installed = (cfg, parse(nested));
        Request(host_manifest()).check(
            "unknown declaration",
            converge_edge(&installed, &installed, None),
            &installed.1,
        );
        for (declared, expected) in [
            (
                json!({"leaf":"^1"}),
                if accepts_one { Installed } else { Reject },
            ),
            (json!({"leaf":"^3"}), Reject),
            (json!({}), Reject),
        ] {
            let evidence = host_declaration(declared.clone());
            expected.check(
                &declared.to_string(),
                converge_edge(&installed, &installed, Some(&evidence)),
                &installed.1,
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn frozen_file_overrides_check_optional_storage_and_the_published_selector() {
    use EdgeOutcome::{Installed, Reject};
    let prod = json!({"host>leaf:prod":"file:a:/../x.tgz","host>leaf@^1:prod":"file:./a:/x.tgz"});
    let optional = json!({"host>leaf:prod":"-","host>leaf:optional":"file:a:/../x.tgz","host>leaf@^1:optional":"file:./a:/x.tgz"});
    for (rules, required, extra, accepts) in [
        (&prod, "^1", json!({"leaf":"^3"}), true),
        (&prod, "^3", json!({"leaf":"^1"}), false),
        (&prod, "^1", json!({}), false),
        (&optional, "^3", json!({"leaf":"^1"}), true),
    ] {
        let cfg = locksmith::WorkspaceConfig::from_pnpm_version(
            &json!({"overrides":rules}),
            &"12.29.0".parse().unwrap(),
        )
        .unwrap();
        let mut doc = file_snapshot("file:a:/x.tgz", "8.0.0");
        doc["overrides"] = rules.clone();
        doc["snapshots"]["host@1.0.0"] = json!({"optionalDependencies":{"leaf":"file:a:/x.tgz"}});
        doc["snapshots"]["leaf@file:a:/x.tgz"] = json!({"optional":true});
        let installed = (cfg, parse(doc));
        let raw = json!({
            "name":"host","version":"1.0.0",
            "dependencies":{"leaf":required},"optionalDependencies":extra,
            "dist":{"integrity":HOST_INTEGRITY,"tarball":"https://example.org/host.tgz"}
        });
        // A no-op readPackage hook must give the same answer as a direct publication.
        for hooked in [true, false] {
            let mut evidence = if hooked {
                RegistryMetadata::for_pnpmfile()
            } else {
                RegistryMetadata::default()
            };
            evidence
                .insert(&host_manifest(), raw.clone(), "https://example.org/", false)
                .unwrap();
            if hooked {
                evidence.record_original(raw.clone()).unwrap();
            }
            let expected = if accepts { Installed } else { Reject };
            expected.check(
                &format!("{rules}, prod={required}, optional={extra}, hooked={hooked}"),
                converge_edge(&installed, &installed, Some(&evidence)),
                &installed.1,
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn repair_checks_local_archives_after_restoring_a_missing_importer_pin() {
    use locksmith::{RepairContext, RepairInput, WorkspaceConfig};
    use std::collections::BTreeMap;
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"host":"1.0.0","added":"2.0.0"}}),
    )]);
    for (archive, valid) in [
        ("file:/work/project/x.tgz", true),
        ("file:/work/other/x.tgz", false),
    ] {
        let rules = json!({"host>leaf:prod":"file:a:/../x.tgz","leaf":archive});
        let cfg = WorkspaceConfig::from_pnpm_version(
            &json!({"overrides":rules}),
            &"12.29.0".parse().unwrap(),
        )
        .unwrap();
        let mut doc = file_snapshot("file:x.tgz", "7.0.0");
        doc["overrides"] = rules;
        let damaged = RepairInput::parse(&doc.to_string())
            .unwrap()
            .with_lockfile_dir("/work/project".into());
        doc["importers"]["."]["dependencies"]["added"] =
            json!({"specifier":"2.0.0","version":"2.0.0"});
        doc["packages"]["added@2.0.0"] = json!({"resolution":{"integrity":HOST_INTEGRITY}});
        doc["snapshots"]["added@2.0.0"] = json!({});
        let parent = parse(doc);
        let output = damaged.apply(&RepairContext {
            manifests: &manifests,
            configuration: &cfg,
            patches: &BTreeMap::new(),
            parents: &[(&parent, &cfg)],
            registry: None,
            no_orphans: false,
        });
        if valid {
            assert_eq!(
                output.unwrap().project().unwrap()["importers"]["."]["dependencies"]["added"]["version"],
                "2.0.0"
            );
        } else {
            assert!(matches!(
                output,
                Err(LockfileError::ResolutionRequired { request: None, .. })
            ));
        }
    }
}

#[cfg(unix)]
#[test]
fn frozen_file_overrides_accept_independent_evidence_for_the_same_archive() {
    use locksmith::WorkspaceConfig;
    use std::collections::{BTreeMap, BTreeSet};

    let runner = "12.29.0".parse().unwrap();
    let path = "file:a:/../x.tgz";
    let evidence = host_declaration(json!({"leaf":"^1"}));
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"host":"1.0.0"}}))]);
    let mut doc = file_snapshot("file:x.tgz", "7.0.0");
    let check = |lock: &Lockfile, cfg: &WorkspaceConfig| {
        lock.validate_workspace(
            &manifests,
            &BTreeSet::new(),
            cfg,
            &BTreeMap::new(),
            Default::default(),
            |_| Ok(None),
        )
    };
    for (other, target, offline, accepted) in [
        ("leaf", "file:x.tgz", true, true),
        ("leaf", "file:a:/x.tgz", false, false),
        ("unrelated>leaf", "file:./x.tgz", false, false),
        ("host>leaf@*", "file:./x.tgz", true, true),
        ("host>leaf:peer", "file:./x.tgz", true, true),
        ("host>leaf@ *", "file:./x.tgz", true, true),
        ("host>leaf@>*", "file:./x.tgz", false, false),
        ("host@2>leaf@*", "file:./x.tgz", false, false),
        ("host>leaf@^1", "file:./x.tgz", false, true),
        ("host>leaf@^3", "file:./x.tgz", false, false),
    ] {
        let rules = json!({"host>leaf:prod":path,other:target});
        doc["overrides"] = rules.clone();
        let cfg = WorkspaceConfig::from_pnpm_version(&json!({"overrides":rules}), &runner).unwrap();
        let installed = (cfg, parse(doc.clone()));
        let result = converge_edge(&installed, &installed, Some(&evidence));
        let local = check(&installed.1, &installed.0);
        let published = installed.1.validate_workspace_with(
            &locksmith::WorkspaceValidation {
                manifests: &manifests,
                external_members: &BTreeSet::new(),
                patches: &BTreeMap::new(),
                configuration: &installed.0,
                lockfile_dir: None,
                registry: Some(&evidence),
            },
            Default::default(),
            |_| Ok(None),
        );
        // The archive version alone cannot prove a selective range.
        if offline {
            local.unwrap();
        } else {
            assert!(
                matches!(local, Err(LockfileError::ResolutionRequired { .. })),
                "{other}"
            );
        }
        if accepted {
            EdgeOutcome::Installed.check(other, result, &installed.1);
            published.unwrap();
        } else {
            EdgeOutcome::Reject.check(other, result, &installed.1);
            assert!(
                matches!(published, Err(LockfileError::ResolutionRequired { .. })),
                "{other}"
            );
        }
    }
    let dir = std::path::Path::new("/work/project");
    for (archive, accepted) in [
        ("file:/work/project/x.tgz", true),
        ("file:/work/other/x.tgz", false),
    ] {
        let rules = json!({"host>leaf:prod":path,"leaf":archive});
        doc["overrides"] = rules.clone();
        let cfg = WorkspaceConfig::from_pnpm_version(&json!({"overrides":rules}), &runner).unwrap();
        let lock = parse(doc.clone());
        let result = locksmith::converge_in(
            locksmith::FileRoots {
                lockfile_dir: dir,
                home_dir: None,
            },
            &lock,
            &lock,
            &[],
            locksmith::ConvergeOptions {
                baseline_configuration: Some(&cfg),
                configuration: Some(&cfg),
                ..Default::default()
            },
        );
        if accepted {
            EdgeOutcome::Installed.check(archive, result, &lock);
        } else {
            EdgeOutcome::Reject.check(archive, result, &lock);
        }
        let before = WorkspaceConfig::from_pnpm_version(
            &json!({"overrides":rules}),
            &"12.28.0".parse().unwrap(),
        )
        .unwrap();
        let change = locksmith::ManifestChange {
            importer: ".",
            before: Some(&manifests["."]),
            after: Some(&manifests["."]),
        };
        let migration = locksmith::ConvergeOptions {
            baseline_configuration: Some(&before),
            configuration: Some(&cfg),
            ..Default::default()
        };
        let migrated = locksmith::converge_in(
            locksmith::FileRoots {
                lockfile_dir: dir,
                home_dir: None,
            },
            &lock,
            &lock,
            &[change],
            migration,
        );
        assert_eq!(migrated.is_ok(), accepted, "{archive}: {migrated:?}");
        assert!(matches!(
            converge(&lock, &lock, &[change], migration),
            Err(LockfileError::ResolutionRequired { .. })
        ));
        let validation = |directory| {
            lock.validate_workspace_with(
                &locksmith::WorkspaceValidation {
                    manifests: &manifests,
                    external_members: &BTreeSet::new(),
                    patches: &BTreeMap::new(),
                    configuration: &cfg,
                    lockfile_dir: Some(directory),
                    registry: None,
                },
                Default::default(),
                |_| Ok(None),
            )
        };
        assert_eq!(validation(dir).is_ok(), accepted, "{archive}");
        assert!(matches!(
            validation(std::path::Path::new("relative")),
            Err(LockfileError::InvalidDocument(_))
        ));
    }
    // A rule for a different range and a registry sibling provide no file evidence.
    let rules = json!({"host>leaf":path, "host>leaf@^8":"8.0.0"});
    let settings = json!({"overrides":rules,"packageExtensions":{"host@*":{"peerDependencies":{"leaf":"file:./x.tgz"}}}});
    let config = WorkspaceConfig::from_pnpm_version(&settings, &runner).unwrap();
    doc["overrides"] = rules;
    // Recorded by pnpm 12.29.0 for the extension above.
    doc["packageExtensionsChecksum"] = "sha256-F+NC8vIYytLTPR2+LU4Zo5wRpDL8+LUvRuVAvxzdOeo=".into();
    doc["packages"]["host@1.0.0"]["peerDependencies"] = json!({"leaf":"file:./x.tgz"});
    doc["packages"]["sibling@1.0.0"] = json!({"resolution":{"integrity":HOST_INTEGRITY}});
    doc["snapshots"]["sibling@1.0.0"] = json!({});
    doc["snapshots"]["host@1.0.0"]["dependencies"]["sibling"] = "1.0.0".into();
    check(&parse(doc), &config).unwrap();
}

#[cfg(unix)]
#[test]
fn frozen_file_overrides_can_use_a_publication_only_if_the_patch_preserves_its_manifest() {
    use locksmith::{WorkspaceConfig, WorkspaceValidation};
    use sha2::{Digest, Sha256};
    use std::collections::{BTreeMap, BTreeSet};

    let rules = json!({"host>leaf:prod":"file:a:/../x.tgz", "host>leaf@^1:prod":"file:./x.tgz"});
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({
            "overrides":rules, "patchedDependencies":{"host@1.0.0":"host.patch"}
        }),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    let registry = host_declaration(json!({"leaf":"^1"}));
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"host":"1.0.0"}}))]);
    for (file, before, after) in [
        ("README.md", "old", "new"),
        (
            "package.json",
            r#"{"dependencies":{"leaf":"^1"}}"#,
            r#"{"dependencies":{"leaf":"^3"}}"#,
        ),
    ] {
        let patch = format!(
            "diff --git a/{file} b/{file}\n--- a/{file}\n+++ b/{file}\n@@ -1 +1 @@\n-{before}\n+{after}\n"
        );
        let hash = format!("{:x}", Sha256::digest(&patch));
        let instance = format!("1.0.0(patch_hash={hash})");
        let lock = parse(json!({
            "lockfileVersion":"9.0","overrides":rules,"patchedDependencies":{"host@1.0.0":hash},
            "importers":{".":{"dependencies":{"host":{"specifier":"1.0.0","version":instance}}}},
            "packages":{
                "host@1.0.0":{"resolution":{"integrity":HOST_INTEGRITY}},
                "leaf@file:x.tgz":{"version":"7.0.0","resolution":{"tarball":"file:x.tgz","integrity":HOST_INTEGRITY}}
            },
            "snapshots":{(format!("host@{instance}")):{"dependencies":{"leaf":"file:x.tgz"}},"leaf@file:x.tgz":{}}
        }));
        let patches = BTreeMap::from([("host.patch".into(), patch)]);
        let validate = |evidence| {
            lock.validate_workspace_with(
                &WorkspaceValidation {
                    manifests: &manifests,
                    external_members: &BTreeSet::new(),
                    configuration: &config,
                    patches: &patches,
                    lockfile_dir: None,
                    registry: evidence,
                },
                Default::default(),
                |_| Ok(None),
            )
        };
        match file {
            "README.md" => {
                assert!(matches!(
                    validate(None),
                    Err(LockfileError::ResolutionRequired {
                        request: Some(_),
                        ..
                    })
                ));
                validate(Some(&registry)).unwrap();
            }
            _ => assert!(matches!(
                validate(Some(&registry)),
                Err(LockfileError::ResolutionRequired { request: None, .. })
            )),
        }
    }
}

#[cfg(unix)]
#[test]
fn frozen_file_overrides_use_a_recorded_peer_only_without_an_ordinary_declaration() {
    use EdgeOutcome::{Installed, Reject, Request};
    let runner = "12.29.0".parse().unwrap();
    let rules = json!({
        "host>leaf:prod":"file:a:/../x.tgz",
        "host>leaf@^1:prod":"file:./x.tgz",
        "leaf":"file:a:/../x.tgz"
    });
    let config =
        locksmith::WorkspaceConfig::from_pnpm_version(&json!({"overrides":rules}), &runner)
            .unwrap();
    for (peer, ordinary, outcome) in [
        ("^1", json!({}), Installed),
        ("^3", json!({}), Reject),
        ("^1", json!({"leaf":"^2"}), Reject),
    ] {
        let lock = parse(json!({
            "lockfileVersion":"9.0","overrides":rules,
            "importers":{".":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0(leaf@file:x.tgz)"}}}},
            "packages":{
                "host@1.0.0":{"resolution":{"integrity":HOST_INTEGRITY},"peerDependencies":{"leaf":peer}},
                "leaf@file:x.tgz":{"version":"7.0.0","resolution":{"tarball":"file:x.tgz","integrity":HOST_INTEGRITY}}
            },
            "snapshots":{
                "host@1.0.0(leaf@file:x.tgz)":{"dependencies":{"leaf":"file:x.tgz"}},
                "leaf@file:x.tgz":{}
            }
        }));
        let installed = (config.clone(), lock);
        let original = json!({
            "name":"host","version":"1.0.0","dependencies":ordinary,
            "peerDependencies":{"leaf":peer},
            "dist":{"integrity":HOST_INTEGRITY,"tarball":"https://example.org/host.tgz"}
        });
        let mut evidence = RegistryMetadata::for_pnpmfile();
        let mut rewritten = original.clone();
        rewritten["peerDependencies"]["leaf"] = if peer == "^1" { "^3" } else { "^1" }.into();
        evidence
            .insert(&host_manifest(), rewritten, "https://example.org/", false)
            .unwrap();
        Reject.check(
            peer,
            converge_edge(&installed, &installed, Some(&evidence)),
            &installed.1,
        );
        let mut different = original.clone();
        different["dist"]["tarball"] = "https://example.org/different.tgz".into();
        assert!(evidence.record_original(different).is_err());
        evidence.record_original(original.clone()).unwrap();
        let mut conflicting = original;
        conflicting["peerDependencies"]["leaf"] = "^5".into();
        assert!(evidence.record_original(conflicting).is_err());
        Request(host_manifest()).check(
            peer,
            converge_edge(&installed, &installed, None),
            &installed.1,
        );
        outcome.check(
            peer,
            converge_edge(&installed, &installed, Some(&evidence)),
            &installed.1,
        );
    }
}

#[cfg(unix)]
#[test]
fn a_drive_like_file_override_can_be_rebased_for_workspace_members() {
    use std::collections::{BTreeMap, BTreeSet};
    let overrides = json!({"leaf":"file:a:/../x.tgz", "unused>leaf":"file:b:/../other.tgz"});
    let config = locksmith::WorkspaceConfig::from_pnpm_version(
        &json!({"overrides":overrides}),
        &"11.29.0".parse().unwrap(),
    )
    .unwrap();
    let lock = parse(json!({
        "lockfileVersion":"9.0", "overrides":overrides,
        "importers":{
            ".":{"dependencies":{"leaf":{"specifier":"file:x.tgz","version":"file:x.tgz"}}},
            "sub":{"dependencies":{"leaf":{"specifier":"file:../x.tgz","version":"file:x.tgz"}}}
        },
        "packages":{"leaf@file:x.tgz":{"version":"7.0.0","resolution":{"tarball":"file:x.tgz","integrity":HOST_INTEGRITY}}},
        "snapshots":{"leaf@file:x.tgz":{}}
    }));
    let manifests =
        BTreeMap::from([".", "sub"].map(|id| (id.into(), json!({"dependencies":{"leaf":"^1"}}))));
    lock.validate_workspace(
        &manifests,
        &BTreeSet::new(),
        &config,
        &BTreeMap::new(),
        Default::default(),
        |_| Ok(None),
    )
    .unwrap();
}

#[test]
fn ranged_parent_rules_check_the_retained_file_artifact() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};
    let runner = "12.29.0".parse().unwrap();
    let before = WorkspaceConfig::from_pnpm_version(&json!({}), &runner).unwrap();
    let key = "archive@file:vendor/archive.tgz";
    let base = json!({
        "lockfileVersion":"9.0",
        "importers":{".":{"dependencies":{"archive":{"specifier":"file:vendor/archive.tgz","version":"file:vendor/archive.tgz"}}}},
        "packages":{(key):{"version":"1.0.0","resolution":{"integrity":HOST_INTEGRITY,"tarball":"file:vendor/archive.tgz"}},
            "leaf@1.0.0":{"resolution":{}}},
        "snapshots":{(key):{"dependencies":{"leaf":"1.0.0"}},"leaf@1.0.0":{}}
    });
    for major in [1, 2, 3] {
        let settings = json!({"overrides":{(format!("archive@^{major}>leaf:prod")):"2.0.0"}});
        let after = WorkspaceConfig::from_pnpm_version(&settings, &runner).unwrap();
        let mut installed = base.clone();
        installed["packages"][key]["version"] = "2.0.0".into();
        installed["overrides"] = settings["overrides"].clone();
        let result = converge(
            &parse(base.clone()),
            &parse(installed),
            &[],
            ConvergeOptions {
                baseline_configuration: Some(&before),
                configuration: Some(&after),
                ..Default::default()
            },
        );
        if major == 3 {
            let mut expected = base.clone();
            expected["overrides"] = settings["overrides"].clone();
            assert_eq!(result.unwrap().project(), Some(&expected));
        } else {
            assert!(
                matches!(
                    result,
                    Err(LockfileError::ResolutionRequired { request: None, .. })
                ),
                "archive@^{major}: {result:?}"
            );
        }
    }
}

#[test]
fn unchanged_local_artifact_witnesses_only_the_omitted_optional_edge() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};
    let runner = "12.29.0".parse().unwrap();
    let before = WorkspaceConfig::from_pnpm_version(&json!({}), &runner).unwrap();
    let key = "local@file:vendor/local";
    let base = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"local":{"specifier":"file:vendor/local","version":"file:vendor/local"}}}},
        "packages":{(key):{"version":"1.0.0","resolution":{"type":"directory","directory":"vendor/local"}}},
        "snapshots":{(key):{}}});
    for (role, accepted) in [("optional", true), ("prod", false)] {
        let settings = json!({"overrides":{(format!("leaf:{role}")):"2.0.0"}});
        let after = WorkspaceConfig::from_pnpm_version(&settings, &runner).unwrap();
        let mut donor = base.clone();
        donor["overrides"] = settings["overrides"].clone();
        let result = converge(
            &parse(base.clone()),
            &parse(donor.clone()),
            &[],
            ConvergeOptions {
                baseline_configuration: Some(&before),
                configuration: Some(&after),
                ..Default::default()
            },
        );
        if accepted {
            assert_eq!(result.unwrap().project(), Some(&donor));
        } else {
            assert!(matches!(
                result,
                Err(LockfileError::ResolutionRequired { .. })
            ));
        }
    }
}

#[test]
fn recovering_a_published_optional_edge_preserves_its_verified_group() {
    let version = "12.29.0".parse().unwrap();
    let before = locksmith::WorkspaceConfig::from_pnpm_version(&json!({}), &version).unwrap();
    let (_, baseline) = configured_edge("optionalDependencies", None, "1.0.0", None, false);
    let mut base = baseline.project().unwrap().clone();
    base["snapshots"]["host@1.0.0"] = json!({});
    base["packages"]["extra@2.0.0"] = json!({"resolution":{"integrity":HOST_INTEGRITY}});
    base["snapshots"]["extra@2.0.0"] = json!({});
    base["importers"]["."]["dependencies"]["available"] =
        json!({"specifier":"npm:extra@2.0.0","version":"extra@2.0.0"});
    let mut donor = base.clone();
    let extension = json!({"host@1":{"dependencies":{"extra":"^1"}}});
    // Recorded by pnpm 12.29.0 for the extension above.
    donor["packageExtensionsChecksum"] =
        "sha256-rITOQObvCwh6O9L2qBzqLCxgkFP0cYMB/FBGluYov6k=".into();
    let overrides = json!({"host>extra:prod":"2.0.0"});
    let after = locksmith::WorkspaceConfig::from_pnpm_version(
        &json!({"packageExtensions":extension,"overrides":overrides}),
        &version,
    )
    .unwrap();
    donor["overrides"] = overrides;
    donor["snapshots"]["host@1.0.0"] = json!({"optionalDependencies":{"extra":"1.0.0"}});
    donor["snapshots"]["extra@1.0.0"]["optional"] = true.into();
    let mut publications = RegistryMetadata::default();
    publications.insert(&host_manifest(), json!({"name":"host","version":"1.0.0","optionalDependencies":{"extra":"^1"},"dist":{"integrity":HOST_INTEGRITY,"tarball":"https://example.org/host.tgz"}}),"https://example.org/",false).unwrap();
    let before = (before, parse(base));
    let donor = (after, parse(donor));
    let repaired = converge_edge(&before, &donor, Some(&publications)).unwrap();
    assert_eq!(
        repaired.project().unwrap()["snapshots"]["host@1.0.0"],
        json!({"optionalDependencies":{"extra":"2.0.0"}})
    );
}

#[test]
fn sparse_and_dense_opaque_peer_assignments_preserve_ordinary_fallbacks() {
    use locksmith::WorkspaceConfig;
    use sha2::{Digest, Sha256};

    let runner = "12.29.0".parse().unwrap();
    let old_settings = json!({"peersSuffixMaxLength":4,"autoInstallPeers":false});
    let mut new_settings = old_settings.clone();
    new_settings["overrides"] = json!({"host>p00:prod":"2.0.0"});
    let before = WorkspaceConfig::from_pnpm_version(&old_settings, &runner).unwrap();
    let after = WorkspaceConfig::from_pnpm_version(&new_settings, &runner).unwrap();
    for (first_external, optional) in [(1, false), (14, false), (1, true), (14, true)] {
        let mut dependencies = json!({});
        let mut peers = json!({});
        let mut edges = json!({});
        let mut importers = json!({".":{"dependencies":{}}});
        let mut snapshots = json!({});
        let mut identity = Vec::new();
        for index in 0..15 {
            let name = format!("p{index:02}");
            let pin = if index >= first_external {
                "1.0.0"
            } else {
                "2.0.0"
            };
            dependencies[&name] = "2.0.0".into();
            peers[&name] = "*".into();
            edges[&name] = pin.into();
            snapshots[format!("{name}@{pin}")] = json!({});
            if index >= first_external {
                identity.push(format!("{name}@{pin}"));
                importers["."]["dependencies"][&name] = json!({"specifier":pin,"version":pin});
            }
        }
        let hash = format!("{:x}", Sha256::digest(identity.join(")(")));
        let version = format!("1.0.0({})", &hash[..32]);
        importers["."]["dependencies"]["host"] = json!({"specifier":"1.0.0","version":version});
        snapshots[format!("host@{version}")] = json!({"dependencies":edges});
        let mut doc = lock(importers, snapshots).project().unwrap().clone();
        doc["settings"]["peersSuffixMaxLength"] = 4.into();
        doc["packages"]["host@1.0.0"] =
            json!({"resolution":{"integrity":HOST_INTEGRITY},"peerDependencies":peers});
        let mut publication = json!({"name":"host","version":"1.0.0","dependencies":dependencies,"peerDependencies":peers,
            "dist":{"integrity":HOST_INTEGRITY,"tarball":"https://example.org/host.tgz"}});
        if optional {
            for name in peers.as_object().unwrap().keys() {
                publication["peerDependenciesMeta"][name] = json!({"optional":true});
            }
            doc["packages"]["host@1.0.0"]["peerDependenciesMeta"] =
                publication["peerDependenciesMeta"].clone();
        }
        let mut evidence = RegistryMetadata::default();
        evidence
            .insert(&host_manifest(), publication, "https://example.org/", false)
            .unwrap();
        let baseline = (before.clone(), parse(doc.clone()));
        doc["overrides"] = new_settings["overrides"].clone();
        let installed = (after.clone(), parse(doc.clone()));
        EdgeOutcome::Installed.check(
            "same native peer assignment",
            converge_edge(&baseline, &installed, Some(&evidence)),
            &installed.1,
        );
        let forged = format!("{:x}", Sha256::digest(b"p14@9.0.0"));
        let forged_version = format!("1.0.0({})", &forged[..32]);
        let body = doc["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove(&format!("host@{version}"))
            .unwrap();
        doc["snapshots"][format!("host@{forged_version}")] = body;
        doc["importers"]["."]["dependencies"]["host"]["version"] = forged_version.into();
        let corrupted = (after.clone(), parse(doc));
        EdgeOutcome::Reject.check(
            "unobserved peer assignment",
            converge_edge(&baseline, &corrupted, Some(&evidence)),
            &corrupted.1,
        );
    }
}

#[test]
fn opaque_aliased_releases_need_an_unambiguous_declaration_assignment() {
    use locksmith::WorkspaceConfig;
    use sha2::{Digest, Sha256};

    let runner = "12.29.0".parse().unwrap();
    let settings = json!({"peersSuffixMaxLength":4,"autoInstallPeers":false});
    let before = WorkspaceConfig::from_pnpm_version(&settings, &runner).unwrap();
    let rules = json!({"host>fallback:prod":"2.0.0"});
    let mut updated = settings;
    updated["overrides"] = rules.clone();
    let after = WorkspaceConfig::from_pnpm_version(&updated, &runner).unwrap();
    let digest = format!("{:x}", Sha256::digest("real@1.0.0)(real@2.0.0"));
    let version = format!("1.0.0({})", &digest[..32]);
    let host = format!("host@{version}");
    let mut registry = RegistryMetadata::default();
    registry.insert(&host_manifest(),json!({"name":"host","version":"1.0.0","dependencies":{"fallback":"2.0.0"},
        "peerDependencies":{"fallback":"*"},"dist":{"integrity":HOST_INTEGRITY,"tarball":"https://example.org/host.tgz"}}),
        "https://example.org/",false).unwrap();
    for (case, additional, expected) in [
        ("forced assignment", &[][..], EdgeOutcome::Installed),
        (
            "swappable releases",
            &[("alias-b", "1.0.0", None)][..],
            EdgeOutcome::Reject,
        ),
        (
            "same release in two contexts",
            &[
                ("alias-a", "1.0.0", Some("1.0.0")),
                ("alias-a", "1.0.0", Some("2.0.0")),
            ][..],
            EdgeOutcome::Installed,
        ),
        (
            "omitted alias matches after flattening",
            &[("alias-c", "1.0.0", Some("1.0.0"))][..],
            EdgeOutcome::Reject,
        ),
    ] {
        let mut dependencies = json!({"fallback":"2.0.0"});
        let mut snapshots = json!({"fallback@2.0.0":{}, "real@1.0.0":{}, "real@2.0.0":{}});
        let mut names = std::collections::BTreeSet::new();
        let offers = [
            ("alias-a", "1.0.0", None),
            ("alias-b", "2.0.0", None),
            ("alias-a", "2.0.0", None),
        ];
        for (index, &(alias, release, context)) in offers.iter().chain(additional).enumerate() {
            names.insert(alias);
            let child = format!("child-{index}");
            let pin = format!("1.0.0(real@{release})");
            let mut provider = format!("real@{release}");
            if let Some(context) = context {
                provider = format!("{provider}(other@{context})");
                snapshots[&provider] = json!({"dependencies":{"other":context}});
                snapshots[format!("other@{context}")] = json!({});
            }
            dependencies[&child] = json!(pin);
            snapshots[format!("{child}@{pin}")] = json!({"dependencies":{(alias):provider}});
        }
        snapshots[&host] = json!({"dependencies":dependencies,"transitivePeerDependencies":names});
        let mut doc = lock(
            json!({".":{"dependencies":{"host":{"specifier":"1","version":version}}}}),
            snapshots,
        )
        .project()
        .unwrap()
        .clone();
        doc["settings"]["peersSuffixMaxLength"] = 4.into();
        doc["settings"]["autoInstallPeers"] = false.into();
        doc["packages"]["host@1.0.0"] =
            json!({"resolution":{"integrity":HOST_INTEGRITY},"peerDependencies":{"fallback":"*"}});
        let base = (before.clone(), parse(doc.clone()));
        doc["overrides"] = rules.clone();
        let donor = (after.clone(), parse(doc));
        expected.check(
            case,
            converge_edge(&base, &donor, Some(&registry)),
            &donor.1,
        );
    }
}

#[test]
fn a_local_file_alias_needs_an_independent_consumer_scope_to_be_an_ordinary_fallback() {
    use locksmith::WorkspaceConfig;
    use sha2::{Digest, Sha256};

    let runner = "12.29.0".parse().unwrap();
    let file = "file:vendor/real.tgz";
    let archive = format!("real@{file}");
    let configure = |rule: &str, auto: bool, inherit: bool| {
        WorkspaceConfig::from_pnpm_version(
            &json!({"autoInstallPeers":auto,"resolvePeersFromWorkspaceRoot":inherit,
                    "peersSuffixMaxLength":4,"overrides":{(rule):file}}),
            &runner,
        )
        .unwrap()
    };
    let mut publication = RegistryMetadata::default();
    publication.insert(&host_manifest(),json!({"name":"host","version":"1.0.0","dependencies":{"other":"npm:real@2.0.0"},
        "peerDependencies":{"real":"*","other":"*"},"dist":{"integrity":HOST_INTEGRITY,"tarball":"https://example.org/host.tgz"}}),
        "https://example.org/",false).unwrap();
    for scenario in [
        "direct",
        "duplicate consumers with a workspace link",
        "supplied alias",
        "nested",
        "missing provider",
        "unknown digest",
        "unrelated importer",
        "other file provider",
        "inherited alias",
        "root alias outside scope",
        "optional edge",
        "automatic peers",
    ] {
        let digest = if scenario == "unknown digest" {
            "real@3.0.0"
        } else {
            "real@1.0.0"
        };
        let hash = format!("{:x}", Sha256::digest(digest));
        let version = format!("1.0.0({})", &hash[..32]);
        let host = format!("host@{version}");
        let mut doc = lock(
            json!({".":{"dependencies":{"host":{"specifier":"1","version":version},"real":{"specifier":"1","version":"1.0.0"}}}}),
            json!({(&host):{"dependencies":{"other":archive,"real":"1.0.0"}},"real@1.0.0":{},(&archive):{}}),
        ).project().unwrap().clone();
        doc["packages"]["host@1.0.0"] = json!({"resolution":{"integrity":HOST_INTEGRITY},"peerDependencies":{"real":"*","other":"*"}});
        doc["packages"][&archive] =
            json!({"version":"2.0.0","resolution":{"integrity":HOST_INTEGRITY,"tarball":file}});
        let auto = scenario == "automatic peers";
        doc["settings"]["autoInstallPeers"] = auto.into();
        doc["settings"]["peersSuffixMaxLength"] = 4.into();
        match scenario {
            "supplied alias" => {
                doc["importers"]["."]["dependencies"]["other"] =
                    json!({"specifier":file,"version":archive})
            }
            "nested" => {
                doc["importers"]["."]["dependencies"]["parent"] =
                    json!({"specifier":"1","version":"1.0.0"});
                doc["packages"]["parent@1.0.0"] =
                    json!({"resolution":{"integrity":HOST_INTEGRITY}});
                doc["snapshots"]["parent@1.0.0"] = json!({"dependencies":{"host":version}});
            }
            "missing provider" => {
                doc["importers"]["."]["dependencies"]
                    .as_object_mut()
                    .unwrap()
                    .remove("real");
            }
            "other file provider" => {
                doc["importers"]["."]["dependencies"]["another"] =
                    json!({"specifier":file,"version":archive});
            }
            "inherited alias" | "root alias outside scope" => {
                doc["importers"]["app"] = doc["importers"]["."].clone();
                doc["importers"]["."]["dependencies"]
                    .as_object_mut()
                    .unwrap()
                    .remove("host");
                doc["importers"]["."]["dependencies"]["other"] =
                    json!({"specifier":file,"version":archive});
            }
            "optional edge" => {
                let moved = doc["snapshots"][&host]["dependencies"]
                    .as_object_mut()
                    .unwrap()
                    .remove("other")
                    .unwrap();
                doc["snapshots"][&host]["optionalDependencies"] = json!({"other":moved});
            }
            "unrelated importer" => {
                doc["importers"]["app"] = json!({});
            }
            "duplicate consumers with a workspace link" => {
                doc["importers"]["."]["dependencies"]["host-alias"] =
                    json!({"specifier":"npm:host@1.0.0","version":host});
                doc["importers"]["."]["dependencies"]["local"] =
                    json!({"specifier":"link:local","version":"link:local"});
                doc["importers"]["local"] = json!({});
            }
            _ => {}
        }
        let mut baseline = doc.clone();
        baseline["overrides"] = json!({"host>other":file});
        doc["overrides"] = json!({"host>other:prod":file});
        let inherit = scenario != "root alias outside scope";
        let original = (configure("host>other", auto, inherit), parse(baseline));
        let donor = (configure("host>other:prod", auto, inherit), parse(doc));
        let expected = if matches!(
            scenario,
            "direct"
                | "unrelated importer"
                | "duplicate consumers with a workspace link"
                | "root alias outside scope"
        ) {
            EdgeOutcome::Installed
        } else {
            EdgeOutcome::Reject
        };
        expected.check(
            scenario,
            converge_edge(&original, &donor, Some(&publication)),
            &donor.1,
        );
    }
}

#[test]
fn a_registry_peer_can_outlive_an_unchanged_local_fallback() {
    use locksmith::WorkspaceConfig;
    use sha2::{Digest, Sha256};

    let runner = "12.29.0".parse().unwrap();
    let link = "link:vendor/real";
    let publish = |peer: serde_json::Value| {
        let mut publication = RegistryMetadata::default();
        publication
            .insert(
                &host_manifest(),
                json!({
                    "name":"host","version":"1.0.0","dependencies":{"other":"npm:real@2.0.0"},
                    "peerDependencies":peer,
                    "dist":{"integrity":HOST_INTEGRITY,"tarball":"https://example.org/host.tgz"}
                }),
                "https://example.org/",
                false,
            )
            .unwrap();
        publication
    };
    let peers = json!({"real":"*", "other":"*"});
    let publication = publish(peers.clone());
    let make = |selector: &str, spec: &str, reference: &str, identity: &str, auto: bool| {
        let digest = format!("{:x}", Sha256::digest(identity));
        let version = format!("1.0.0({})", &digest[..32]);
        let host = format!("host@{version}");
        let config =
            json!({"autoInstallPeers":auto,"peersSuffixMaxLength":4,"overrides":{(selector):spec}});
        let mut doc = lock(
            json!({".":{"dependencies":{"host":{"specifier":"1.0.0","version":version},"real":{"specifier":"1.0.0","version":"1.0.0"}}}}),
            json!({(&host):{"dependencies":{"other":reference, "real":"1.0.0"}},"real@1.0.0":{},"other@2.0.0":{}}),
        ).project().unwrap().clone();
        doc["packages"]["host@1.0.0"] =
            json!({"resolution":{"integrity":HOST_INTEGRITY},"peerDependencies":peers});
        doc["packages"]["other@2.0.0"]["resolution"]["integrity"] = HOST_INTEGRITY.into();
        if reference.starts_with("file:") {
            let artifact = format!("other@{reference}");
            doc["packages"][&artifact] = json!({"version":"2.0.0","resolution":{"integrity":HOST_INTEGRITY,"tarball":reference}});
            doc["snapshots"][artifact] = json!({});
        }
        doc["settings"] = json!({"autoInstallPeers":auto,"peersSuffixMaxLength":4});
        doc["overrides"] = config["overrides"].clone();
        (
            WorkspaceConfig::from_pnpm_version(&config, &runner).unwrap(),
            doc,
        )
    };
    // A from-scratch install supplies other as the registry package named other,
    // although its published ordinary fallback aliases real and resolves to a link.
    let tokens = "other@2.0.0)(real@1.0.0";
    let run = |base: &(WorkspaceConfig, serde_json::Value),
               donor: &(WorkspaceConfig, serde_json::Value),
               registry: &RegistryMetadata| {
        converge_edge(
            &(base.0.clone(), parse(base.1.clone())),
            &(donor.0.clone(), parse(donor.1.clone())),
            Some(registry),
        )
    };
    let base = make("host>other", "link:vendor/./real", "2.0.0", tokens, true);
    let donor = make("host>other:prod", link, "2.0.0", tokens, true);
    assert_eq!(
        run(&base, &donor, &publication).unwrap().project().unwrap(),
        &donor.1
    );
    let reject = |base: &(WorkspaceConfig, serde_json::Value),
                  donor: &(WorkspaceConfig, serde_json::Value)| {
        let result = run(base, donor, &publication);
        assert!(
            matches!(result, Err(LockfileError::ResolutionRequired { .. })),
            "baseline {:?}, donor {:?}, outcome {result:?}",
            base.1["overrides"],
            donor.1["snapshots"]
        );
    };
    reject(
        &make("host>other", "link:previous", "2.0.0", tokens, true),
        &donor,
    );
    reject(
        &base,
        &make(
            "host>other:prod",
            link,
            "2.0.0",
            "other@9.0.0)(real@1.0.0",
            true,
        ),
    );
    for (reference, identity, auto) in [
        ("2.0.0", tokens, false),
        ("link:wrong", "other@wrong)(real@1.0.0", true),
        ("file:other.tgz", "other@file+other.tgz)(real@1.0.0", true),
    ] {
        reject(
            &make("host>other", link, reference, identity, auto),
            &make("host>other:prod", link, reference, identity, auto),
        );
    }
    // A root-only declaration is irrelevant to the automatic provider of a
    // member whose installation does not inherit workspace root peers.
    let mut member = [base.clone(), donor.clone()];
    for (config, doc) in &mut member {
        config.resolution.workspace_root_peers = false;
        doc["importers"]["app"] = doc["importers"]["."].clone();
        let root = doc["importers"]["."]["dependencies"]
            .as_object_mut()
            .unwrap();
        root.remove("host");
        root.insert(
            "other".into(),
            json!({"specifier":"2.0.0","version":"2.0.0"}),
        );
    }
    assert_eq!(
        run(&member[0], &member[1], &publication)
            .unwrap()
            .project()
            .unwrap(),
        &member[1].1
    );

    let with_hook = |mut doc: serde_json::Value| {
        doc["pnpmfileChecksum"] = "hook".into();
        let settings = json!({
            "autoInstallPeers":true,
            "peersSuffixMaxLength":4,
            "overrides":doc["overrides"],
            "pnpmfileChecksum":"hook"
        });
        (
            WorkspaceConfig::from_pnpm_version(&settings, &runner).unwrap(),
            doc,
        )
    };
    reject(&with_hook(base.1.clone()), &with_hook(donor.1.clone()));
    let mut changed_release = donor.clone();
    changed_release.1["packages"]["other@2.0.0"]["resolution"]["integrity"] =
        "sha512-different".into();
    reject(&base, &changed_release);
    let without_peer = publish(json!({"real":"*"}));
    let mut ordinary_base = base.clone();
    let mut ordinary_donor = donor.clone();
    for doc in [&mut ordinary_base.1, &mut ordinary_donor.1] {
        doc["packages"]["host@1.0.0"]["peerDependencies"] = json!({"real":"*"});
    }
    assert!(run(&ordinary_base, &ordinary_donor, &without_peer).is_err());
    // The host digest can still match the historical peer even after its
    // importer selects a different release. Both artifacts remain available.
    let mut previous = make("host>other", link, "1.0.0", "other@1.0.0)(real@1.0.0", true);
    let mut stale = make(
        "host>other:prod",
        link,
        "1.0.0",
        "other@1.0.0)(real@1.0.0",
        true,
    );
    for ((_, doc), direct) in [(&mut previous, "1.0.0"), (&mut stale, "2.0.0")] {
        doc["importers"]["."]["dependencies"]["other"] =
            json!({"specifier":direct,"version":direct});
        doc["packages"]["other@1.0.0"] = json!({"resolution":{"integrity":HOST_INTEGRITY}});
        doc["snapshots"]["other@1.0.0"] = json!({});
    }
    let before_manifest = json!({"dependencies":{"host":"1.0.0","real":"1.0.0","other":"1.0.0"}});
    let after_manifest = json!({"dependencies":{"host":"1.0.0","real":"1.0.0","other":"2.0.0"}});
    let stale_result = converge(
        &parse(previous.1),
        &parse(stale.1),
        &[super::change(".", &before_manifest, &after_manifest)],
        locksmith::ConvergeOptions {
            baseline_configuration: Some(&previous.0),
            configuration: Some(&stale.0),
            registry: Some(&publication),
            ..Default::default()
        },
    );
    assert!(
        matches!(stale_result, Err(LockfileError::ResolutionRequired { .. })),
        "{stale_result:?}"
    );
    for automatic in [false, true] {
        let mut explicit = [
            make("host>other", link, "2.0.0", tokens, automatic),
            make("host>other:prod", link, "2.0.0", tokens, automatic),
        ];
        for (_, doc) in &mut explicit {
            doc["importers"]["."]["dependencies"]["other"] =
                json!({"specifier":"2.0.0","version":"2.0.0"});
            doc["importers"]["app"] = doc["importers"]["."].clone();
        }
        assert_eq!(
            run(&explicit[0], &explicit[1], &publication)
                .unwrap()
                .project()
                .unwrap(),
            &explicit[1].1
        );
        for situation in ["inherited", "aliased", "nested", "optional"] {
            let mut pair = explicit.clone();
            for (_, doc) in &mut pair {
                let importer = &mut doc["importers"]["app"];
                match situation {
                    "inherited" => {
                        importer["dependencies"]
                            .as_object_mut()
                            .unwrap()
                            .remove("other");
                    }
                    "aliased" => {
                        importer["dependencies"]["second-name"] =
                            json!({"specifier":"npm:other@2.0.0","version":"other@2.0.0"});
                    }
                    "nested" => {
                        let host = importer["dependencies"]["host"]["version"].clone();
                        importer["dependencies"]["parent"] =
                            json!({"specifier":"1.0.0","version":"1.0.0"});
                        doc["packages"]["parent@1.0.0"] =
                            json!({"resolution":{"integrity":HOST_INTEGRITY}});
                        doc["snapshots"]["parent@1.0.0"] = json!({"dependencies":{"host":host}});
                    }
                    "optional" => {
                        let provider = importer["dependencies"]
                            .as_object_mut()
                            .unwrap()
                            .remove("other")
                            .unwrap();
                        importer["optionalDependencies"]["other"] = provider;
                    }
                    _ => unreachable!(),
                }
            }
            reject(&pair[0], &pair[1]);
        }
    }
}

#[test]
fn a_matching_peer_suffix_cannot_change_the_published_alias_target() {
    let runner = "12.29.0".parse().unwrap();
    let before = locksmith::WorkspaceConfig::from_pnpm_version(&json!({}), &runner).unwrap();
    let rules = json!({"host>leaf:prod":"2.0.0"});
    let after = locksmith::WorkspaceConfig::from_pnpm_version(&json!({"overrides":rules}), &runner)
        .unwrap();
    let peers = json!({"leaf":"npm:actual@^2"});
    let mut publication = RegistryMetadata::default();
    publication
        .insert(
            &host_manifest(),
            json!({"name":"host","version":"1.0.0","peerDependencies":peers,"dist":{
                "integrity":HOST_INTEGRITY,"tarball":"https://example.org/host.tgz"
            }}),
            "https://example.org/",
            false,
        )
        .unwrap();

    for (target, direct, accepted) in [
        ("actual", "actual", true),
        ("other", "actual", false),
        ("other", "other", true),
    ] {
        let pin = format!("{target}@2.0.0");
        let direct_pin = format!("{direct}@2.0.0");
        let version = format!("1.0.0({pin})");
        let mut base = lock(
            json!({".":{"dependencies":{
                "host":{"specifier":"1.0.0","version":version},
                "leaf":{"specifier":format!("npm:{direct_pin}"),"version":direct_pin}
            }}}),
            {
                let mut snapshots =
                    json!({(format!("host@{version}")):{"dependencies":{"leaf":pin}},(&pin):{}});
                snapshots[&direct_pin] = json!({});
                snapshots
            },
        )
        .project()
        .unwrap()
        .clone();
        base["packages"]["host@1.0.0"] =
            json!({"resolution":{"integrity":HOST_INTEGRITY},"peerDependencies":peers});
        let mut donor = base.clone();
        donor["overrides"] = rules.clone();
        let baseline = (before.clone(), parse(base));
        let candidate = (after.clone(), parse(donor));
        let result = converge_edge(&baseline, &candidate, Some(&publication));
        if accepted {
            assert_eq!(result.unwrap().project(), candidate.1.project());
        } else {
            assert!(
                matches!(
                    &result,
                    Err(LockfileError::ResolutionRequired { message, .. })
                        if message == "recorded peer edge targets a different package than the published peer alias"
                ),
                "{result:?}"
            );
        }
    }
}

#[test]
fn skipped_publication_cannot_transfer_an_edge_between_different_parent_artifacts() {
    use locksmith::{ConvergeOptions, RegistryMetadata, WorkspaceConfig, converge};
    let rules = json!({"host>leaf:prod":"1.0.0"});
    let settings =
        json!({"packageExtensions":{"host":{"dependencies":{"leaf":"^1"}}},"overrides":rules});
    let config =
        WorkspaceConfig::from_pnpm_version(&settings, &"12.29.0".parse().unwrap()).unwrap();
    let input = |integrity: &str| {
        Lockfile::parse(&json!({
        "lockfileVersion":"9.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
        "overrides":rules,"packageExtensionsChecksum":"sha256-7h3c0FNBcVHnmglI5rGAy7PIOvJQqh6Zn0p0D/V1ynw=",
        "importers":{".":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "packages":{"host@1.0.0":{"resolution":{"integrity":integrity}},"leaf@1.0.0":{"resolution":{}}},
        "snapshots":{"host@1.0.0":{"dependencies":{"leaf":"1.0.0"}},"leaf@1.0.0":{}}
    }).to_string()).unwrap()
    };
    let base = input("sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=");
    let other = input("sha256-ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=");
    let mut registry = RegistryMetadata::default();
    registry.skip_manifest("host", "1.0.0");
    let options = ConvergeOptions {
        configuration: Some(&config),
        baseline_configuration: Some(&config),
        registry: Some(&registry),
        ..Default::default()
    };
    assert_eq!(
        converge(&base, &base, &[], options).unwrap().project(),
        base.project()
    );
    assert!(matches!(
        converge(&base, &other, &[], options),
        Err(LockfileError::ResolutionRequired { .. })
    ));
}

#[test]
fn rejects_a_malformed_published_dependency_group_when_deciding_an_extension() {
    let before = extension_edge("^1", "1.0.0", None);
    let after = extension_edge("^2", "3.0.0", None);
    let mut registry = RegistryMetadata::default();
    registry
        .insert(
            &host_manifest(),
            json!({
                "name":"host","version":"1.0.0","dependencies":{"extra":"^3"},
                "optionalDependencies":false,
                "dist":{"integrity":HOST_INTEGRITY,"tarball":"https://example.org/host.tgz"},
            }),
            "https://example.org/",
            false,
        )
        .unwrap();
    let result = converge_edge(&before, &after, Some(&registry));
    assert!(
        matches!(
            &result,
            Err(LockfileError::ResolutionRequired { path, .. })
                if path == &["host@1.0.0","optionalDependencies"]
        ),
        "{result:?}"
    );
}

#[test]
fn a_peer_named_patch_hash_remains_a_peer_in_hashed_and_patched_instances() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;

    let patch = "diff --git a/marker b/marker\nnew file mode 100644\n--- /dev/null\n+++ b/marker\n@@ -0,0 +1 @@\n+marker\n";
    let files = BTreeMap::from([("host.patch".to_owned(), patch.to_owned())]);
    let patch_hash = format!("{:x}", Sha256::digest(patch));
    let peers = json!({"fallback":"*", "left":"*", "patch_hash":"*"});
    let meta = json!({"fallback":{"optional":true}});
    let mut registry = RegistryMetadata::default();
    registry
        .insert(
            &host_manifest(),
            json!({
                "name":"host","version":"1.0.0","dependencies":{"fallback":"2.0.0"},
                "peerDependencies":peers, "peerDependenciesMeta":meta,
                "dist":{"integrity":HOST_INTEGRITY,"tarball":"https://example.org/host.tgz"}
            }),
            "https://example.org/",
            false,
        )
        .unwrap();
    let runner = "12.29.0".parse().unwrap();
    let rules = json!({"host>fallback:prod":"2.0.0"});
    for (patched, opaque) in [(false, true), (true, false), (true, true)] {
        // Both named providers can be aliases of the same published package.
        let (left, right, left_ref, right_ref, left_spec, right_spec) = if opaque {
            ("left", "patch_hash", "1.0.0", "2.0.0", "1.0.0", "2.0.0")
        } else {
            (
                "real",
                "real",
                "real@1.0.0",
                "real@2.0.0",
                "npm:real@1.0.0",
                "npm:real@2.0.0",
            )
        };
        let mut settings =
            json!({"autoInstallPeers":false,"peersSuffixMaxLength":if opaque {4} else {1000}});
        let patch_id = if patched {
            settings["patchedDependencies"] = json!({"host@1.0.0":"host.patch"});
            format!("(patch_hash={patch_hash})")
        } else {
            String::new()
        };
        let before = WorkspaceConfig::from_pnpm_version(&settings, &runner).unwrap();
        settings["overrides"] = rules.clone();
        let after = WorkspaceConfig::from_pnpm_version(&settings, &runner).unwrap();
        let options = ConvergeOptions {
            baseline_configuration: Some(&before),
            configuration: Some(&after),
            registry: Some(&registry),
            patches: Some(&files),
            ..Default::default()
        };
        // Explicit pnpm suffixes can describe an enclosing provider distinct
        // from an ordinary fallback. An opaque digest needs concrete evidence.
        for (claim, compatible) in [("2.0.0", true)]
            .into_iter()
            .chain(opaque.then_some(("3.0.0", false)))
        {
            let identity = format!("{left}@1.0.0)({right}@{claim}");
            let suffix = if opaque {
                format!("{:x}", Sha256::digest(identity))[..32].to_owned()
            } else {
                identity
            };
            let version = format!("1.0.0{patch_id}({suffix})");
            let full = format!("host@{version}");
            let mut doc = lock(json!({".":{"dependencies":{
                "host":{"specifier":"1.0.0","version":version},
                "left":{"specifier":left_spec,"version":left_ref},
                "patch_hash":{"specifier":right_spec,"version":right_ref}
            }}}),json!({
                (full):{"dependencies":{"fallback":"2.0.0","left":left_ref,"patch_hash":right_ref}},
                (format!("{left}@1.0.0")):{},(format!("{right}@2.0.0")):{},"fallback@2.0.0":{}
            })).project().unwrap().clone();
            doc["settings"]["autoInstallPeers"] = false.into();
            doc["settings"]["peersSuffixMaxLength"] = settings["peersSuffixMaxLength"].clone();
            doc["packages"]["host@1.0.0"] = json!({"resolution":{"integrity":HOST_INTEGRITY},
                "peerDependencies":peers,"peerDependenciesMeta":meta});
            if patched {
                doc["patchedDependencies"] = json!({"host@1.0.0":patch_hash});
            }
            let baseline = parse(doc.clone());
            doc["overrides"] = rules.clone();
            let installed = parse(doc);
            let outcome = converge(&baseline, &installed, &[], options);
            if compatible {
                assert_eq!(
                    outcome.unwrap().project(),
                    installed.project(),
                    "{patched} {opaque}"
                );
            } else {
                assert!(
                    matches!(outcome, Err(LockfileError::ResolutionRequired { .. })),
                    "{patched} {opaque}"
                );
            }
        }
    }
}
