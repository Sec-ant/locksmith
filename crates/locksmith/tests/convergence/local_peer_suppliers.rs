use super::{lock, parse};
use locksmith::{ConvergeOptions, Lockfile, ManifestChange, WorkspaceConfig, converge};
use serde_json::{Value, json};

const OLD: &str = "1.0.0";
const NEW: &str = "2.0.0";

fn host(version: &str) -> String {
    format!("1.0.0(seed@{version})")
}

fn reader(version: &str) -> String {
    format!("1.0.0(activation@{version})(host@1.0.0)")
}

fn browser(version: &str) -> String {
    format!("1.0.0(host@1.0.0)(platform@{version})(reader@1.0.0)")
}

fn project(version: &str, originally_shared: bool, retain_previous_root: bool) -> Lockfile {
    let pin = |spec: &str, raw: &str| json!({"specifier":spec,"version":raw});
    let mut importers = json!({".":{}, "apps/build":{"dependencies":{
        "client":pin(version, version), "activation":pin(version, version),
        "host":pin(OLD, &host(version))
    }}, "apps/other":{"dependencies":{"host":pin(OLD, &host(OLD)), "seed":pin(OLD, OLD)}}});
    let mut snapshots = json!({
        (format!("client@{version}")):{"dependencies":{"browser":browser(version)}}
    });
    for release in [OLD, NEW] {
        for name in ["seed", "activation", "platform"] {
            snapshots[format!("{name}@{release}")] = json!({});
        }
        snapshots[format!("host@{}", host(release))] = json!({"dependencies":{"seed":release}});
        snapshots[format!("reader@{}", reader(release))] =
            json!({"dependencies":{"activation":release,"host":host(release)}});
    }
    let browser_host = if version == OLD && !originally_shared {
        NEW
    } else {
        version
    };
    snapshots[format!("browser@{}", browser(version))] = json!({"dependencies":{
        "host":host(browser_host),"platform":version,"reader":reader(version)
    }});
    if version == OLD {
        // The removed workspace supplies a different host under the exact
        // browser key that the new client uses in the installation.
        importers["apps/spare"] = json!({"dependencies":{
            "browser":pin(OLD,&browser(NEW)), "platform":pin(NEW,NEW), "host":pin(OLD,&host(OLD))
        }});
        snapshots[format!("browser@{}", browser(NEW))] = json!({"dependencies":{
            "host":host(OLD),"platform":NEW,"reader":reader(NEW)
        }});
    }
    if retain_previous_root {
        let preview = if version == OLD { OLD } else { "1.1.0" };
        importers["apps/preview"] = json!({"dependencies":{"preview":pin("^1", preview)}});
        snapshots[format!("preview@{preview}")] = json!({"dependencies":{"browser":browser(NEW)}});
    }
    let mut doc = lock(importers, snapshots).project().unwrap().clone();
    doc["settings"] =
        json!({"autoInstallPeers":true,"excludeLinksFromLockfile":false,"dedupePeers":true});
    doc["packages"]["browser@1.0.0"]["peerDependencies"] =
        json!({"host":"*","platform":"*","reader":"*"});
    doc["packages"]["reader@1.0.0"]["peerDependencies"] = json!({"activation":"*","host":"*"});
    doc["packages"]["host@1.0.0"]["peerDependencies"] = json!({"seed":"*"});
    parse(doc)
}

fn change_client(originally_shared: bool, retain_previous_root: bool) -> Lockfile {
    let base = project(OLD, originally_shared, retain_previous_root);
    let installed = project(NEW, true, retain_previous_root);
    let client =
        |release| json!({"dependencies":{"client":release,"activation":release,"host":OLD}});
    let (before, after) = (client(OLD), client(NEW));
    let spare = json!({"dependencies":{"browser":OLD,"platform":NEW,"host":OLD}});
    let unchanged = json!({"dependencies":{"seed":OLD,"host":OLD}});
    let empty = Value::Object(Default::default());
    let mut changes = vec![
        ManifestChange {
            importer: ".",
            before: Some(&empty),
            after: Some(&empty),
        },
        ManifestChange {
            importer: "apps/build",
            before: Some(&before),
            after: Some(&after),
        },
        ManifestChange {
            importer: "apps/spare",
            before: Some(&spare),
            after: None,
        },
        ManifestChange {
            importer: "apps/other",
            before: Some(&unchanged),
            after: Some(&unchanged),
        },
    ];
    let preview = json!({"dependencies":{"preview":"^1"}});
    if retain_previous_root {
        changes.push(ManifestChange {
            importer: "apps/preview",
            before: Some(&preview),
            after: Some(&preview),
        });
    }
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"dedupePeers":true}),
        &"10.33.2".parse().unwrap(),
    )
    .unwrap();
    converge(
        &base,
        &installed,
        &changes,
        ConvergeOptions {
            configuration: Some(&config),
            ..Default::default()
        },
    )
    .unwrap()
}

#[test]
fn an_adopted_parent_and_its_reader_keep_the_instance_shared_in_both_inputs() {
    let result = change_client(true, false);
    let doc = result.project().unwrap();
    let dependencies = &doc["snapshots"][format!("browser@{}", browser(NEW))]["dependencies"];
    let child = dependencies["reader"].as_str().unwrap();
    assert_eq!(dependencies["host"], host(NEW));
    assert_eq!(
        dependencies["host"],
        doc["snapshots"][format!("reader@{child}")]["dependencies"]["host"]
    );
    assert_eq!(
        doc["importers"]["apps/other"]["dependencies"]["host"]["version"],
        host(OLD)
    );
    result.validate(Default::default()).unwrap();
}

#[test]
fn an_independent_baseline_path_does_not_require_a_joint_provider_on_upgrade() {
    let result = change_client(false, false);
    let doc = result.project().unwrap();
    let parent = &doc["snapshots"][format!("browser@{}", browser(NEW))]["dependencies"];
    assert_eq!(parent["host"], host(OLD));
    assert_eq!(
        doc["snapshots"][format!("reader@{}", parent["reader"].as_str().unwrap())]["dependencies"]
            ["host"],
        host(NEW)
    );
}

#[test]
fn a_parent_reached_from_a_retained_foreign_root_keeps_its_recorded_context() {
    let result = change_client(true, true);
    let doc = result.project().unwrap();
    assert_eq!(
        doc["importers"]["apps/preview"]["dependencies"]["preview"]["version"],
        OLD
    );
    let kept = &doc["snapshots"]["preview@1.0.0"]["dependencies"]["browser"];
    assert_eq!(kept, &browser(NEW));
    let parent = &doc["snapshots"][format!("browser@{}", browser(NEW))]["dependencies"];
    assert_eq!(parent["host"], host(OLD));
    assert_eq!(
        doc["snapshots"][format!("reader@{}", parent["reader"].as_str().unwrap())]["dependencies"]
            ["host"],
        host(NEW)
    );
}
