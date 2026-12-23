use super::super::required_protocol_workspace;
use super::{OLD_HOST, READER, SUITE, change, complete_parent, converge, json, parse};

#[test]
fn adding_an_existing_suite_respects_the_hook_witness_for_its_flattened_reader() {
    let source = |version, added| {
        let lock = complete_parent(version, false);
        let mut doc = lock.project().unwrap().clone();
        let suite = json!({"specifier":"1.0.0","version":"1.0.0"});
        doc["importers"]["keep"] = json!({"dependencies":{"suite":suite}});
        let mut manifest = json!({"dependencies":{"engine":"3.0.0"}});
        if added {
            manifest["dependencies"]["suite"] = "1.0.0".into();
        } else {
            doc["importers"]["."]["dependencies"]
                .as_object_mut()
                .unwrap()
                .remove("suite");
        }
        (parse(doc), manifest)
    };
    let (base, before) = source("1.0.0", false);
    let (installed, after) = source("2.0.0", true);
    let changes = [change(".", &before, &after)];
    let config = locksmith::WorkspaceConfig::from_pnpm(
        &json!({"dedupePeers":true,"autoInstallPeers":false}),
    )
    .unwrap();
    let options = locksmith::ConvergeOptions {
        no_orphans: true,
        configuration: Some(&config),
        ..Default::default()
    };
    let without_hook = converge(&base, &installed, &changes, options).unwrap();
    let with_hook = locksmith::converge_in_with_read_package(
        locksmith::FileRoots {
            lockfile_dir: std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
            home_dir: None,
        },
        &base,
        &installed,
        &changes,
        options,
    )
    .unwrap();
    for (output, witness) in [(without_hook, &base), (with_hook, &installed)] {
        output
            .validate(locksmith::ValidateOptions {
                no_orphans: true,
                ..Default::default()
            })
            .unwrap();
        let doc = output.project().unwrap();
        assert_eq!(doc["snapshots"][SUITE]["dependencies"]["host"], OLD_HOST);
        assert_eq!(
            doc["snapshots"][READER],
            witness.project().unwrap()["snapshots"][READER]
        );
    }
}

#[test]
fn restoring_an_ordinary_provider_after_rebinding_requires_the_complete_hook_record() {
    let source = |version: &str| {
        let (lock, _) = required_protocol_workspace(version);
        let mut doc = lock.project().unwrap().clone();
        doc["settings"]["autoInstallPeers"] = false.into();
        let hub = format!("1.0.0(renderer@{version})");
        let suite = format!("{version}(renderer@{version})");
        let records = doc["snapshots"].as_object_mut().unwrap();
        let mut supplier = records.remove(&format!("suite@{version}")).unwrap();
        let deps = supplier["dependencies"].as_object_mut().unwrap();
        deps.remove("engine");
        deps.remove("protocol");
        deps.insert("renderer".into(), version.into());
        records.insert(format!("hub@{hub}"), supplier);
        records.insert(
            format!("suite@{suite}"),
            json!({
                "dependencies":{"hub":hub}, "transitivePeerDependencies":["renderer"]
            }),
        );
        records.insert(format!("renderer@{version}"), json!({}));
        records.insert(
            "retain@1.0.0".into(),
            json!({"dependencies":{"reader":"1.0.0(host@1.0.0)"}}),
        );
        let publication = doc["packages"]["engine@1.0.0"].clone();
        for key in ["hub@1.0.0", "retain@1.0.0", &format!("renderer@{version}")] {
            doc["packages"][key] = publication.clone();
        }
        doc["packages"]["hub@1.0.0"]["peerDependencies"] = json!({"renderer":"*"});
        doc["importers"]["keep"] =
            json!({"dependencies":{"retain":{"specifier":"1","version":"1.0.0"}}});
        doc["importers"]["."]["dependencies"] = json!({
            "suite":{"specifier":version,"version":suite}, "renderer":{"specifier":"*","version":version}
        });
        (
            doc,
            json!({"dependencies":{"suite":version,"renderer":"*"}}),
        )
    };
    let (base, before) = source("1.0.0");
    let (mut installed, after) = source("2.0.0");
    let hub = "hub@1.0.0(renderer@1.0.0)";
    // The retained renderer selects this otherwise unused instance in the
    // installation. A matching host slot alone cannot attest its other edges.
    installed["snapshots"][hub] = base["snapshots"][hub].clone();
    installed["packages"]["renderer@1.0.0"] = base["packages"]["renderer@1.0.0"].clone();
    installed["snapshots"]["renderer@1.0.0"] = json!({});
    let base = parse(base);
    let config = locksmith::WorkspaceConfig::from_pnpm(&json!({
        "dedupePeers":true,"autoInstallPeers":false
    }))
    .unwrap();
    let run = |doc| {
        locksmith::converge_in_with_read_package(
            locksmith::FileRoots {
                lockfile_dir: std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
                home_dir: None,
            },
            &base,
            &parse(doc),
            &[change(".", &before, &after)],
            locksmith::ConvergeOptions {
                configuration: Some(&config),
                ..Default::default()
            },
        )
        .unwrap()
    };
    let restored = run(installed.clone());
    assert_eq!(
        restored.project().unwrap()["snapshots"][hub],
        base.project().unwrap()["snapshots"][hub]
    );
    installed["snapshots"][hub]["optionalDependencies"]["tracer"] = "1.0.0".into();
    installed["packages"]["tracer@1.0.0"] = installed["packages"]["retain@1.0.0"].clone();
    installed["snapshots"]["tracer@1.0.0"] = json!({"optional":true});
    let incoming =
        installed["snapshots"]["hub@1.0.0(renderer@2.0.0)"]["dependencies"]["host"].clone();
    let unverified = run(installed);
    let records = &unverified.project().unwrap()["snapshots"];
    assert_eq!(records[hub]["dependencies"]["host"], incoming);
    assert_eq!(records[READER]["dependencies"]["host"], OLD_HOST);
}
