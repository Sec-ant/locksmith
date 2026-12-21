//! A shared parent's two ordinary children require different source choices.
mod declarations;
mod enclosing;
use super::{INTEGRITY, change, parse};
use locksmith::{ConvergeOptions, Lockfile, WorkspaceConfig, converge};
use serde_json::{Value, json};

pub(super) fn manifest(entry: &str) -> Value {
    json!({"dependencies":{"entry":entry,"steady":"1.0.0"}})
}

pub(super) fn workspace(entry: &str, engine: &str, checker: &str, checker_engine: &str) -> Value {
    let exact = |v: &str| json!({"specifier":v, "version":v});
    let immutable = json!({"resolution":{"integrity":INTEGRITY}});
    let mut doc = json!({
        "lockfileVersion":"9.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
        "importers":{".":{"dependencies":{"entry":exact(entry),"steady":exact("1.0.0")}}},
        "packages":{
            format!("entry@{entry}"):immutable, "steady@1.0.0":immutable, "shared@1.0.0":immutable,
            "tools@1.0.0":immutable, "reporter@1.0.0":immutable, format!("checker@{checker}"):immutable,
            "other@1.0.0":immutable, format!("engine@{engine}"):immutable, format!("engine@{checker_engine}"):immutable
        },
        "snapshots":{
            format!("entry@{entry}"):{"dependencies":{"shared":"1.0.0"}},
            "steady@1.0.0":{"dependencies":{"shared":"1.0.0"}},
            "shared@1.0.0":{"dependencies":{"tools":format!("1.0.0(engine@{engine})"),
                                          "other":format!("1.0.0(engine@{engine})")}},
            format!("tools@1.0.0(engine@{engine})"):{"dependencies":{
                "reporter":format!("1.0.0(engine@{engine})"),
                "checker":format!("{checker}(engine@{checker_engine})")
            }, "transitivePeerDependencies":["engine"]},
            format!("reporter@1.0.0(engine@{engine})"):{"dependencies":{"engine":engine}},
            format!("checker@{checker}(engine@{checker_engine})"):{"dependencies":{"engine":checker_engine}},
            format!("other@1.0.0(engine@{engine})"):{"dependencies":{"engine":engine}},
            format!("engine@{engine}"): {}, format!("engine@{checker_engine}"): {}
        }
    });
    doc["packages"]["reporter@1.0.0"]["peerDependencies"] = json!({"engine":"^2"});
    doc["packages"]["other@1.0.0"]["peerDependencies"] = json!({"engine":"^1"});
    doc["packages"][format!("checker@{checker}")]["peerDependencies"] =
        json!({"engine":if checker=="1.0.0" { "^3" } else { "^3 || ^4" }});
    doc
}

pub(super) fn run(before: &Value, after: &Value) -> Lockfile {
    let base = parse(before.clone());
    let installed = parse(after.clone());
    let old = manifest("1.0.0");
    let new = manifest("2.0.0");
    let changes = [change(".", &old, &new)];
    converge(
        &base,
        &installed,
        &changes,
        ConvergeOptions {
            configuration: Some(&WorkspaceConfig::default()),
            ..Default::default()
        },
    )
    .unwrap()
}

#[test]
fn adopt_the_child_that_keeps_a_previously_shared_peer_on_its_native_instance() {
    let base = workspace("1.0.0", "1.0.0", "1.0.0", "1.0.0");
    let installed = workspace("2.0.0", "2.0.0", "2.0.0", "2.0.0");
    let output = run(&base, &installed);
    let doc = output.project().unwrap();
    assert_eq!(
        doc["snapshots"]["shared@1.0.0"]["dependencies"],
        json!({
            "tools":"1.0.0(engine@2.0.0)", "other":"1.0.0(engine@1.0.0)"
        })
    );
    assert!(run(&base, doc).documents_equal(&output));

    let split = workspace("2.0.0", "2.0.0", "2.0.0", "1.0.0");
    let split_result = run(&base, &split);
    assert_eq!(
        split_result.project().unwrap()["snapshots"]["shared@1.0.0"]["dependencies"]["tools"],
        "1.0.0(engine@1.0.0)"
    );
}

#[test]
fn a_new_required_peer_failure_is_not_covered_by_a_siblings_improvement() {
    let base = workspace("1.0.0", "1.0.0", "1.0.0", "1.0.0");
    let mut installed = workspace("2.0.0", "2.0.0", "2.0.0", "2.0.0");
    installed["snapshots"]["checker@2.0.0(engine@2.0.0)"]["dependencies"]["extension"] =
        "1.0.0".into();
    installed["packages"]["extension@1.0.0"] =
        json!({"resolution":{"integrity":INTEGRITY},"peerDependencies":{"service":"^1"}});
    installed["snapshots"]["extension@1.0.0"] = json!({});
    let out = run(&base, &installed);
    assert_eq!(
        out.project().unwrap()["snapshots"]["shared@1.0.0"]["dependencies"]["tools"],
        "1.0.0(engine@1.0.0)"
    );
}

#[test]
fn a_new_branch_uses_the_engine_installed_by_its_own_parent() {
    let base = workspace("1.0.0", "1.0.0", "1.0.0", "1.0.0");
    for (provided, range, expected) in [
        ("1.0.0", "^1", "1.0.0(engine@2.0.0)"),
        ("2.0.0", "*", "1.0.0(engine@1.0.0)"),
        ("1.0.0", "^2", "1.0.0(engine@1.0.0)"),
        ("1.0.0", "stable", "1.0.0(engine@1.0.0)"),
    ] {
        let mut installed = workspace("2.0.0", "2.0.0", "2.0.0", "2.0.0");
        let checker = &mut installed["snapshots"]["checker@2.0.0(engine@2.0.0)"]["dependencies"];
        checker["extension"] = "1.0.0(service@1.0.0)".into();
        checker["service"] = provided.into();
        for version in ["1.0.0", provided] {
            installed["packages"][format!("service@{version}")] =
                json!({"resolution":{"integrity":INTEGRITY}});
            installed["snapshots"][format!("service@{version}")] = json!({});
        }
        installed["packages"]["extension@1.0.0"] = json!({"resolution":{"integrity":INTEGRITY},"peerDependencies":{"service":range,"lint":"*"},
                "peerDependenciesMeta":{"lint":{"optional":true}}});
        installed["snapshots"]["extension@1.0.0(service@1.0.0)"] =
            json!({"dependencies":{"service":"1.0.0"}});
        let out = run(&base, &installed);
        assert_eq!(
            out.project().unwrap()["snapshots"]["shared@1.0.0"]["dependencies"]["tools"],
            expected
        );
    }
}

#[test]
fn a_v13_below_reference_cannot_witness_a_second_direct_peer_consumer() {
    let wire = |entry: &str, engine: &str, checker: &str, below: bool| {
        let artifact = json!({"integrity":INTEGRITY});
        let mut packages = json!({
            format!("entry@{entry}"):{"integrity":INTEGRITY,"dependencies":{"shared":"1.0.0"}},
            "steady@1.0.0":{"integrity":INTEGRITY,"dependencies":{"shared":"1.0.0"}},
            "shared@1.0.0":{"integrity":INTEGRITY,"dependencies":{"tools":"1.0.0","other":"1.0.0"}},
            "tools@1.0.0":{"integrity":INTEGRITY,"dependencies":{"reporter":"1.0.0","checker":checker},
                "peerDependencies":{"mode":{"specifier":"*","version":engine}}},
            "reporter@1.0.0":{"integrity":INTEGRITY,"peerDependencies":{"engine":{"specifier":"^2","version":engine}}},
            "other@1.0.0":{"integrity":INTEGRITY,"peerDependencies":{"engine":{"specifier":"^1","version":engine}}},
            format!("checker@{checker}"):{"integrity":INTEGRITY,
                "peerDependencies":{"engine":{"specifier":if checker=="1.0.0" {"^3"}else{"^3 || ^4"},"version":engine}}},
            format!("engine@{engine}"):artifact,format!("mode@{engine}"):artifact
        });
        if checker == "2.0.0" {
            // The new release ships a child whose service is forwarded below
            // by its container and used directly by the nested reader.
            packages["checker@2.0.0"]["dependencies"] =
                json!({"extension":"1.0.0","service":"1.0.0"});
            packages["extension@1.0.0"] = json!({"integrity":INTEGRITY,"dependencies":{"reader":"1.0.0","service":"1.0.0"},
                "peerDependencies":{"service":{"specifier":"^1","version":"1.0.0","below":true}}});
            packages["reader@1.0.0"] = json!({"integrity":INTEGRITY,
                "peerDependencies":{"service":{"specifier":"^1","version":"1.0.0"}}});
            packages["service@1.0.0"] = artifact;
        }
        if below {
            let receiver = &mut packages[format!("checker@{checker}")];
            receiver["peerDependencies"]["engine"]["below"] = true.into();
            receiver["dependencies"]["engine"] = engine.into();
        }
        json!({"lockfileVersion":"13.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "projects":{".":manifest(entry)},"packages":packages})
    };
    let base = wire("1.0.0", "1.0.0", "1.0.0", false);
    for below in [false, true] {
        let installed = wire("2.0.0", "2.0.0", "2.0.0", below);
        let out = run(&base, &installed);
        let chosen = &out.project().unwrap()["snapshots"]["shared@1.0.0"]["dependencies"]["tools"];
        let expected = if below {
            "1.0.0(mode@1.0.0)"
        } else {
            "1.0.0(mode@2.0.0)"
        };
        assert_eq!(chosen, expected);
    }
}

#[test]
fn a_new_peer_of_an_existing_reader_keeps_its_concrete_supplier() {
    let receiver = "2.0.0(engine@2.0.0)(service@2.0.0)";
    for (local, baseline_parent, range, expected) in [
        (None, "1.0.0", "*", "1.0.0(engine@1.0.0)"),
        (Some("2.0.0"), "1.0.0", "*", "1.0.0(engine@2.0.0)"),
        (None, "2.0.0", "*", "1.0.0(engine@2.0.0)"),
        (Some("1.0.0"), "2.0.0", "*", "1.0.0(engine@1.0.0)"),
        (Some("2.0.0"), "1.0.0", "^3", "1.0.0(engine@1.0.0)"),
    ] {
        let mut base = workspace("1.0.0", "1.0.0", "1.0.0", "1.0.0");
        let mut native = workspace("2.0.0", "2.0.0", "2.0.0", "2.0.0");
        for (doc, version) in [(&mut base, baseline_parent), (&mut native, "2.0.0")] {
            doc["packages"][format!("service@{version}")] =
                json!({"resolution":{"integrity":INTEGRITY}});
            doc["snapshots"][format!("service@{version}")] = json!({});
            doc["snapshots"]["shared@1.0.0"]["dependencies"]["service"] = version.into();
        }
        let deps = &mut native["snapshots"]["tools@1.0.0(engine@2.0.0)"]["dependencies"];
        deps["checker"] = receiver.into();
        if let Some(pin) = local {
            deps["service"] = pin.into();
            native["packages"][format!("service@{pin}")] =
                json!({"resolution":{"integrity":INTEGRITY}});
            native["snapshots"][format!("service@{pin}")] = json!({});
            base["snapshots"]["tools@1.0.0(engine@1.0.0)"]["dependencies"]["service"] =
                baseline_parent.into();
        }
        native["packages"]["checker@2.0.0"]["peerDependencies"]["service"] = range.into();
        let mut checker = native["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove("checker@2.0.0(engine@2.0.0)")
            .unwrap();
        checker["dependencies"]["service"] = "2.0.0".into();
        native["snapshots"][format!("checker@{receiver}")] = checker;
        let out = run(&base, &native);
        let doc = out.project().unwrap();
        assert_eq!(
            doc["snapshots"]["shared@1.0.0"]["dependencies"]["tools"],
            expected
        );
        assert_eq!(
            doc["snapshots"]["shared@1.0.0"]["dependencies"]["service"],
            baseline_parent
        );
        assert!(run(&base, doc).documents_equal(&out));
    }
}
