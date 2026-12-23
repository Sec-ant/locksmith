use super::super::{change, lock, parse};
use locksmith::{ConvergeOptions, Lockfile, WorkspaceConfig, converge};
use serde_json::{Value, json};

// Suite provides alpha to helper. Helper's ordinary child probe can inherit
// the same host as alpha, or pin its own host while still inheriting mode.
fn workspace(flat: bool, peer_host: bool, feature_mode: Option<&str>) -> Lockfile {
    let probe = |host, mode| {
        if peer_host {
            format!("1.0.0(host@{host})(mode@{mode})")
        } else {
            format!("1.0.0(mode@{mode})")
        }
    };
    let mut projects = json!({
        ".":{}, "feature":{}, "guard":{"dependencies":{"host":{"specifier":"2.0.0","version":"2.0.0"}}},
        "stable":{"dependencies":{
            "alpha":{"specifier":"1.0.0","version":"1.0.0(host@1.0.0)"},"probe":{"specifier":"1.0.0","version":probe("1.0.0","3.0.0")},
            "host":{"specifier":"1.0.0","version":"1.0.0"},"mode":{"specifier":"3.0.0","version":"3.0.0"}
        }}
    });
    let mut records = json!({
        "host@1.0.0":{},"host@2.0.0":{},"mode@3.0.0":{},
        "alpha@1.0.0(host@1.0.0)":{"dependencies":{"host":"1.0.0"}},
        format!("probe@{}",probe("1.0.0","3.0.0")):{"dependencies":{"host":if peer_host {"1.0.0"} else {"2.0.0"},"mode":"3.0.0"}}
    });
    if let Some(mode) = feature_mode {
        let alpha = "1.0.0(host@2.0.0)";
        let alpha_peer = if flat { "1.0.0" } else { alpha };
        let inherited_host = if peer_host { "(host@2.0.0)" } else { "" };
        let helper = format!("1.0.0(alpha@{alpha_peer}){inherited_host}(mode@{mode})");
        let probe = probe("2.0.0", mode);
        projects["feature"]["dependencies"] =
            json!({"suite":{"specifier":"1.0.0","version":alpha}});
        records[format!("mode@{mode}")] = json!({});
        records[format!("alpha@{alpha}")] = json!({"dependencies":{"host":"2.0.0"}});
        records[format!("probe@{probe}")] = json!({"dependencies":{"host":"2.0.0","mode":mode}});
        records[format!("helper@{helper}")] = json!({"dependencies":{"alpha":alpha,"probe":probe},
            "transitivePeerDependencies":if peer_host {json!(["host","mode"])} else {json!(["mode"])}});
        records[format!("suite@{alpha}")] = json!({"dependencies":{"adapter":format!("alpha@{alpha}"),"alpha":alpha,"helper":helper,"mode":mode},
            "transitivePeerDependencies":["addon","host"]});
    }
    let mut doc = lock(projects, records).project().unwrap().clone();
    doc["settings"] = json!({"autoInstallPeers":true,"excludeLinksFromLockfile":false});
    if flat {
        doc["settings"]["dedupePeers"] = true.into();
    }
    doc["packages"]["alpha@1.0.0"]["peerDependencies"] = json!({"host":"*"});
    doc["packages"]["probe@1.0.0"]["peerDependencies"] = json!({"mode":"*"});
    if peer_host {
        doc["packages"]["probe@1.0.0"]["peerDependencies"]["host"] = "*".into();
    }
    if feature_mode.is_some() {
        let helper = &mut doc["packages"]["helper@1.0.0"];
        helper["peerDependencies"] = json!({"addon":"*","alpha":"*"});
        helper["peerDependenciesMeta"] = json!({"addon":{"optional":true}});
    }
    parse(doc)
}

#[test]
fn reusing_a_sibling_provider_preserves_the_other_peers_of_a_grandchild() {
    for flat in [false, true] {
        let config = WorkspaceConfig::from_pnpm_version(
            &json!({"dedupePeers":flat}),
            &"12.29.0".parse().unwrap(),
        )
        .unwrap();
        for peer_host in [false, true] {
            let base = workspace(flat, peer_host, None);
            for mode in ["3.0.0", "4.0.0"] {
                let installed = workspace(flat, peer_host, Some(mode));
                let before = json!({});
                let after = json!({"dependencies":{"suite":"1.0.0"}});
                let result = converge(
                    &base,
                    &installed,
                    &[change("feature", &before, &after)],
                    ConvergeOptions {
                        configuration: Some(&config),
                        ..Default::default()
                    },
                )
                .unwrap();
                result.validate(Default::default()).unwrap();
                let doc = result.project().unwrap();
                let snapshot = |name: &str, version: &Value| {
                    &doc["snapshots"][format!("{name}@{}", version.as_str().unwrap())]
                };
                let suite = &snapshot(
                    "suite",
                    &doc["importers"]["feature"]["dependencies"]["suite"]["version"],
                )["dependencies"];
                let alpha = &snapshot("alpha", &suite["alpha"])["dependencies"];
                let helper = snapshot("helper", &suite["helper"]);
                let probe = &snapshot("probe", &helper["dependencies"]["probe"])["dependencies"];
                assert_eq!(
                    helper["dependencies"]["alpha"],
                    suite["alpha"].as_str().unwrap()
                );
                assert_eq!(
                    suite["adapter"],
                    format!("alpha@{}", suite["alpha"].as_str().unwrap())
                );
                assert!(helper["optionalDependencies"].get("addon").is_none());
                assert_eq!(probe["mode"], mode);
                if peer_host {
                    assert_eq!(probe["host"], alpha["host"].as_str().unwrap());
                } else {
                    assert_eq!(probe["host"], "2.0.0");
                    if !flat {
                        assert_eq!(alpha["host"], "1.0.0");
                    }
                }
                assert_eq!(
                    doc["importers"]["stable"],
                    base.project().unwrap()["importers"]["stable"]
                );
            }
        }
    }
}

#[test]
fn a_full_reference_and_a_shorthand_reference_supply_the_same_sibling_peer() {
    let base = workspace(false, false, None);
    let native = workspace(false, false, Some("4.0.0"));
    let before = json!({});
    let after = json!({"dependencies":{"suite":"1.0.0"}});
    let changes = [change("feature", &before, &after)];
    let mut full = native.project().unwrap().clone();
    let helper = full["snapshots"]["suite@1.0.0(host@2.0.0)"]["dependencies"]["helper"]
        .as_str()
        .unwrap();
    let key = format!("helper@{helper}");
    full["snapshots"][key]["dependencies"]["alpha"] = "alpha@1.0.0(host@2.0.0)".into();
    full["snapshots"]["alpha@1.0.0(host@2.0.0)"]["dependencies"]["host"] = "host@2.0.0".into();
    let full = parse(full);
    full.validate(Default::default()).unwrap();

    let short = converge(&base, &native, &changes, Default::default()).unwrap();
    let full = converge(&base, &full, &changes, Default::default()).unwrap();
    assert_eq!(
        short.project().unwrap()["importers"]["feature"]["dependencies"]["suite"]["version"],
        "1.0.0(host@1.0.0)"
    );
    assert!(full.documents_equal(&short));
}

#[test]
fn a_hook_install_must_witness_the_concrete_sibling_copy() {
    use locksmith::{FileRoots, converge_in_with_read_package};
    let base =
        Lockfile::parse(include_str!("../../fixtures/scoped-sibling-hook/base.yaml")).unwrap();
    let fresh = Lockfile::parse(include_str!(
        "../../fixtures/scoped-sibling-hook/donor.yaml"
    ))
    .unwrap();
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"pnpmfileChecksum":base.project().unwrap()["pnpmfileChecksum"]}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    let before = json!({});
    let after = json!({"dependencies":{"suite":"1.0.0"}});
    // An incremental pnpm install retained tools' suite@0.5. Its lock differs
    // from a fresh install by this importer and two snapshots.
    let mut incremental = fresh.project().unwrap().clone();
    incremental["importers"]["tools"] = base.project().unwrap()["importers"]["tools"].clone();
    let snapshots = incremental["snapshots"].as_object_mut().unwrap();
    let unused = snapshots.remove("suite@1.0.0(host@1.0.0)").unwrap();
    let helper = unused["dependencies"]["helper"].as_str().unwrap();
    snapshots.remove(&format!("helper@{helper}")).unwrap();
    let incremental = parse(incremental);

    // pnpm --merge-git-branch-lockfiles preserves color@1 in tools' suite
    // and color@2 in feature's suite. The peer identity alone cannot witness
    // a different ordinary dependency record under the readPackage hook.
    let mut branch_base = base.project().unwrap().clone();
    branch_base["importers"]["catalogue"] = json!({});
    let branch_base = parse(branch_base);
    let merged = Lockfile::parse(include_str!(
        "../../fixtures/scoped-sibling-hook/merged-branches.yaml"
    ))
    .unwrap();
    let with_color = json!({"dependencies":{"suite":"1.0.0","color":"2.0.0"}});
    for (baseline, installed, manifest, host) in [
        (&base, &incremental, &after, "2.0.0"),
        (&base, &fresh, &after, "1.0.0"),
        (&branch_base, &merged, &with_color, "2.0.0"),
    ] {
        let resolve = |registry| {
            converge_in_with_read_package(
                FileRoots {
                    lockfile_dir: std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
                    home_dir: None,
                },
                baseline,
                installed,
                &[change("feature", &before, manifest)],
                ConvergeOptions {
                    configuration: Some(&config),
                    registry,
                    ..Default::default()
                },
            )
        };
        let output = resolve(None).unwrap();
        output.validate(Default::default()).unwrap();
        let doc = output.project().unwrap();
        let pin = doc["importers"]["feature"]["dependencies"]["suite"]["version"]
            .as_str()
            .unwrap();
        let suite = &doc["snapshots"][format!("suite@{pin}")]["dependencies"];
        let helper = suite["helper"].as_str().unwrap();
        assert_eq!(suite["alpha"], format!("1.0.0(host@{host})"));
        assert_eq!(
            doc["snapshots"][format!("helper@{helper}")]["dependencies"]["alpha"],
            suite["alpha"]
        );
        if let Some(color) = manifest["dependencies"].get("color") {
            assert_eq!(&suite["color"], color);
            let empty = locksmith::RegistryMetadata::for_pnpmfile();
            let error = resolve(Some(&empty)).unwrap_err();
            let locksmith::LockfileError::ResolutionRequired {
                request: Some(request),
                ..
            } = error
            else {
                panic!("{error}")
            };
            assert_eq!(
                *request,
                locksmith::RegistryRequest::Manifest {
                    name: "suite".into(),
                    version: "1.0.0".into(),
                }
            );
        }
        assert_eq!(
            doc["importers"]["tools"]["dependencies"]["suite"]["version"],
            "0.5.0"
        );
    }
}
