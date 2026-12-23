use super::super::{change, lock, parse};
use locksmith::{ConvergeOptions, Lockfile, RegistryMetadata, RegistryRequest, converge};
use serde_json::{Value, json};

const INTEGRITY: &str = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";

// The existing workspace uses host@1.0.0 under widget@1. Adding widget@2
// installs host@1.1.0 through a peer or an ordinary dependency called host.
fn workspace(
    peer: bool,
    added: bool,
    optional: bool,
    restricted_packages: [&str; 2],
    old_rules: &Value,
    new_rules: &Value,
) -> Lockfile {
    let group = if optional {
        "optionalDependencies"
    } else {
        "dependencies"
    };
    let mut projects = json!({"stable":{group:{"widget":{"specifier":"1.0.0","version":"1.0.0(host@1.0.0)"}}},"feature":{}});
    let mut records = json!({
        "widget@1.0.0(host@1.0.0)":{"dependencies":{"host":"1.0.0"}},
        "host@1.0.0":{"dependencies":{"old-bridge":"1.0.0"}},
        "old-bridge@1.0.0":{"dependencies":{"old-leaf":"1.0.0"}},
        "old-leaf@1.0.0":{},
    });
    if optional {
        for record in records.as_object_mut().unwrap().values_mut() {
            record["optional"] = true.into();
        }
    }
    if added {
        let version = if peer { "2.0.0(host@1.1.0)" } else { "2.0.0" };
        projects["feature"]["dependencies"]["widget"] =
            json!({"specifier":"2.0.0","version":version});
        records[format!("widget@{version}")] = json!({"dependencies":{"host":"1.1.0"}});
        records["host@1.1.0"] = json!({"dependencies":{"new-bridge":"1.0.0"}});
        records["new-bridge@1.0.0"] = json!({"dependencies":{"new-leaf":"1.0.0"}});
        records["new-leaf@1.0.0"] = json!({});
    }
    let mut doc = lock(projects, records).project().unwrap().clone();
    doc["packages"]["widget@1.0.0"]["peerDependencies"] = json!({"host":"1.0.0"});
    if added {
        doc["packages"]["widget@2.0.0"]["resolution"]["integrity"] = INTEGRITY.into();
        if peer {
            doc["packages"]["widget@2.0.0"]["peerDependencies"] = json!({"host":"^1"});
        }
    }
    for (package, rules) in restricted_packages.into_iter().zip([old_rules, new_rules]) {
        if let Some(package) = doc["packages"].get_mut(package) {
            package
                .as_object_mut()
                .unwrap()
                .extend(rules.as_object().unwrap().clone());
        }
    }
    parse(doc)
}

fn widget_metadata() -> RegistryMetadata {
    let mut metadata = RegistryMetadata::default();
    metadata
        .insert(
            &RegistryRequest::Manifest {
                name: "widget".into(),
                version: "2.0.0".into(),
            },
            json!({"name":"widget","version":"2.0.0","dependencies":{"host":"^1"},
               "dist":{"integrity":INTEGRITY,"tarball":"https://example.org/widget.tgz"}}),
            "https://example.org/",
            false,
        )
        .unwrap();
    metadata
}

#[test]
fn reusing_a_provider_preserves_the_platforms_accepted_by_its_required_subtree() {
    let metadata = widget_metadata();
    for (old, new, accepted) in [
        (json!({"os":["linux"]}), json!({}), false),
        (json!({"cpu":["x64"]}), json!({}), false),
        (json!({"libc":["musl"]}), json!({}), false),
        (json!({"engines":{"node":"<24"}}), json!({}), false),
        (
            json!({"engines":{"node":">=22.0.0"}}),
            json!({"engines":{"node":">=22.0.0-rc.1"}}),
            false,
        ),
        (
            json!({"os":["linux","darwin"]}),
            json!({"os":["linux"]}),
            true,
        ),
        (json!({"cpu":["arm64"]}), json!({"cpu":["arm64"]}), true),
        (json!({}), json!({"libc":["musl"]}), true),
        (
            json!({"engines":{"node":">=18"}}),
            json!({"engines":{"node":">=22"}}),
            true,
        ),
        (
            json!({"engines":{"node":"<24"}}),
            json!({"engines":{"node":"<24"}}),
            true,
        ),
    ] {
        for site in [
            ["host@1.0.0", "host@1.1.0"],
            ["old-leaf@1.0.0", "new-leaf@1.0.0"],
        ] {
            for optional in [false, true] {
                for peer in [false, true] {
                    let make = |added| workspace(peer, added, optional, site, &old, &new);
                    let base = make(false);
                    let installed = make(true);
                    let after = json!({"dependencies":{"widget":"2.0.0"}});
                    let result = converge(
                        &base,
                        &installed,
                        &[change("feature", &json!({}), &after)],
                        ConvergeOptions {
                            registry: (!peer).then_some(&metadata),
                            ..Default::default()
                        },
                    )
                    .unwrap();
                    let graph = result.project().unwrap();
                    let widget = graph["importers"]["feature"]["dependencies"]["widget"]["version"]
                        .as_str()
                        .unwrap();
                    let expected = if accepted { "1.0.0" } else { "1.1.0" };
                    assert_eq!(
                        graph["snapshots"][format!("widget@{widget}")]["dependencies"]["host"],
                        expected,
                        "{old} vs {new} on {site:?}, optional={optional} peer={peer}"
                    );
                }
            }
        }
    }
}

#[test]
fn a_narrower_node_engine_must_suit_every_workspace_using_the_new_subtree() {
    let metadata = widget_metadata();
    let broad = json!({"engines":{"node":">=14"}});
    let feature = json!({"dependencies":{"widget":"2.0.0"}});
    for peer in [false, true] {
        for (shared, node) in [(false, "22.16.0"), (false, ">=20.19.0"), (true, "22.16.0")] {
            let root = json!({"engines":{"node":node}});
            let make = |added| {
                let lock = workspace(
                    peer,
                    added,
                    true,
                    ["old-leaf@1.0.0", "new-leaf@1.0.0"],
                    &json!({"engines":{"node":">=20.19.0"}}),
                    &json!({"engines":{"node":">=14"}}),
                );
                let mut doc = lock.project().unwrap().clone();
                doc["importers"]["."] = json!({});
                doc["importers"]["other"] = if shared {
                    doc["importers"]["feature"].clone()
                } else {
                    json!({})
                };
                parse(doc)
            };
            let mut other = broad.clone();
            if shared {
                other["dependencies"] = feature["dependencies"].clone();
            }
            let result = converge(
                &make(false),
                &make(true),
                &[
                    change(".", &root, &root),
                    change("feature", &json!({}), &feature),
                    change("other", &broad, &other),
                ],
                ConvergeOptions {
                    registry: (!peer).then_some(&metadata),
                    ..Default::default()
                },
            )
            .unwrap();
            let doc = result.project().unwrap();
            let widget = doc["importers"]["feature"]["dependencies"]["widget"]["version"]
                .as_str()
                .unwrap();
            let host = &doc["snapshots"][format!("widget@{widget}")]["dependencies"]["host"];
            assert_eq!(host, if shared { "1.1.0" } else { "1.0.0" });
        }
    }
}
