use super::{ConflictKind, LockfileError, change, converge, json, lock, parse};
use locksmith::{ConvergeOptions, Lockfile, RegistryMetadata, RegistryRequest};

const INTEGRITY: &str = super::super::INTEGRITY;

fn proxy_workspace(baseline: bool, agent: &str, agent_color: &str) -> Lockfile {
    let proxy =
        json!({"dependencies":{"http-proxy-agent":{"specifier":"7.0.2","version":"7.0.2"}}});
    let importers = json!({".":{}, "stable":proxy, "api":if baseline { json!({}) } else { proxy }});
    let debug = |color: &str| format!("4.3.4(supports-color@{color})");
    let mut snapshots = json!({
        "http-proxy-agent@7.0.2": {
            "dependencies":{"agent-base":agent, "debug":debug("8.1.1")},
            "transitivePeerDependencies":["supports-color"]
        },
        format!("agent-base@{agent}"): {},
        format!("debug@{}", debug("8.1.1")): {"optionalDependencies":{"supports-color":"8.1.1"}},
        "supports-color@8.1.1": {}
    });
    if baseline {
        snapshots[format!("agent-base@{agent}")] = json!({
            "dependencies":{"debug":debug(agent_color)},
            "transitivePeerDependencies":["supports-color"]
        });
        snapshots[format!("debug@{}", debug(agent_color))] =
            json!({"optionalDependencies":{"supports-color":agent_color}});
        snapshots[format!("supports-color@{agent_color}")] = json!({});
    }
    let mut doc = lock(importers, snapshots).project().unwrap().clone();
    doc["packages"]["http-proxy-agent@7.0.2"]["resolution"]["integrity"] = INTEGRITY.into();
    doc["packages"]["debug@4.3.4"]["peerDependencies"] = json!({"supports-color":"*"});
    doc["packages"]["debug@4.3.4"]["peerDependenciesMeta"] =
        json!({"supports-color":{"optional":true}});
    parse(doc)
}

#[test]
fn a_restored_child_can_share_its_parents_existing_debug_instance() {
    let before = json!({});
    let after = json!({"dependencies":{"http-proxy-agent":"7.0.2"}});
    let changes = [change("api", &before, &after)];
    let installed = proxy_workspace(false, "7.1.3", "8.1.1");
    let registry = proxy_registry();
    for no_orphans in [false, true] {
        let options = ConvergeOptions {
            no_orphans,
            registry: Some(&registry),
            ..Default::default()
        };
        let baseline = proxy_workspace(true, "7.1.1", "8.1.1");
        let result = converge(&baseline, &installed, &changes, options).unwrap();
        let snapshots = &result.project().unwrap()["snapshots"];
        assert_eq!(
            snapshots["http-proxy-agent@7.0.2"]["dependencies"]["agent-base"],
            "7.1.1"
        );
        assert_eq!(
            snapshots["agent-base@7.1.1"]["dependencies"]["debug"],
            snapshots["http-proxy-agent@7.0.2"]["dependencies"]["debug"]
        );
        assert!(
            converge(&baseline, &result, &changes, options)
                .unwrap()
                .documents_equal(&result)
        );

        for (prior, options) in [
            (
                baseline,
                ConvergeOptions {
                    registry: None,
                    ..options
                },
            ),
            (proxy_workspace(true, "7.1.1", "7.2.0"), options),
            (proxy_workspace(true, "6.0.2", "8.1.1"), options),
            (proxy_workspace(true, "7.0.9", "8.1.1"), options),
        ] {
            assert!(matches!(
                converge(&prior, &installed, &changes, options),
                Err(LockfileError::Conflicts(conflicts)) if conflicts.iter().any(|c|
                    c.kind == ConflictKind::SharedDependency && c.path == ["snapshots", "http-proxy-agent@7.0.2"])
            ));
        }
    }
}

fn proxy_registry() -> RegistryMetadata {
    let mut registry = RegistryMetadata::default();
    registry
        .insert(
            &RegistryRequest::Manifest {
                name: "http-proxy-agent".into(),
                version: "7.0.2".into(),
            },
            json!({"name":"http-proxy-agent","version":"7.0.2",
            "dependencies":{"agent-base":"^7.1.0","debug":"4"},
            "dist":{"integrity":INTEGRITY,"tarball":"https://example.org/proxy.tgz"}}),
            "https://example.org/",
            false,
        )
        .unwrap();
    registry
}

mod component;
