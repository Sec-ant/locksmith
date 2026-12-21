use super::{change, lock, parse};
use locksmith::{ConvergeOptions, Lockfile, WorkspaceConfig, converge};
use serde_json::json;

fn workspace(installed: bool, specifier: &str) -> Lockfile {
    let ordinary = if installed { "1.1.0" } else { "1.0.0" };
    let storage = if installed {
        "1.1.0"
    } else {
        "link:../storage"
    };
    let mut feature = json!({"dependencies":{"dev-tool":{"specifier":"workspace:*","version":"link:../dev-tool"}}});
    let mut snapshots = json!({format!("ordinary@{ordinary}"): {}});
    if installed {
        feature["dependencies"]["feature-flag"] = json!({"specifier":"1.0.0","version":"1.0.0"});
        snapshots["feature-flag@1.0.0"] = json!({});
        snapshots["storage@1.1.0"] = json!({});
    }
    let importers = json!({
        ".":{},"feature":feature,
        "dev-tool":{"dependencies":{"ordinary":{"specifier":specifier,"version":ordinary}}},
        "storage":{"devDependencies":{"dev-tool":{"specifier":"workspace:*","version":"link:../dev-tool"}}},
        "client":{"dependencies":{"storage":{"specifier":"^1","version":storage}}}
    });
    let graph = lock(importers, snapshots);
    if specifier == "catalog:" {
        let mut doc = graph.project().unwrap().clone();
        doc["catalogs"] = json!({"default":{"ordinary":{"specifier":"^1","version":ordinary}}});
        parse(doc)
    } else {
        graph
    }
}

#[test]
fn a_linked_members_installed_peer_reaches_its_directory_consumers() {
    let workspace = |version: &str| {
        let file = format!("file:lib(host@{version})");
        let pin =
            |specifier: &str, reference: &str| json!({"specifier":specifier,"version":reference});
        let graph = lock(
            json!({
            "app":{"dependencies":{"lib":pin("workspace:*","link:../lib"),"host":pin(version,version)}},
            "lib":{"dependencies":{"host":pin("*",version)}},
            "consumer":{"dependencies":{"lib":pin("file:../lib",&file)}}}),
            json!({format!("host@{version}"): {},format!("lib@{file}"):{"dependencies":{"host":version}}}),
        );
        let mut doc = graph.project().unwrap().clone();
        doc["packages"]["lib@file:lib"] = json!({"version":"1.0.0","resolution":{"type":"directory","directory":"lib"},"peerDependencies":{"host":"*"}});
        parse(doc)
    };
    let before = json!({"dependencies":{"lib":"workspace:*","host":"1.0.0"}});
    let after = json!({"dependencies":{"lib":"workspace:*","host":"2.0.0"}});
    let lib = json!({"name":"lib","version":"1.0.0","peerDependencies":{"host":"*"}});
    let consumer = json!({"dependencies":{"lib":"file:../lib"}});
    let base = workspace("1.0.0");
    let installed = workspace("2.0.0");
    let changes = [
        change("app", &before, &after),
        change("lib", &lib, &lib),
        change("consumer", &consumer, &consumer),
    ];
    let result = converge(&base, &installed, &changes, Default::default()).unwrap();
    assert!(result.documents_equal(&installed));
    assert!(
        converge(&base, &result, &changes, Default::default())
            .unwrap()
            .documents_equal(&result)
    );
}

#[test]
fn workspace_links_survive_ordinary_and_catalog_drift_unless_the_local_release_leaves_range() {
    let feature_before = json!({"dependencies":{"dev-tool":"workspace:*"}});
    let feature_after = json!({"dependencies":{"dev-tool":"workspace:*","feature-flag":"1.0.0"}});
    let storage = |version| json!({"name":"storage","version":version,"devDependencies":{"dev-tool":"workspace:*"}});
    let storage_before = storage("1.0.0");
    let client = json!({"dependencies":{"storage":"^1"}});
    for specifier in ["^1", "catalog:"] {
        let base = workspace(false, specifier);
        let installed = workspace(true, specifier);
        let tool =
            json!({"name":"dev-tool","version":"1.0.0","dependencies":{"ordinary":specifier}});
        let mut settings = json!({"linkWorkspacePackages":true});
        if specifier == "catalog:" {
            settings["catalog"] = json!({"ordinary":"^1"});
        }
        let config = WorkspaceConfig::from_pnpm(&settings).unwrap();
        let options = ConvergeOptions {
            baseline_configuration: Some(&config),
            configuration: Some(&config),
            ..Default::default()
        };
        for (local_version, expected) in [("1.0.0", "link:../storage"), ("2.0.0", "1.1.0")] {
            let storage_after = storage(local_version);
            let changes = [
                change("feature", &feature_before, &feature_after),
                change("dev-tool", &tool, &tool),
                change("storage", &storage_before, &storage_after),
                change("client", &client, &client),
            ];
            let result = converge(&base, &installed, &changes, options).unwrap();
            let importers = &result.project().unwrap()["importers"];
            assert_eq!(
                importers["client"]["dependencies"]["storage"]["version"],
                expected
            );
            assert_eq!(
                importers["dev-tool"]["dependencies"]["ordinary"]["version"],
                "1.0.0"
            );
            assert_eq!(
                importers["feature"]["dependencies"]["feature-flag"]["version"],
                "1.0.0"
            );
            assert!(
                converge(&base, &result, &changes, options)
                    .unwrap()
                    .documents_equal(&result)
            );
        }
    }
}
