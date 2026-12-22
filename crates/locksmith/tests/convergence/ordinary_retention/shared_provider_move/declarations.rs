use super::{INTEGRITY, run, workspace};
use serde_json::json;
use sha2::{Digest, Sha256};

#[test]
fn an_upgraded_reader_can_add_an_unbound_optional_peer() {
    let base = workspace("1.0.0", "1.0.0", "1.0.0", "1.0.0");
    for (optional, expected) in [
        (true, "1.0.0(engine@2.0.0)"),
        (false, "1.0.0(engine@1.0.0)"),
    ] {
        let mut installed = workspace("2.0.0", "2.0.0", "2.0.0", "2.0.0");
        let receiver = &mut installed["packages"]["checker@2.0.0"];
        receiver["peerDependencies"]["compiler"] = "^1".into();
        if optional {
            receiver["peerDependenciesMeta"]["compiler"] = json!({"optional":true});
        }
        let out = run(&base, &installed);
        assert_eq!(
            out.project().unwrap()["snapshots"]["shared@1.0.0"]["dependencies"]["tools"],
            expected
        );
    }
}

#[test]
fn a_reader_that_starts_shipping_its_former_peer_keeps_the_concrete_instance() {
    let mut base = workspace("1.0.0", "1.0.0", "1.0.0", "1.0.0");
    let old = "1.0.0(engine@1.0.0)(service@1.0.0)";
    base["packages"]["service@1.0.0"] = json!({"resolution":{"integrity":INTEGRITY}});
    base["snapshots"]["service@1.0.0"] = json!({});
    base["packages"]["checker@1.0.0"]["peerDependencies"]["service"] = "*".into();
    let mut checker = base["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("checker@1.0.0(engine@1.0.0)")
        .unwrap();
    checker["dependencies"]["service"] = "1.0.0".into();
    base["snapshots"][format!("checker@{old}")] = checker;
    base["snapshots"]["tools@1.0.0(engine@1.0.0)"]["dependencies"]["checker"] = old.into();
    for (service, expected) in [
        ("1.0.0", "1.0.0(engine@2.0.0)"),
        ("2.0.0", "1.0.0(engine@1.0.0)"),
    ] {
        let mut native = workspace("2.0.0", "2.0.0", "2.0.0", "2.0.0");
        native["packages"][format!("service@{service}")] =
            json!({"resolution":{"integrity":INTEGRITY}});
        native["snapshots"][format!("service@{service}")] = json!({});
        native["snapshots"]["checker@2.0.0(engine@2.0.0)"]["dependencies"]["service"] =
            service.into();
        let out = run(&base, &native);
        assert_eq!(
            out.project().unwrap()["snapshots"]["shared@1.0.0"]["dependencies"]["tools"],
            expected
        );
    }
}

#[test]
fn readable_and_hashed_peer_keys_identify_the_same_direct_reporters() {
    let source = |version| {
        let mut doc = workspace(version, version, version, version);
        let binding = format!("engine@{version}");
        // Both installations retain this peer while engine changes.
        doc["packages"]["stable@1.0.0"] = json!({"resolution":{"integrity":INTEGRITY}});
        doc["snapshots"]["stable@1.0.0"] = json!({});
        doc["packages"]["reporter@1.0.0"]["peerDependencies"]["stable"] = "^1".into();
        doc["snapshots"][format!("reporter@1.0.0({binding})")]["dependencies"]["stable"] =
            "1.0.0".into();
        let inputs = format!("{binding})(stable@1.0.0");
        let id = format!("{:x}", Sha256::digest(inputs.as_bytes()));
        let encoded = format!("1.0.0({})", &id[..32]);
        let body = doc["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove(&format!("reporter@1.0.0({binding})"))
            .unwrap();
        doc["snapshots"][format!("reporter@{encoded}")] = body;
        doc["snapshots"][format!("tools@1.0.0({binding})")]["dependencies"]["reporter"] =
            encoded.into();
        doc
    };
    let out = run(&source("1.0.0"), &source("2.0.0"));
    assert_eq!(
        out.project().unwrap()["snapshots"]["shared@1.0.0"]["dependencies"]["tools"],
        "1.0.0(engine@2.0.0)"
    );
}

#[test]
fn an_improved_range_needs_an_independent_consumer_for_the_provider_move() {
    let without_checker = |v| {
        let mut doc = workspace(v, v, v, v);
        doc["snapshots"][format!("tools@1.0.0(engine@{v})")]["dependencies"]
            .as_object_mut()
            .unwrap()
            .remove("checker");
        doc["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove(&format!("checker@{v}(engine@{v})"));
        doc["packages"]
            .as_object_mut()
            .unwrap()
            .remove(&format!("checker@{v}"));
        doc
    };
    let out = run(&without_checker("1.0.0"), &without_checker("2.0.0"));
    assert_eq!(
        out.project().unwrap()["snapshots"]["shared@1.0.0"]["dependencies"]["tools"],
        "1.0.0(engine@1.0.0)"
    );
}

#[test]
fn every_reader_that_shared_the_improved_provider_must_move_with_it() {
    let workspace_with_audit = |v| {
        let mut doc = workspace(v, v, v, v);
        doc["packages"]["audit@1.0.0"] = json!({"resolution":{"integrity":INTEGRITY},
            "peerDependencies":{"engine":"*"},"peerDependenciesMeta":{"engine":{"optional":true}}});
        doc["packages"]["engine@1.0.0"] = json!({"resolution":{"integrity":INTEGRITY}});
        doc["snapshots"]["engine@1.0.0"] = json!({});
        doc["snapshots"]["audit@1.0.0(engine@1.0.0)"] =
            json!({"optionalDependencies":{"engine":"1.0.0"}});
        doc["snapshots"][format!("tools@1.0.0(engine@{v})")]["dependencies"]["audit"] =
            "1.0.0(engine@1.0.0)".into();
        doc
    };
    let out = run(
        &workspace_with_audit("1.0.0"),
        &workspace_with_audit("2.0.0"),
    );
    assert_eq!(
        out.project().unwrap()["snapshots"]["shared@1.0.0"]["dependencies"]["tools"],
        "1.0.0(engine@1.0.0)"
    );
}

#[test]
fn a_shared_assignment_cannot_cross_an_unwitnessed_optional_child_of_the_same_release() {
    let mut base = workspace("1.0.0", "1.0.0", "1.0.0", "1.0.0");
    base["snapshots"]["tools@1.0.0(engine@1.0.0)"]["optionalDependencies"]["addon"] =
        "1.0.0".into();
    base["packages"]["addon@1.0.0"] = json!({"resolution":{"integrity":INTEGRITY}});
    base["snapshots"]["addon@1.0.0"] = json!({"optional":true});
    let native = workspace("2.0.0", "2.0.0", "2.0.0", "2.0.0");
    let out = run(&base, &native);
    assert_eq!(
        out.project().unwrap()["snapshots"]["shared@1.0.0"]["dependencies"]["tools"],
        "1.0.0(engine@1.0.0)"
    );
}

#[test]
fn agreeing_aliases_can_supply_a_peer_but_disagreeing_aliases_cannot() {
    let aliased = |engine: &str, second: &str| {
        let mut doc = workspace(engine, engine, engine, engine);
        doc["packages"][format!("engine@{second}")] = json!({"resolution":{"integrity":INTEGRITY}});
        doc["snapshots"][format!("engine@{second}")] = json!({});
        let deps = &mut doc["snapshots"][format!("tools@1.0.0(engine@{engine})")]["dependencies"];
        deps["compiler"] = format!("engine@{engine}").into();
        deps["runtime"] = format!("engine@{second}").into();
        doc
    };
    let old = aliased("1.0.0", "1.0.0");
    for (second, expected) in [
        ("2.0.0", "1.0.0(engine@2.0.0)"),
        ("1.0.0", "1.0.0(engine@1.0.0)"),
    ] {
        let out = run(&old, &aliased("2.0.0", second));
        assert_eq!(
            out.project().unwrap()["snapshots"]["shared@1.0.0"]["dependencies"]["tools"],
            expected
        );
    }
}

#[test]
fn a_readable_peer_token_does_not_override_a_different_installed_dependency_edge() {
    let base = workspace("1.0.0", "1.0.0", "1.0.0", "1.0.0");
    let mut installed = workspace("2.0.0", "2.0.0", "2.0.0", "2.0.0");
    installed["packages"]["engine@1.0.0"] = json!({"resolution":{"integrity":INTEGRITY}});
    installed["snapshots"]["engine@1.0.0"] = json!({});
    installed["snapshots"]["reporter@1.0.0(engine@2.0.0)"]["dependencies"]["engine"] =
        "1.0.0".into();
    let output = run(&base, &installed);
    assert_eq!(
        output.project().unwrap()["snapshots"]["shared@1.0.0"]["dependencies"]["tools"],
        "1.0.0(engine@1.0.0)"
    );
}

#[test]
fn an_unverified_artifact_cannot_establish_a_shared_peer_assignment() {
    for key in [
        "tools@1.0.0",
        "checker@2.0.0",
        "engine@2.0.0",
        "addon@1.0.0",
    ] {
        let mut old = workspace("1.0.0", "1.0.0", "1.0.0", "1.0.0");
        let mut native = workspace("2.0.0", "2.0.0", "2.0.0", "2.0.0");
        native["packages"]["addon@1.0.0"] = json!({"resolution":{"integrity":INTEGRITY}});
        native["snapshots"]["addon@1.0.0"] = json!({});
        native["snapshots"]["checker@2.0.0(engine@2.0.0)"]["dependencies"]["addon"] =
            "1.0.0".into();
        let (name, version) = key.split_once('@').unwrap();
        for doc in [&mut old, &mut native] {
            if let Some(record) = doc["packages"].get_mut(key) {
                record["resolution"] = json!({"tarball":format!("https://registry.npmjs.org/{name}/-/{name}-{version}.tgz")});
            }
        }
        let out = run(&old, &native);
        assert_eq!(
            out.project().unwrap()["snapshots"]["shared@1.0.0"]["dependencies"]["tools"],
            "1.0.0(engine@1.0.0)",
            "{key}"
        );
    }
}

#[test]
fn a_native_peer_pin_is_not_evidence_for_a_different_assembled_body_with_the_same_key() {
    let mut old = workspace("1.0.0", "1.0.0", "1.0.0", "1.0.0");
    let mut native = workspace("2.0.0", "2.0.0", "2.0.0", "2.0.0");
    for (doc, mode) in [(&mut old, "1.0.0"), (&mut native, "2.0.0")] {
        let engine = format!("2.0.0(mode@{mode})");
        doc["packages"]["engine@2.0.0"] =
            json!({"resolution":{"integrity":INTEGRITY},"peerDependencies":{"mode":"*"}});
        doc["packages"][format!("mode@{mode}")] = json!({"resolution":{"integrity":INTEGRITY}});
        doc["snapshots"][format!("mode@{mode}")] = json!({});
        doc["snapshots"][format!("engine@{engine}")] =
            json!({"dependencies":{"mode":mode,"reporter":"1.0.0(engine@2.0.0)"}});
        doc["snapshots"]["reporter@1.0.0(engine@2.0.0)"] =
            json!({"dependencies":{"engine":engine}});
        doc["importers"]["archive"] =
            json!({"dependencies":{"reporter":{"specifier":"^1","version":"1.0.0(engine@2.0.0)"}}});
        if mode == "2.0.0" {
            doc["snapshots"]
                .as_object_mut()
                .unwrap()
                .remove("engine@2.0.0");
            for key in ["other@1.0.0(engine@2.0.0)", "checker@2.0.0(engine@2.0.0)"] {
                doc["snapshots"][key]["dependencies"]["engine"] = engine.as_str().into();
            }
        }
    }
    let out = run(&old, &native);
    assert_eq!(
        out.project().unwrap()["snapshots"]["shared@1.0.0"]["dependencies"]["tools"],
        "1.0.0(engine@1.0.0)"
    );
}

#[test]
fn a_workspace_link_may_be_unrelated_but_cannot_prove_a_registry_peer_assignment() {
    for (alias, expected) in [
        ("locale", "1.0.0(engine@2.0.0)"),
        ("engine", "1.0.0(engine@1.0.0)"),
    ] {
        let with_link = |version| {
            let mut doc = workspace(version, version, version, version);
            doc["importers"]["linked"] = json!({});
            doc["snapshots"][format!("tools@1.0.0(engine@{version})")]["dependencies"][alias] =
                "link:linked".into();
            doc
        };
        let output = run(&with_link("1.0.0"), &with_link("2.0.0"));
        assert_eq!(
            output.project().unwrap()["snapshots"]["shared@1.0.0"]["dependencies"]["tools"],
            expected
        );
    }
}

#[test]
fn another_package_with_a_matching_version_cannot_fix_a_named_peer() {
    let base = workspace("1.0.0", "1.0.0", "1.0.0", "1.0.0");
    let mut native = workspace("2.0.0", "2.0.0", "2.0.0", "2.0.0");
    native["packages"]["alternate@2.0.0"] = json!({"resolution":{"integrity":INTEGRITY}});
    native["snapshots"]["alternate@2.0.0"] = json!({});
    let mut reporter = native["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("reporter@1.0.0(engine@2.0.0)")
        .unwrap();
    reporter["dependencies"]["engine"] = "alternate@2.0.0".into();
    native["snapshots"]["reporter@1.0.0(alternate@2.0.0)"] = reporter;
    native["snapshots"]["tools@1.0.0(engine@2.0.0)"]["dependencies"]["reporter"] =
        "1.0.0(alternate@2.0.0)".into();
    let out = run(&base, &native);
    assert_eq!(
        out.project().unwrap()["snapshots"]["shared@1.0.0"]["dependencies"]["tools"],
        "1.0.0(engine@1.0.0)"
    );
}

#[test]
fn a_new_branch_cannot_use_the_native_peer_pin_from_another_body_of_its_flat_key() {
    let mut base = workspace("1.0.0", "1.0.0", "1.0.0", "1.0.0");
    let mut native = workspace("2.0.0", "2.0.0", "2.0.0", "2.0.0");
    let addon = "1.0.0(service@1.0.0)";
    for (doc, mode) in [(&mut base, "1.0.0"), (&mut native, "2.0.0")] {
        let service = format!("1.0.0(mode@{mode})");
        doc["packages"][format!("mode@{mode}")] = json!({"resolution":{"integrity":INTEGRITY}});
        doc["snapshots"][format!("mode@{mode}")] = json!({});
        doc["packages"]["service@1.0.0"] =
            json!({"resolution":{"integrity":INTEGRITY},"peerDependencies":{"mode":"*"}});
        doc["snapshots"][format!("service@{service}")] =
            json!({"dependencies":{"mode":mode,"addon":addon}});
        doc["packages"]["addon@1.0.0"] =
            json!({"resolution":{"integrity":INTEGRITY},"peerDependencies":{"service":"1"}});
        doc["snapshots"][format!("addon@{addon}")] = json!({"dependencies":{"service":service}});
        doc["importers"]["archive"] =
            json!({"dependencies":{"addon":{"specifier":"1","version":addon}}});
    }
    let checker = &mut native["snapshots"]["checker@2.0.0(engine@2.0.0)"]["dependencies"];
    checker["addon"] = addon.into();
    checker["service"] = "1.0.0(mode@2.0.0)".into();
    let out = run(&base, &native);
    assert_eq!(
        out.project().unwrap()["snapshots"]["shared@1.0.0"]["dependencies"]["tools"],
        "1.0.0(engine@1.0.0)"
    );
}

#[test]
fn an_independently_supplied_branch_keeps_its_provider_while_another_group_moves() {
    let source = |version: &str, stable_range: &str| {
        let mut doc = workspace(version, version, version, version);
        let tools = format!("tools@1.0.0(engine@{version})");
        doc["snapshots"][&tools]["dependencies"]["archive"] = "1.0.0".into();
        for key in ["archive@1.0.0", "engine@3.0.0", "stable@1.0.0"] {
            doc["packages"][key] = json!({"resolution":{"integrity":INTEGRITY}});
            doc["snapshots"][key] = json!({});
        }
        doc["snapshots"]["archive@1.0.0"] =
            json!({"dependencies":{"engine":"3.0.0","checker":"3.0.0(engine@3.0.0)"}});
        doc["packages"]["checker@3.0.0"] =
            json!({"resolution":{"integrity":INTEGRITY},"peerDependencies":{"engine":"^3"}});
        doc["snapshots"]["checker@3.0.0(engine@3.0.0)"] =
            json!({"dependencies":{"engine":"3.0.0"}});
        let key = format!("checker@{version}(engine@{version})");
        let mut body = doc["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove(&key)
            .unwrap();
        body["dependencies"]["stable"] = "1.0.0".into();
        if version == "1.0.0" {
            doc["packages"]["legacy@1.0.0"] = json!({"resolution":{"integrity":INTEGRITY}});
            doc["snapshots"]["legacy@1.0.0"] = json!({});
            body["dependencies"]["legacy"] = "1.0.0".into();
        }
        let pin = format!("{version}(engine@{version})(stable@1.0.0)");
        doc["packages"][format!("checker@{version}")]["peerDependencies"]["stable"] =
            stable_range.into();
        doc["snapshots"][format!("checker@{pin}")] = body;
        doc["snapshots"][&tools]["dependencies"]["checker"] = pin.into();
        doc
    };
    let out = run(&source("1.0.0", "^1"), &source("2.0.0", ">=1"));
    let doc = out.project().unwrap();
    assert_eq!(
        doc["snapshots"]["shared@1.0.0"]["dependencies"]["tools"],
        "1.0.0(engine@2.0.0)"
    );
    assert_eq!(
        doc["snapshots"]["archive@1.0.0"]["dependencies"]["engine"],
        "3.0.0"
    );
    assert_eq!(
        doc["snapshots"]["checker@3.0.0(engine@3.0.0)"]["dependencies"]["engine"],
        "3.0.0"
    );
}

#[test]
fn an_aliased_peer_only_credits_the_declared_provider() {
    let input = |version: &str, target: &str| {
        let mut doc = workspace(version, version, version, version);
        for (reader, release, range) in [("reporter", "1.0.0", "^2"), ("checker", version, "^3")] {
            let key = format!("{reader}@{release}");
            doc["packages"][&key]["peerDependencies"] =
                json!({"runtime":format!("npm:{target}@{range}")});
            doc["snapshots"][format!("{key}(engine@{version})")]["dependencies"] =
                json!({"runtime":format!("engine@{version}")});
        }
        super::parse(doc)
    };
    let config =
        locksmith::WorkspaceConfig::from_pnpm_version(&json!({}), &"11.28.12".parse().unwrap())
            .unwrap();
    let before = super::manifest("1.0.0");
    let after = super::manifest("2.0.0");
    for (target, engine) in [("engine", "2.0.0"), ("unrelated", "1.0.0")] {
        let lock = locksmith::converge(
            &input("1.0.0", target),
            &input("2.0.0", target),
            &[super::change(".", &before, &after)],
            locksmith::ConvergeOptions {
                configuration: Some(&config),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            lock.project().unwrap()["snapshots"]["shared@1.0.0"]["dependencies"]["tools"],
            format!("1.0.0(engine@{engine})")
        );
    }
}

#[test]
fn repairing_an_engine_peer_keeps_the_platforms_supported_by_a_required_checker() {
    let base = workspace("1.0.0", "1.0.0", "1.0.0", "1.0.0");
    let mut installed = workspace("2.0.0", "2.0.0", "2.0.0", "2.0.0");
    installed["packages"]["checker@2.0.0"]["os"] = json!(["linux"]);
    let output = run(&base, &installed);
    let tools = &output.project().unwrap()["snapshots"]["shared@1.0.0"]["dependencies"]["tools"];
    assert_eq!(tools, "1.0.0(engine@1.0.0)");
}

#[test]
fn a_shared_checker_can_require_a_newer_node_only_when_the_owner_supports_it() {
    let base = super::parse(workspace("1.0.0", "1.0.0", "1.0.0", "1.0.0"));
    let mut native = workspace("2.0.0", "2.0.0", "2.0.0", "2.0.0");
    native["packages"]["checker@2.0.0"]["engines"] = json!({"node":">=20"});
    let installed = super::parse(native);
    for (node, expected) in [
        (">=18", "1.0.0(engine@1.0.0)"),
        (">=20", "1.0.0(engine@2.0.0)"),
    ] {
        let [before, after] = ["1.0.0", "2.0.0"].map(|version| {
            let mut manifest = super::manifest(version);
            manifest["engines"] = json!({"node":node});
            manifest
        });
        let result = locksmith::converge(
            &base,
            &installed,
            &[super::change(".", &before, &after)],
            Default::default(),
        )
        .unwrap();
        assert_eq!(
            result.project().unwrap()["snapshots"]["shared@1.0.0"]["dependencies"]["tools"],
            expected
        );
    }
}
