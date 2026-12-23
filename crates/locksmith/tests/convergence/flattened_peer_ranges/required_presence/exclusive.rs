use super::super::v13_workspace;
use super::{
    ConvergeOptions, Lockfile, Value, WorkspaceConfig, change, converge, json, live_widget, parse,
    source,
};

fn new_feature(old_alias: Option<&str>) -> [(Value, Value); 2] {
    let (baseline, before) = source(false, "2.4.8");
    let (installed, after) = source(true, "2.4.14");
    let mut old = baseline.project().unwrap().clone();
    let old_entry = old["snapshots"]["entry@1.0.0"]["dependencies"]
        .as_object_mut()
        .unwrap();
    let bridge = old_entry.remove("bridge").unwrap();
    if let Some(alias) = old_alias {
        old_entry.insert(
            alias.to_owned(),
            format!("bridge@{}", bridge.as_str().unwrap()).into(),
        );
    }
    [(old, before), (installed.project().unwrap().clone(), after)]
}

fn converge_feature(
    [(base, before), (candidate, after)]: [(Value, Value); 2],
    settings: Value,
) -> Lockfile {
    let changes = [change(".", &before, &after)];
    let settings = WorkspaceConfig::from_pnpm(&settings).unwrap();
    let options = ConvergeOptions {
        configuration: Some(&settings),
        no_orphans: true,
        ..Default::default()
    };
    let base = parse(base);
    let output = converge(&base, &parse(candidate), &changes, options).unwrap();
    assert!(
        converge(&base, &output, &changes, options)
            .unwrap()
            .documents_equal(&output)
    );
    output
}

#[test]
fn a_new_dependency_of_the_upgraded_entry_keeps_its_required_module() {
    for alias in [None, Some("legacy")] {
        let output = converge_feature(new_feature(alias), json!({"dedupePeers":true}));
        assert_eq!(
            live_widget(&output).1,
            Some("2.4.14"),
            "previous alias {alias:?}"
        );
    }
}

#[test]
fn changing_the_entry_preserves_its_independently_retained_workspace_provider() {
    let mut inputs = new_feature(None);
    for ((doc, manifest), reference) in inputs.iter_mut().zip(["1.0.0", "1.0.0(engine@2.4.14)"]) {
        manifest["dependencies"]["widget"] = "1".into();
        doc["importers"]["."]["dependencies"]["widget"] =
            json!({"specifier":"1","version":reference});
    }
    let output = converge_feature(inputs, json!({"dedupePeers":true}));
    let direct = &output.project().unwrap()["importers"]["."]["dependencies"]["widget"]["version"];
    assert_eq!(direct, "1.0.0");
    assert_eq!(
        live_widget(&output).0,
        format!("widget@{}", direct.as_str().unwrap())
    );
}

#[test]
fn a_second_retained_path_to_the_same_bridge_keeps_its_binding() {
    let mut inputs = new_feature(None);
    for (doc, manifest) in &mut inputs {
        manifest["dependencies"]["mirror"] = "1.0.0".into();
        doc["importers"]["."]["dependencies"]["mirror"] =
            json!({"specifier":"1.0.0","version":"1.0.0"});
        doc["packages"]["mirror@1.0.0"] = json!({"resolution":{"integrity":"sha512-test"}});
        doc["snapshots"]["mirror@1.0.0"] =
            json!({"dependencies":{"bridge":"1.0.0(tag@1.0.0)(widget@1.0.0)"}});
    }
    let output = converge_feature(inputs, json!({"dedupePeers":true}));
    assert_eq!(live_widget(&output).1, None);
}

#[test]
fn an_existing_engine_and_an_optional_engine_follow_the_existing_choice() {
    let mut bound = new_feature(None);
    let key = "bridge@1.0.0(tag@1.0.0)(widget@1.0.0)";
    bound[0].0["snapshots"][key]["dependencies"]["widget"] = "1.0.0(engine@2.4.8)".into();
    let output = converge_feature(bound, json!({"dedupePeers":true}));
    assert_eq!(live_widget(&output).1, Some("2.4.8"));

    let mut optional = new_feature(None);
    for (doc, _) in &mut optional {
        doc["packages"]["widget@1.0.0"]["peerDependenciesMeta"] =
            json!({"engine":{"optional":true}});
    }
    let output = converge_feature(optional, json!({"dedupePeers":true}));
    assert_eq!(live_widget(&output).1, None);
}

#[test]
fn ignoring_a_missing_engine_and_allowing_its_version_have_distinct_effects() {
    for (rule, engine) in [
        (json!({"ignoreMissing":["engine"]}), None),
        (
            json!({"allowedVersions":{"widget@1>engine":"2.4.14"}}),
            Some("2.4.14"),
        ),
    ] {
        let output = converge_feature(
            new_feature(None),
            json!({"dedupePeers":true,"peerDependencyRules":rule}),
        );
        assert_eq!(live_widget(&output).1, engine);
    }
}

#[test]
fn a_feature_already_present_in_both_releases_preserves_the_old_bindings() {
    for changed_release in [false, true] {
        let mut inputs = new_feature(None);
        let old = &mut inputs[0].0;
        let bridge = "bridge@2.0.0(tag@1.0.0)(widget@1.0.0)";
        old["snapshots"]["entry@1.0.0"]["dependencies"]["bridge"] =
            bridge.trim_start_matches("bridge@").into();
        if changed_release {
            let before = old["snapshots"]
                .as_object_mut()
                .unwrap()
                .remove(bridge)
                .unwrap();
            let mut bridge_body = before;
            bridge_body["dependencies"]["widget"] = "2.0.0".into();
            let second = "2.0.0(tag@1.0.0)(widget@2.0.0)";
            old["snapshots"][format!("bridge@{second}")] = bridge_body;
            old["snapshots"]["entry@1.0.0"]["dependencies"]["bridge"] = second.into();
            old["packages"]["bridge@2.0.0"]["peerDependencies"]["widget"] = "2".into();
            old["packages"]["widget@2.0.0"] = json!({"resolution":{"integrity":"sha512-older-release"},"peerDependencies":{"engine":"2.4.8"}});
            old["snapshots"]["widget@2.0.0"] = json!({});
        } else {
            old["snapshots"][bridge]["dependencies"]["widget"] = "1.0.0".into();
        }
        let output = converge_feature(inputs, json!({"dedupePeers":true}));
        assert_eq!(
            live_widget(&output).1,
            None,
            "different release {changed_release}"
        );
    }
}

#[test]
fn linked_workspace_consumers_see_the_required_peer_on_their_upgraded_path() {
    let mut inputs = new_feature(None);
    for (doc, manifest) in &mut inputs {
        manifest["name"] = "app".into();
        manifest["dependencies"]["client"] = "workspace:*".into();
        doc["importers"]["."]["dependencies"]["client"] =
            json!({"specifier":"workspace:*","version":"link:apps/client"});
        doc["importers"]["apps/client"] =
            json!({"dependencies":{"app":{"specifier":"workspace:*","version":"link:../.."}}});
    }
    inputs[1].0["snapshots"]["entry@2.0.0"]["dependencies"]["external"] = "link:../external".into();
    let [(old, before), (new, after)] = inputs;
    let local = json!({"name":"client","version":"1.0.0","dependencies":{"app":"workspace:*"}});
    let config = WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
    let options = ConvergeOptions {
        configuration: Some(&config),
        no_orphans: true,
        ..Default::default()
    };
    let out = converge(
        &parse(old),
        &parse(new),
        &[
            change(".", &before, &after),
            change("apps/client", &local, &local),
        ],
        options,
    )
    .unwrap();
    assert_eq!(live_widget(&out).1, Some("2.4.14"));
    assert_eq!(
        out.project().unwrap()["snapshots"]["entry@2.0.0"]["dependencies"]["external"],
        "link:../external"
    );
}

#[test]
fn a_retained_sibling_from_an_older_release_preserves_its_shared_widget() {
    let mut inputs = new_feature(None);
    let pr = "1.0.0(tag@1.0.0)(widget@1.0.0)";
    for ((doc, manifest), v) in inputs.iter_mut().zip(["1.0.0", "1.1.0"]) {
        manifest["dependencies"]["mirror"] = "^1".into();
        doc["importers"]["."]["dependencies"]["mirror"] = json!({"specifier":"^1","version":v});
        doc["packages"][format!("mirror@{v}")] = json!({"resolution":{"integrity":"sha512-test"}});
        doc["snapshots"][format!("mirror@{v}")] = json!({"dependencies":{"bridge":pr}});
    }
    let output = converge_feature(inputs, json!({"dedupePeers":true}));
    assert_eq!(
        output.project().unwrap()["importers"]["."]["dependencies"]["mirror"]["version"],
        "1.0.0"
    );
    assert_eq!(live_widget(&output).1, None);
}

#[test]
fn a_new_feature_preserves_the_engine_encoded_by_a_hashed_widget() {
    use sha2::{Digest, Sha256};
    let mut inputs = new_feature(None);
    let doc = &mut inputs[1].0;
    let plain = "widget@1.0.0(engine@2.4.14)";
    let suffix = format!("{:x}", Sha256::digest("engine@2.4.14"));
    let hashed = format!("1.0.0({})", &suffix[..32]);
    let record = doc["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove(plain)
        .unwrap();
    doc["snapshots"][format!("widget@{hashed}")] = record;
    doc["snapshots"]["bridge@1.0.0(tag@1.0.0)(widget@1.0.0)"]["dependencies"]["widget"] =
        hashed.into();
    let out = converge_feature(inputs, json!({"dedupePeers":true}));
    assert_eq!(live_widget(&out).1, Some("2.4.14"));
}

#[test]
fn recovering_one_missing_peer_does_not_remove_another_required_module() {
    let mut inputs = new_feature(None);
    for (d, _) in &mut inputs {
        d["packages"]["widget@1.0.0"]["peerDependencies"]["channel"] = "1".into();
    }
    let base = &mut inputs[0].0;
    base["packages"]["channel@1.0.0"] = json!({"resolution":{"integrity":"sha512-channel"}});
    base["snapshots"]["channel@1.0.0"] = json!({});
    base["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("widget@1.0.0")
        .unwrap();
    base["snapshots"]["widget@1.0.0(channel@1.0.0)"] = json!({"dependencies":{"channel":"1.0.0"}});
    base["snapshots"]["bridge@1.0.0(tag@1.0.0)(widget@1.0.0)"]["dependencies"]["widget"] =
        "1.0.0(channel@1.0.0)".into();
    let out = converge_feature(inputs, json!({"dedupePeers":true}));
    let (widget, _) = live_widget(&out);
    assert_eq!(
        out.project().unwrap()["snapshots"][widget]["dependencies"]["channel"],
        "1.0.0"
    );
}

#[test]
fn an_adopted_widget_does_not_replace_the_shared_utilitys_portable_dependencies() {
    let mut inputs = new_feature(None);
    for ((d, m), stamp) in inputs.iter_mut().zip(["1.0.0", "2.0.0"]) {
        m["dependencies"]["utility"] = "1".into();
        d["importers"]["."]["dependencies"]["utility"] = json!({"specifier":"1","version":"1.0.0"});
        d["packages"]["utility@1.0.0"] = json!({"resolution":{"integrity":"sha512-utility"}});
        d["packages"][format!("stamp@{stamp}")] =
            json!({"resolution":{"integrity":"sha512-stamp"}});
        d["snapshots"]["utility@1.0.0"] = json!({"dependencies":{"stamp":stamp}});
        d["snapshots"][format!("stamp@{stamp}")] = json!({});
    }
    inputs[1].0["snapshots"]["engine@2.4.14"]["dependencies"] = json!({"utility":"1.0.0"});
    let out = converge_feature(inputs, json!({"dedupePeers":true}));
    let doc = out.project().unwrap();
    assert_eq!(
        doc["snapshots"]["utility@1.0.0"]["dependencies"]["stamp"],
        "1.0.0"
    );
}

#[test]
fn an_upgraded_v13_importer_preserves_a_new_direct_engine_binding() {
    let (mut old, before) = v13_workspace("1.0.0", "1.0.0", false, false, false);
    let (mut new, after) = v13_workspace("2.0.0", "2.0.0", false, false, false);
    old["packages"]["entry@1.0.0"]
        .as_object_mut()
        .unwrap()
        .remove("dependencies");
    old["packages"]["bridge@1.0.0"]["peerDependencies"]["widget"]["with"]
        .as_object_mut()
        .unwrap()
        .remove("engine");
    old["packages"]["widget@1.0.0"]["snapshots"][0]["peerDependencies"]
        .as_object_mut()
        .unwrap()
        .remove("engine");
    for doc in [&mut old, &mut new] {
        doc["packages"]["widget@1.0.0"]["peerDependencies"]["engine"] = "2.1.0".into();
        doc["packages"]["widget@1.0.0"]["snapshots"][0]["peerDependencies"]["bridge"]["version"] =
            "9.0.0".into();
        doc["packages"]["bridge@1.0.0"]["peerDependencies"]["widget"]["with"]["bridge"] =
            "9.0.0".into();
        doc["packages"]["bridge@9.0.0"] = json!({"integrity":"sha512-private-bridge"});
    }
    let b = parse(old);
    let c = parse(new);
    let out = converge(
        &b,
        &c,
        &[change(".", &before, &after)],
        ConvergeOptions {
            no_orphans: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(live_widget(&out).1, Some("2.0.0"));
}

#[test]
fn a_provider_with_an_unverified_transitive_peer_context_cannot_claim_the_missing_module() {
    use sha2::{Digest, Sha256};
    let mut inputs = new_feature(None);
    let doc = &mut inputs[1].0;
    let key = "widget@1.0.0(engine@2.4.14)";
    let digest = format!("{:x}", Sha256::digest("engine@2.4.14)(renderer@1.0.0"));
    let hashed = format!("1.0.0({})", &digest[..32]);
    let mut record = doc["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove(key)
        .unwrap();
    record["transitivePeerDependencies"] = json!(["renderer"]);
    doc["snapshots"][format!("widget@{hashed}")] = record;
    doc["snapshots"]["bridge@1.0.0(tag@1.0.0)(widget@1.0.0)"]["dependencies"]["widget"] =
        hashed.into();
    parse(doc.clone()).validate(Default::default()).unwrap();
    let out = converge_feature(inputs, json!({"dedupePeers":true}));
    assert_eq!(live_widget(&out).1, None);
}

#[test]
fn a_different_archived_artifact_cannot_attest_to_the_retained_callers_path() {
    let mut inputs = new_feature(None);
    for ((doc, manifest), v) in inputs.iter_mut().zip(["1.0.0", "1.1.0"]) {
        manifest["dependencies"]["mirror"] = "^1".into();
        doc["importers"]["."]["dependencies"]["mirror"] = json!({"specifier":"^1","version":v});
        doc["packages"][format!("mirror@{v}")] =
            json!({"resolution":{"integrity":"sha512-published"}});
        doc["snapshots"][format!("mirror@{v}")] =
            json!({"dependencies":{"bridge":"1.0.0(tag@1.0.0)(widget@1.0.0)"}});
    }
    let installed = &mut inputs[1].0;
    installed["packages"]["mirror@1.0.0"] = json!({"resolution":{"integrity":"sha512-other","tarball":"https://mirror.example/mirror-1.0.0.tgz"}});
    installed["snapshots"]["mirror@1.0.0"] = installed["snapshots"]["mirror@1.1.0"].clone();
    parse(installed.clone())
        .validate(Default::default())
        .unwrap();
    let output = converge_feature(inputs, json!({"dedupePeers":true}));
    let doc = output.project().unwrap();
    assert_eq!(
        doc["importers"]["."]["dependencies"]["mirror"]["version"],
        "1.0.0"
    );
    assert_eq!(
        doc["packages"]["mirror@1.0.0"]["resolution"]["integrity"],
        "sha512-published"
    );
    assert_eq!(live_widget(&output).1, None);
}

#[test]
fn an_independent_new_feature_keeps_its_binding_when_another_provider_must_be_retained() {
    let mut inputs = new_feature(None);
    let palette = "1.0.0(swatch@1.0.0)(tag@1.0.0)";
    for (i, (doc, m)) in inputs.iter_mut().enumerate() {
        let swatch = if i == 0 {
            "1.0.0"
        } else {
            "1.0.0(engine@2.4.14)"
        };
        doc["packages"]["palette@1.0.0"] = json!({"resolution":{"integrity":"sha512-palette"},"peerDependencies":{"tag":"1","swatch":"1"}});
        doc["packages"]["swatch@1.0.0"] = json!({"resolution":{"integrity":"sha512-swatch"},"peerDependencies":{"engine":"2.4.8"}});
        doc["snapshots"][format!("palette@{palette}")] =
            json!({"dependencies":{"swatch":swatch,"tag":"1.0.0"}});
        doc["snapshots"][format!("swatch@{swatch}")] = if i == 0 {
            json!({})
        } else {
            json!({"dependencies":{"engine":"2.4.14"}})
        };
        let parent = if i == 0 {
            "archive@1.0.0"
        } else {
            "entry@2.0.0"
        };
        doc["snapshots"][parent]["dependencies"]["palette"] = palette.into();
        doc["importers"]["."]["dependencies"]["swatch"] = json!({"specifier":"1","version":swatch});
        m["dependencies"]["swatch"] = "1".into();
    }
    let out = converge_feature(inputs, json!({"dedupePeers":true}));
    let doc = out.project().unwrap();
    assert_eq!(
        doc["snapshots"][format!("palette@{palette}")]["dependencies"]["swatch"],
        doc["importers"]["."]["dependencies"]["swatch"]["version"]
    );
    assert_eq!(live_widget(&out).1, Some("2.4.14"));
}

#[test]
fn every_supported_install_group_owns_its_reachable_shared_widget() {
    let pr = "1.0.0(tag@1.0.0)(widget@1.0.0)";
    for group in ["configDependencies", "packageManagerDependencies"] {
        let mut inputs = new_feature(None);
        for (doc, _) in &mut inputs {
            doc["importers"]["tools"] =
                json!({group:{"mirror":{"specifier":"1","version":"1.0.0"}}});
            doc["packages"]["mirror@1.0.0"] = json!({"resolution":{"integrity":"sha512-mirror"}});
            doc["snapshots"]["mirror@1.0.0"] = json!({"dependencies":{"bridge":pr}});
        }
        let out = converge_feature(inputs, json!({"dedupePeers":true}));
        assert_eq!(
            out.project().unwrap()["importers"]["tools"][group]["mirror"]["version"],
            "1.0.0"
        );
        assert_eq!(live_widget(&out).1, None, "{group}");
    }
}

#[test]
fn an_independent_consumers_link_to_the_publish_directory_is_an_owning_path() {
    let mut inputs = new_feature(None);
    for ((doc, m), v) in inputs.iter_mut().zip(["1.0.0", "1.1.0"]) {
        doc["importers"]["."]["publishDirectory"] = "dist".into();
        m["publishConfig"] = json!({"directory":"dist"});
        doc["importers"]["legacy"] =
            json!({"dependencies":{"mirror":{"version":v,"specifier":"^1"}}});
        doc["packages"][format!("mirror@{v}")] =
            json!({"resolution":{"integrity":"sha512-mirror"}});
        doc["snapshots"][format!("mirror@{v}")] = json!({"dependencies":{"app":"link:dist"}});
    }
    let out = converge_feature(inputs, json!({"dedupePeers":true}));
    let doc = out.project().unwrap();
    assert_eq!(
        doc["importers"]["legacy"]["dependencies"]["mirror"]["version"],
        "1.0.0"
    );
    assert_eq!(live_widget(&out).1, None);
}

#[test]
fn a_new_entry_keeps_the_engine_installed_for_its_nested_reader() {
    let before = json!({"dependencies":{"archive":"1.0.0","entry":"1.0.0","tag":"1.0.0"}});
    let after = json!({"dependencies":{"entry":"2.0.0","tag":"1.0.0"}});
    let changes = [change(".", &before, &after)];
    for (version, old, new) in [
        (
            "10.33.2",
            include_str!("../../../fixtures/new-entry-engine/10-base.yaml"),
            include_str!("../../../fixtures/new-entry-engine/10-upgrade.yaml"),
        ),
        (
            "12.30.1",
            include_str!("../../../fixtures/new-entry-engine/12-base.yaml"),
            include_str!("../../../fixtures/new-entry-engine/12-upgrade.yaml"),
        ),
    ] {
        // pnpm left the archive's incompatible engine peers unbound. The
        // upgraded entry introduces bridge and installs reader's exact engine.
        let base = Lockfile::parse(old).unwrap();
        let installed = Lockfile::parse(new).unwrap();
        let settings = WorkspaceConfig::from_pnpm_version(
            &json!({"dedupePeers":true,"autoInstallPeers":true}),
            &version.parse().unwrap(),
        )
        .unwrap();
        for no_orphans in [false, true] {
            let options = ConvergeOptions {
                configuration: Some(&settings),
                no_orphans,
                ..Default::default()
            };
            let result = converge(&base, &installed, &changes, options).unwrap();
            let rendered = Lockfile::parse(&result.to_yaml(Default::default()).unwrap()).unwrap();
            let (widget, _) = live_widget(&rendered);
            let doc = rendered.project().unwrap();
            let reader = doc["snapshots"][widget]["dependencies"]["reader"]
                .as_str()
                .unwrap();
            assert_eq!(
                doc["snapshots"][format!("reader@{reader}")]["dependencies"]["engine"],
                "2.4.8"
            );
            assert!(
                converge(&base, &rendered, &changes, options)
                    .unwrap()
                    .documents_equal(&rendered)
            );
        }
    }
}

#[test]
fn a_changed_registry_artifact_keeps_its_installed_metadata_and_engine() {
    let mut inputs = new_feature(None);
    inputs[0].0["packages"]["widget@1.0.0"]["resolution"] = json!({"tarball":"https://mirror.example/widget-1.0.0.tgz","integrity":"sha512-earlier-artifact"});
    let [(base, before), (native, after)] = inputs;
    let old = parse(base);
    let new = parse(native);
    old.validate(Default::default()).unwrap();
    new.validate(Default::default()).unwrap();
    let settings = WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
    let result = converge(
        &old,
        &new,
        &[change(".", &before, &after)],
        ConvergeOptions {
            configuration: Some(&settings),
            no_orphans: true,
            ..Default::default()
        },
    );
    let out = result.unwrap();
    assert_eq!(live_widget(&out).1, Some("2.4.14"));
    assert_eq!(
        out.project().unwrap()["packages"]["widget@1.0.0"]["resolution"],
        new.project().unwrap()["packages"]["widget@1.0.0"]["resolution"]
    );
}
