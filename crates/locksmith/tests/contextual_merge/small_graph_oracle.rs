//! Offline domain: two importers choose from the same witnessed registry releases.
//! A plugin has a required host peer and one ordinary leaf. Changing its peer
//! context is legal; manufacturing a release or a plugin-to-leaf edge is not.
use locksmith::{Lockfile, LockfileError, MergeContext, MergeTarget, WorkspaceConfig, merge};
use proptest::{prelude::*, test_runner::FileFailurePersistence};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Binding {
    host: u8,
    plugin: u8,
    leaf: u8,
}

#[derive(Clone, Copy, Debug)]
struct Request {
    host: Option<u8>,
    plugin: Option<u8>,
}

fn version(major: u8) -> String {
    format!("{major}.0.0")
}

fn spec(major: Option<u8>) -> String {
    major.map(version).unwrap_or_else(|| "*".into())
}

const IMPORTERS: [&str; 2] = [".", "app"];

fn branch_doc(bindings: [Binding; 2]) -> Value {
    let mut doc = json!({"lockfileVersion":"9.0",
        "settings":{"autoInstallPeers":true, "excludeLinksFromLockfile":false},
        "importers":{}, "packages":{}, "snapshots":{}});
    for (importer, Binding { host, plugin, leaf }) in IMPORTERS.into_iter().zip(bindings) {
        let (host, plugin, leaf) = (version(host), version(plugin), version(leaf));
        let instance = format!("{plugin}(host@{host})");
        let pin = |v: &str| json!({"specifier":"*", "version":v});
        doc["importers"][importer] =
            json!({"dependencies":{"host":pin(&host),"plugin":pin(&instance)}});
        for (name, release) in [("host", &host), ("plugin", &plugin), ("leaf", &leaf)] {
            doc["packages"][format!("{name}@{release}")] =
                json!({"resolution":{"integrity":format!("sha512-{name}-{release}")}});
        }
        doc["packages"][format!("plugin@{plugin}")]["peerDependencies"] = json!({"host":"*"});
        doc["snapshots"][format!("host@{host}")] = json!({});
        doc["snapshots"][format!("leaf@{leaf}")] = json!({});
        doc["snapshots"][format!("plugin@{instance}")] =
            json!({"dependencies":{"host":host,"leaf":leaf}});
    }
    doc
}

fn branch(bindings: [Binding; 2]) -> Lockfile {
    Lockfile::parse(&branch_doc(bindings).to_string()).unwrap()
}

// Enumerate assignments from the finite universe, independently of branch order,
// candidate preference and the production resolver. Importers constrain only
// host and plugin. If two select the same instance, both may use the same leaf.
fn solutions(inputs: &[[Binding; 2]; 3], request: Request) -> Vec<Binding> {
    let mut solutions = Vec::new();
    for host in 1..=3 {
        for plugin in 1..=3 {
            for leaf in 1..=3 {
                if request.host.is_none_or(|v| v == host)
                    && request.plugin.is_none_or(|v| v == plugin)
                    && inputs.iter().flatten().any(|b| b.host == host)
                    && inputs
                        .iter()
                        .flatten()
                        .any(|b| b.plugin == plugin && b.leaf == leaf)
                {
                    solutions.push(Binding { host, plugin, leaf });
                }
            }
        }
    }
    solutions
}

fn observes(doc: &Value, importer: &str, request: Request, solution: Binding) -> bool {
    let Binding { host, plugin, leaf } = solution;
    let host = version(host);
    let instance = format!("{}(host@{host})", version(plugin));
    let importer_record = &doc["importers"][importer];
    let snapshot = &doc["snapshots"][format!("plugin@{instance}")];
    let leaf = version(leaf);
    let plugin = version(plugin);
    *importer_record
        == json!({"dependencies":{
            "host":{"specifier":spec(request.host),"version":host},
            "plugin":{"specifier":spec(request.plugin),"version":instance}
        }})
        && *snapshot == json!({"dependencies":{"host":host, "leaf":leaf}})
        && doc["snapshots"][format!("host@{host}")] == json!({})
        && doc["snapshots"][format!("leaf@{leaf}")] == json!({})
        && ["host", "leaf"]
            .into_iter()
            .zip([&host, &leaf])
            .all(|(name, release)| {
                doc["packages"][format!("{name}@{release}")]
                    == json!({"resolution":{"integrity":format!("sha512-{name}-{release}")}})
            })
        && doc["packages"][format!("plugin@{plugin}")]
            == json!({"resolution":{"integrity":format!("sha512-plugin-{plugin}")},"peerDependencies":{"host":"*"}})
}

fn check(inputs: [[Binding; 2]; 3], requests: [Request; 2], target: MergeTarget) {
    let manifests = IMPORTERS
        .into_iter()
        .zip(requests)
        .map(|(id, Request { host, plugin })| {
            (
                id.into(),
                json!({"dependencies":{"host":spec(host),"plugin":spec(plugin)}}),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let allowed = requests.map(|request| solutions(&inputs, request));
    let locks = inputs.map(branch);
    let config = WorkspaceConfig::from_pnpm(&json!({})).unwrap();
    let context = MergeContext {
        target,
        manifests: &manifests,
        configurations: [&config; 3],
        configuration: &config,
        patches: &BTreeMap::new(),
        registry: None,
    };
    let outcome = merge(&locks[0], &locks[1], &locks[2], Some(&context));
    let joint: Vec<_> = allowed[0]
        .iter()
        .flat_map(|a| {
            allowed[1].iter().filter_map(move |b| {
                ((a.host, a.plugin) != (b.host, b.plugin) || a.leaf == b.leaf).then_some([*a, *b])
            })
        })
        .collect();
    if joint.is_empty() {
        assert!(
            matches!(outcome, Err(LockfileError::ResolutionRequired { .. })),
            "missing locked evidence for {requests:?} in {inputs:?}: {outcome:?}"
        );
        return;
    }

    let output = outcome.unwrap_or_else(|err| {
        panic!("a witnessed solution exists for {requests:?} in {inputs:?}: {err}")
    });
    output
        .validate_workspace(
            &manifests,
            &Default::default(),
            &config,
            context.patches,
            Default::default(),
            |_| Ok(None),
        )
        .unwrap();
    let doc = output.project().unwrap();
    assert_eq!(
        doc["importers"].as_object().unwrap().len(),
        manifests.len(),
        "no extra importer records"
    );
    for (key, record) in doc["packages"].as_object().unwrap() {
        assert!(
            locks
                .iter()
                .any(|source| source.project().unwrap()["packages"].get(key) == Some(record)),
            "no input supplies the selected artifact {key}: {record}"
        );
    }
    assert!(
        joint.iter().any(|pair| {
            if !IMPORTERS
                .into_iter()
                .zip(requests)
                .zip(pair)
                .all(|((id, request), binding)| observes(doc, id, request, *binding))
            {
                return false;
            }
            let expected = branch_doc(*pair);
            ["packages", "snapshots"]
                .into_iter()
                .all(|table| doc[table] == expected[table])
        }),
        "no joint assignment justifies the complete reachable graph: {doc}; candidates: {joint:?}"
    );
    for (i, importer) in IMPORTERS.into_iter().enumerate() {
        let preferred = match target {
            MergeTarget::Ours => inputs[1][i],
            MergeTarget::Theirs => inputs[2][i],
        };
        // A target importer that already satisfies the final declarations is a
        // complete witness. Its direct pins win even if another branch also fits.
        if requests[i].host.is_none_or(|v| v == preferred.host)
            && requests[i].plugin.is_none_or(|v| v == preferred.plugin)
        {
            assert!(
                observes(doc, importer, requests[i], preferred),
                "{importer}: compatible target must preserve its full ordinary and peer context"
            );
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("regressions"))),
        ..Default::default()
    })]

    #[test]
    fn contextual_merge_finds_a_witnessed_assignment(
        branches in prop::array::uniform3(prop::array::uniform2((1u8..=3, 1u8..=3, 1u8..=3))),
        intent in prop::array::uniform2((prop::option::of(1u8..=3), prop::option::of(1u8..=3))),
    ) {
        let inputs = branches.map(|scopes| {
            let mut scopes = scopes.map(|(host, plugin, leaf)| Binding {host,plugin,leaf});
            // One resolution for the ordinary dependency per plugin release
            // within an installation. Other inputs may select a different leaf.
            // The shared-instance contract below covers divergent leaves within one installation.
            if scopes[0].plugin == scopes[1].plugin {
                scopes[1].leaf = scopes[0].leaf;
            }
            scopes
        });
        let requests = intent.map(|(host, plugin)| Request {host,plugin});
        for target in [MergeTarget::Ours, MergeTarget::Theirs] { check(inputs, requests, target); }
    }
}

#[test]
fn merging_peer_contexts_cannot_discard_a_selected_ordinary_child() {
    let config = WorkspaceConfig::default();
    // Only the ancestor supplies the final host. Both sides supply the same
    // plugin release, previously installed with different host peers.
    for first in 1..=3 {
        for second in 1..=3 {
            let inputs = [
                Binding {
                    host: 1,
                    plugin: 1,
                    leaf: first,
                },
                Binding {
                    host: 3,
                    plugin: 1,
                    leaf: second,
                },
            ];
            let sides = branch(inputs);
            let base = branch(
                [Binding {
                    host: 2,
                    plugin: 2,
                    leaf: 1,
                }; 2],
            );
            let manifests = IMPORTERS
                .map(|id| {
                    (
                        id.to_owned(),
                        json!({"dependencies":{"host":"2.0.0","plugin":"1.0.0"}}),
                    )
                })
                .into();
            let context = MergeContext {
                target: MergeTarget::Ours,
                manifests: &manifests,
                configuration: &config,
                configurations: [&config; 3],
                patches: &BTreeMap::new(),
                registry: None,
            };
            let result = merge(&base, &sides, &sides, Some(&context));
            if first == second {
                let out = result.unwrap();
                for importer in IMPORTERS {
                    assert!(observes(
                        out.project().unwrap(),
                        importer,
                        Request {
                            host: Some(2),
                            plugin: Some(1)
                        },
                        Binding {
                            host: 2,
                            plugin: 1,
                            leaf: first
                        }
                    ));
                }
            } else {
                assert!(
                    matches!(result, Err(LockfileError::ResolutionRequired { .. })),
                    "{result:?}"
                );
            }
        }
    }
}

#[test]
fn both_target_branches_break_a_real_tie_in_each_workspace() {
    let b = |host, plugin, leaf| Binding { host, plugin, leaf };
    let inputs = [
        [b(3, 1, 1), b(1, 3, 3)],
        [b(1, 2, 1), b(2, 1, 2)],
        [b(2, 3, 1), b(3, 2, 2)],
    ];
    for target in [MergeTarget::Ours, MergeTarget::Theirs] {
        check(
            inputs,
            [Request {
                host: None,
                plugin: None,
            }; 2],
            target,
        );
    }
}

#[test]
fn a_newly_rebound_importer_keeps_an_existing_target_instance_ordinary_child() {
    // App needs plugin 2 from Theirs, rebound under its retained host 1.
    // The root already has that exact instance in the target branch with
    // leaf 1; the newly rebound donor's leaf 2 must not overwrite it.
    let b = |host, plugin, leaf| Binding { host, plugin, leaf };
    let [base, ours, theirs] = [
        [b(1, 1, 1), b(1, 1, 1)],
        [b(1, 2, 1), b(1, 1, 1)],
        [b(1, 1, 1), b(2, 2, 2)],
    ]
    .map(branch);
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"dependencies":{"host":"*","plugin":"*"}}),
        ),
        (
            "app".into(),
            json!({"dependencies":{"host":"*","plugin":"2.0.0"}}),
        ),
    ]);
    let config = WorkspaceConfig::default();
    let context = MergeContext {
        target: MergeTarget::Ours,
        manifests: &manifests,
        configuration: &config,
        configurations: [&config; 3],
        patches: &BTreeMap::new(),
        registry: None,
    };
    let out = merge(&base, &ours, &theirs, Some(&context)).unwrap();
    let expected = json!({
        "importers":{
            ".":{"dependencies":{"host":{"specifier":"*","version":"1.0.0"},
                "plugin":{"specifier":"*","version":"2.0.0(host@1.0.0)"}}},
            "app":{"dependencies":{"host":{"specifier":"*","version":"1.0.0"},
                "plugin":{"specifier":"2.0.0","version":"2.0.0(host@1.0.0)"}}}
        },
        "packages":{
            "host@1.0.0":{"resolution":{"integrity":"sha512-host-1.0.0"}},
            "plugin@2.0.0":{"resolution":{"integrity":"sha512-plugin-2.0.0"},"peerDependencies":{"host":"*"}},
            "leaf@1.0.0":{"resolution":{"integrity":"sha512-leaf-1.0.0"}}
        },
        "snapshots":{
            "host@1.0.0":{},"leaf@1.0.0":{},
            "plugin@2.0.0(host@1.0.0)":{"dependencies":{"host":"1.0.0","leaf":"1.0.0"}}
        }
    });
    let doc = out.project().unwrap();
    for section in ["importers", "packages", "snapshots"] {
        assert_eq!(doc[section], expected[section], "{section}");
    }
    out.validate(locksmith::ValidateOptions {
        no_orphans: true,
        ..Default::default()
    })
    .unwrap();
}
