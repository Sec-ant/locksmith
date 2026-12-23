use super::super::{Lockfile, Value, json, lock};
use super::roundtrip;
use locksmith::{FormatOptions, WorkspaceConfig, merge};
use std::collections::BTreeMap;

fn peer_instances() -> Value {
    let project = |host: &str| json!({"dependencies":{"host":host,"outer":"1.0.0","peer":"1.0.0"}});
    let peer = |host: &str| json!({"peerDependencies":{"host":{"version":host}}});
    let outer = |host: &str| json!({"peerDependencies":{"host":{"version":host},"peer":{"version":"1.0.0","with":{"host":host}}}});
    json!({"lockfileVersion":"13.0","projects":{".":{},"one":project("1.0.0"),"two":project("2.0.0")},
    "packages":{
        "host@1.0.0":{"integrity":"sha512-one"},
        "host@2.0.0":{"integrity":"sha512-two"},
        "peer@1.0.0":{"integrity":"sha512-peer","peerDependencies":{"host":"*"},"snapshots":[peer("1.0.0"),peer("2.0.0")]},
        "outer@1.0.0":{"integrity":"sha512-outer","peerDependencies":{"host":"*","peer":"*"},"dependencies":{"common":"1.0.0"},
            "snapshots":[outer("1.0.0"),outer("2.0.0")]},
        "common@1.0.0":{"integrity":"sha512-common"}
    }})
}

#[test]
fn nested_peer_selectors_survive_shared_edges_and_hashed_suffixes() {
    let mut doc = peer_instances();
    for hashed in [false, true] {
        if hashed {
            doc["settings"] = json!({"peersSuffixMaxLength":3});
        }
        let input = lock(doc.clone());
        let graph = input.project().unwrap();
        for (app, host) in [("one", "1.0.0"), ("two", "2.0.0")] {
            let deps = &graph["importers"][app]["dependencies"];
            let key = deps["outer"]["version"].as_str().unwrap();
            let peer = deps["peer"]["version"].as_str().unwrap();
            assert_eq!(key.contains("host@"), !hashed);
            let outer = &graph["snapshots"][format!("outer@{key}")]["dependencies"];
            assert_eq!(outer["common"], "1.0.0");
            assert_eq!(outer["host"], host);
            assert_eq!(outer["peer"], peer);
            assert_eq!(
                graph["snapshots"][format!("peer@{peer}")]["dependencies"]["host"],
                host
            );
        }
        roundtrip(&input);
    }
}

#[test]
fn explicit_selection_beats_the_implicit_provider_and_peer_cycles_terminate() {
    let mut doc = peer_instances();
    doc["projects"]["."]["dependencies"] =
        json!({"host":"1.0.0","peer":{"specifier":"1.0.0","with":{"host":"2.0.0"}}});
    let input = lock(doc);
    assert_eq!(
        input.project().unwrap()["importers"]["."]["dependencies"]["peer"]["version"],
        "1.0.0(host@2.0.0)"
    );
    assert!(roundtrip(&input).contains("\"with\": {"));
    let cycle = lock(
        json!({"lockfileVersion":"13.0","projects":{".":{"dependencies":{"a":"1.0.0","b":"1.0.0"}}},
        "packages":{
           "a@1.0.0":{"integrity":"sha512-a","peerDependencies":{"b":{"specifier":"*","version":"1.0.0"}}},
           "b@1.0.0":{"integrity":"sha512-b","peerDependencies":{"a":{"specifier":"*","version":"1.0.0"}}}
        }}),
    );
    let snapshots = &cycle.project().unwrap()["snapshots"];
    assert_eq!(
        snapshots["a@1.0.0(b@1.0.0)"]["dependencies"]["b"],
        "1.0.0(a@1.0.0)"
    );
    roundtrip(&cycle);
}

#[test]
fn a_transitive_peer_is_not_an_ordinary_edge_and_an_unbound_optional_peer_propagates() {
    let input = lock(
        json!({"lockfileVersion":"13.0","projects":{".":{"dependencies":{"consumer":"1.0.0","host":"1.0.0"}}},
        "packages":{
            "consumer@1.0.0":{"integrity":"sha512-c","dependencies":{"plugin":"1.0.0"},"peerDependencies":{"host":{"version":"1.0.0","below":true}}},
            "plugin@1.0.0":{"integrity":"sha512-p","peerDependencies":{"host":{"specifier":"*","version":"1.0.0","optional":true},"extra":{"specifier":"*","optional":true}}},
            "host@1.0.0":{"integrity":"sha512-h"}
        }}),
    );
    let records = &input.project().unwrap()["snapshots"];
    let consumer = &records["consumer@1.0.0(host@1.0.0)"];
    assert!(consumer["dependencies"].get("host").is_none());
    assert_eq!(
        consumer["transitivePeerDependencies"],
        json!(["extra", "host"])
    );
    assert_eq!(
        records["plugin@1.0.0(host@1.0.0)"]["optionalDependencies"]["host"],
        "1.0.0"
    );
    roundtrip(&input);
}

#[test]
fn explicit_unbound_sets_and_different_optional_flags_survive_a_merge() {
    let base = peer_instances();
    let mut ours = base.clone();
    ours["packages"]["peer@1.0.0"]["snapshots"][0]["unboundPeerDependencies"] = json!(["outside"]);
    let mut theirs = base.clone();
    theirs["projects"]["two"] = json!({"dependencies":{"host":"2.0.0"},"optionalDependencies":{"peer":"1.0.0","outer":"1.0.0"}});
    theirs["packages"]["peer@1.0.0"]["snapshots"][1]["optional"] = true.into();
    theirs["packages"]["outer@1.0.0"]["snapshots"][1]["optional"] = true.into();
    theirs["packages"]["peer@1.0.0"]["snapshots"][1]["dependencies"] = json!({"common":"1.0.0"});
    let input = merge(&lock(base), &lock(ours), &lock(theirs), None).unwrap();
    let records = &input.project().unwrap()["snapshots"];
    assert_eq!(
        records["peer@1.0.0(host@1.0.0)"]["transitivePeerDependencies"],
        json!(["outside"])
    );
    assert!(records["peer@1.0.0(host@1.0.0)"].get("optional").is_none());
    assert_eq!(records["peer@1.0.0(host@2.0.0)"]["optional"], true);
    assert_eq!(
        records["peer@1.0.0(host@2.0.0)"]["dependencies"]["common"],
        "1.0.0"
    );
    assert!(
        records["peer@1.0.0(host@1.0.0)"]
            .get("dependencies")
            .unwrap()
            .get("common")
            .is_none()
    );
    roundtrip(&input);
}

#[test]
fn missing_peers_are_reported_as_graph_errors_including_aliases() {
    for version in ["2.0.0", "other@2.0.0"] {
        let input = lock(
            json!({"lockfileVersion":"13.0","projects":{".":{"dependencies":{"plugin":"1.0.0"}}},
            "packages":{"plugin@1.0.0":{"integrity":"sha512-p","peerDependencies":{"host":{"specifier":"*","version":version}}}}}),
        );
        // Formatting an incomplete graph must preserve the missing pin for repair.
        let text = input
            .to_yaml(FormatOptions {
                canonical: true,
                ..Default::default()
            })
            .unwrap();
        assert!(Lockfile::parse(&text).unwrap().documents_equal(&input));
        assert!(matches!(
            input.validate(Default::default()),
            Err(locksmith::LockfileError::InvalidGraph(_))
        ));
    }
}

#[test]
fn selectors_disambiguate_nested_versions_and_choose_a_specific_child_in_a_package() {
    let mut doc = peer_instances();
    doc["projects"]["."] = json!({"dependencies":{
        "host":"1.0.0",
        "outer":{"specifier":"1.0.0","with":{"peer":{"version":"1.0.0","with":{"host":"2.0.0"}}}},
        "parent":"1.0.0"
    }});
    doc["packages"]["parent@1.0.0"] = json!({"integrity":"sha512-parent","dependencies":{"host":"1.0.0","peer":{"version":"1.0.0","with":{"host":"2.0.0"}}}});
    let input = lock(doc.clone());
    let graph = input.project().unwrap();
    let outer = graph["importers"]["."]["dependencies"]["outer"]["version"]
        .as_str()
        .unwrap();
    assert_eq!(
        graph["snapshots"][format!("outer@{outer}")]["dependencies"]["host"],
        "2.0.0"
    );
    assert_eq!(
        graph["snapshots"]["parent@1.0.0"]["dependencies"]["peer"],
        "1.0.0(host@2.0.0)"
    );
    roundtrip(&input);
    doc["settings"] = json!({"dedupePeers":true});
    let flat = lock(doc);
    assert_eq!(
        flat.project().unwrap()["importers"]["."]["dependencies"]["outer"]["version"],
        "1.0.0(host@2.0.0)(peer@1.0.0)"
    );
    roundtrip(&flat);
}

#[test]
fn peer_providers_can_be_the_parent_or_come_from_a_distant_ancestor() {
    let host = |version: &str| json!({"integrity":format!("sha512-host-{version}"),"dependencies":{"adapter":"1.0.0"}});
    let mut doc = json!({"lockfileVersion":"13.0","projects":{".":{"dependencies":{"host":"2.0.0","alternative":"npm:host@1.0.0"}}},
    "packages":{
      "host@1.0.0":host("1"),"host@2.0.0":host("2"),
      "adapter@1.0.0":{"integrity":"sha512-plugin","peerDependencies":{"host":"*"},"snapshots":[
          {"peerDependencies":{"host":{"version":"1.0.0"}}},{"peerDependencies":{"host":{"version":"2.0.0"}}}
      ]}
    }});
    let input = lock(doc.clone());
    assert_eq!(
        input.project().unwrap()["snapshots"]["host@2.0.0"]["dependencies"]["adapter"],
        "1.0.0(host@2.0.0)"
    );
    roundtrip(&input);
    doc["projects"]["."]["dependencies"]["adapter"] = "1.0.0".into();
    doc["projects"]["."]["dependencies"]["parent"] = "1.0.0".into();
    doc["packages"]["parent@1.0.0"] =
        json!({"integrity":"sha512-parent","dependencies":{"leaf":"1.0.0"}});
    doc["packages"]["leaf@1.0.0"] = json!({"integrity":"sha512-leaf","peerDependencies":{"adapter":{"specifier":"*","version":"1.0.0"}}});
    let linked = lock(doc);
    let graph = linked.project().unwrap();
    let leaf = graph["snapshots"]["parent@1.0.0"]["dependencies"]["leaf"]
        .as_str()
        .unwrap();
    assert_eq!(
        graph["snapshots"][format!("leaf@{leaf}")]["dependencies"]["adapter"],
        "1.0.0(host@2.0.0)"
    );
    roundtrip(&linked);
}

#[test]
fn merging_a_release_and_a_host_upgrade_recovers_hashed_transitive_peers() {
    let hash = "8bb148fc50176f63276ffcd127c5377ca047ee96d9bd71532f12ba3f8a550284";
    let branch = |release: &str, host: &str| {
        lock(
            json!({"lockfileVersion":"13.0","settings":{"peersSuffixMaxLength":3,"patchedDependencies":{"wrapper":hash}},
                "projects":{".":{"dependencies":{"host":host,"wrapper":{"specifier":"*","version":release}}}},
                "packages":{
                    format!("host@{host}"):{"integrity":format!("sha512-host-{host}")},
                    format!("wrapper@{release}"):{"integrity":format!("sha512-wrapper-{release}"),
                        "dependencies":{"inner":"1.0.0","bridge":"1.0.0","local":"link:../local"},"peerDependencies":{"host":{"version":host,"below":true}}},
                    "bridge@1.0.0":{"integrity":"sha512-bridge","dependencies":{"inner":"1.0.0"},"peerDependencies":{"host":{"version":host,"below":true}}},
                    "inner@1.0.0":{"integrity":"sha512-inner","dependencies":{"plugin":"1.0.0"},
                        "peerDependencies":{"host":{"version":host,"below":true}}},
                    "plugin@1.0.0":{"integrity":"sha512-plugin",
                        "peerDependencies":{"host":{"specifier":"*","version":host},"optional":{"specifier":"*","optional":true}}}
                }
            }),
        )
    };
    let base = branch("1.0.0", "1.0.0");
    let ours = branch("2.0.0", "1.0.0");
    let theirs = branch("1.0.0", "2.0.0");
    let result = merge(&base, &ours, &theirs, None).unwrap();
    roundtrip(&result);
    let doc = result.project().unwrap();
    let v = doc["importers"]["."]["dependencies"]["wrapper"]["version"]
        .as_str()
        .unwrap();
    assert!(v.starts_with(&format!("2.0.0(patch_hash={hash})(")));
    let inner = &doc["snapshots"][format!("wrapper@{v}")]["dependencies"]["inner"];
    let plugin =
        &doc["snapshots"][format!("inner@{}", inner.as_str().unwrap())]["dependencies"]["plugin"];
    assert_eq!(
        doc["snapshots"][format!("plugin@{}", plugin.as_str().unwrap())]["dependencies"]["host"],
        "2.0.0"
    );
}

#[test]
fn file_and_link_providers_round_trip_even_when_a_path_needs_encoding() {
    for provider in [
        "link:..",
        "link:../a//b",
        "link:../host)",
        "link:../(dev)/host",
        "file:vendor/(ui)/lib",
    ] {
        let mut doc = json!({"lockfileVersion":"13.0","projects":{".":{"dependencies":{"plugin":"1.0.0","host":provider}}},
            "packages":{"plugin@1.0.0":{"integrity":"sha512-plugin","peerDependencies":{"host":{"specifier":"*","version":provider}}}}
        });
        if provider.starts_with("file:") {
            doc["packages"][format!("host@{provider}")] = json!({});
        }
        let parsed = lock(doc);
        let rendered = roundtrip(&parsed);
        assert!(rendered.contains(provider));
    }
}

#[test]
fn shared_snapshot_fields_preserve_specific_edges_and_explicit_directory_selectors() {
    let mut doc = peer_instances();
    doc["packages"]["companion@1.0.0"] = json!({"integrity":"sha512-companion"});
    let peer = &mut doc["packages"]["peer@1.0.0"];
    peer["peerDependencies"]["companion"] = json!({"specifier":"*","version":"1.0.0"});
    peer["optional"] = true.into();
    peer["dependencies"] = json!({"common":"1.0.0"});
    peer["snapshots"][0]["dependencies"] = json!({"leaf":"1.0.0"});
    doc["packages"]["leaf@1.0.0"] = json!({"integrity":"sha512-leaf"});
    doc["projects"]["."]["dependencies"] = json!({"dir":"file:local"});
    doc["packages"]["dir@file:local"] = json!({
        "dependencies":{"peer":{"specifier":"*","version":"1.0.0","with":{"host":"2.0.0"}}}
    });
    let input = lock(doc);
    let snapshots = &input.project().unwrap()["snapshots"];
    let selected = snapshots["dir@file:local"]["dependencies"]["peer"]
        .as_str()
        .unwrap();
    let dependencies = &snapshots[format!("peer@{selected}")]["dependencies"];
    assert_eq!(dependencies["host"], "2.0.0");
    assert_eq!(dependencies["companion"], "1.0.0");
    roundtrip(&input);
}

#[test]
fn rebinding_a_peer_on_a_cycle_does_not_duplicate_the_provider_context() {
    for extension_peer in [
        json!({"specifier":"*","version":"1.0.0"}),
        json!({"optional":true,"version":"1.0.0"}),
    ] {
        let branch = |release: &str, host: &str| {
            lock(json!({
                "lockfileVersion":"13.0","projects":{".":{"dependencies":{
                    "wrapper":{"specifier":"*","version":release},"engine":host,"extension":"1.0.0"
                }}},
                "packages":{
                    format!("wrapper@{release}"):{"integrity":format!("sha512-wrapper-{release}"),
                        "peerDependencies":{"engine":{"version":host,"below":true}},"dependencies":{"plugin":"1.0.0"}},
                    "plugin@1.0.0":{"integrity":"sha512-plugin","peerDependencies":{"engine":{"specifier":"*","version":host}}},
                    format!("engine@{host}"):{"integrity":format!("sha512-engine-{host}"),"peerDependencies":{"extension":extension_peer}},
                    "extension@1.0.0":{"integrity":"sha512-extension","peerDependencies":{"engine":{"specifier":"*","version":host}}}
                }
            }))
        };
        let base = branch("1.0.0", "1.0.0");
        let left = branch("2.0.0", "1.0.0");
        let right = branch("1.0.0", "2.0.0");
        let config = WorkspaceConfig::default();
        let manifests = BTreeMap::from([(
            ".".into(),
            json!({"dependencies":{"engine":"2.0.0","extension":"1.0.0","wrapper":"*"}}),
        )]);
        let context = locksmith::MergeContext {
            target: locksmith::MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&config; 3],
            configuration: &config,
            patches: &BTreeMap::new(),
            registry: None,
        };
        let result = merge(&base, &left, &right, Some(&context)).unwrap();
        let doc = result.project().unwrap();
        assert_eq!(
            doc["importers"]["."]["dependencies"]["wrapper"]["version"],
            "2.0.0(engine@2.0.0)"
        );
        assert_eq!(
            doc["snapshots"]["plugin@1.0.0(engine@2.0.0)"]["dependencies"]["engine"],
            "2.0.0(extension@1.0.0)"
        );
        roundtrip(&result);
    }
}

#[test]
fn a_direct_alias_can_also_identify_a_transitive_peer_in_each_variant() {
    let mut doc = peer_instances();
    let outer = &mut doc["packages"]["outer@1.0.0"];
    outer["peerDependencies"] = json!({"host":"*"});
    for (i, host) in ["1.0.0", "2.0.0"].iter().enumerate() {
        let variant = &mut outer["snapshots"][i];
        variant["peerDependencies"]
            .as_object_mut()
            .unwrap()
            .remove("peer");
        let edge = json!({"version":"peer@1.0.0","with":{"host":host}});
        variant["dependencies"]["alias"] = edge.clone();
        variant["peerDependencies"]["alias"] = edge;
        variant["peerDependencies"]["alias"]["below"] = true.into();
    }
    let input = lock(doc);
    let text = roundtrip(&input);
    let again = Lockfile::parse(&text).unwrap();
    for (id, host) in [("one", "1.0.0"), ("two", "2.0.0")] {
        let doc = again.project().unwrap();
        let outer = doc["importers"][id]["dependencies"]["outer"]["version"]
            .as_str()
            .unwrap();
        assert_eq!(
            doc["snapshots"][format!("outer@{outer}")]["dependencies"]["alias"],
            format!("peer@1.0.0(host@{host})")
        );
    }
}

#[test]
fn a_selector_exceeding_pnpms_nesting_limit_fails_before_expansion() {
    let mut doc = json!({"lockfileVersion":"13.0","settings":{"peersSuffixMaxLength":16},
        "projects":{"one":{"dependencies":{"host":"1.0.0"}},"two":{"dependencies":{"host":"2.0.0"}}},
        "packages":{"host@1.0.0":{"integrity":"sha512-one"},"host@2.0.0":{"integrity":"sha512-two"}}});
    // Each level is unambiguous by scope, but naming a specific instance
    // would require one more nested "with" than the previous level.
    for i in 0..33 {
        let name = format!("layer-{i}");
        let mut record =
            json!({"integrity":"sha512-layer","peerDependencies":{"host":"*"},"snapshots":[]});
        let previous = format!("layer-{}", i - 1);
        if i > 0 {
            record["peerDependencies"][&previous] = "*".into();
        }
        for (id, host) in [("one", "1.0.0"), ("two", "2.0.0")] {
            doc["projects"][id]["dependencies"][&name] = "1.0.0".into();
            let mut peer = json!({"host":{"version":host}});
            if i > 0 {
                peer[&previous] = json!({"version":"1.0.0"});
            }
            record["snapshots"]
                .as_array_mut()
                .unwrap()
                .push(json!({"peerDependencies":peer}));
        }
        doc["packages"][format!("{name}@1.0.0")] = record;
    }
    let input = lock(doc);
    let error = input
        .to_yaml(FormatOptions {
            canonical: true,
            ..Default::default()
        })
        .unwrap_err();
    assert!(
        error.to_string().contains("peer selector too large"),
        "{error}"
    );
}

#[test]
fn a_cycle_through_an_alias_does_not_flatten_unrelated_consumers() {
    let deps = |plugin: &str, engine: &str| {
        json!({
            "alias":format!("npm:engine@{engine}"),"plugin":plugin,"observer":"1.0.0"
        })
    };
    let branch = |plugin: &str, engine: &str| {
        lock(
            json!({"lockfileVersion":"13.0","projects":{".":{"dependencies":deps(plugin, engine)}},"packages":{
                format!("engine@{engine}"):{"integrity":format!("sha512-engine-{engine}"),"peerDependencies":{"plugin":{"specifier":"*","version":plugin}}},
                format!("plugin@{plugin}"):{"integrity":format!("sha512-plugin-{plugin}"),"peerDependencies":{"alias":{"specifier":"*","version":format!("engine@{engine}")}}},
                "observer@1.0.0":{"integrity":"sha512-observer","peerDependencies":{"alias":{"specifier":"*","version":format!("engine@{engine}")},"absent":{"specifier":"*","optional":true}}}
            }}),
        )
    };
    let config = WorkspaceConfig::default();
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":deps("2.0.0","2.0.0")}))]);
    let context = locksmith::MergeContext {
        target: locksmith::MergeTarget::Ours,
        manifests: &manifests,
        configurations: [&config; 3],
        configuration: &config,
        patches: &BTreeMap::new(),
        registry: None,
    };
    let result = merge(
        &branch("1.0.0", "1.0.0"),
        &branch("2.0.0", "1.0.0"),
        &branch("1.0.0", "2.0.0"),
        Some(&context),
    )
    .unwrap();
    let pins = &result.project().unwrap()["importers"]["."]["dependencies"];
    assert_eq!(pins["plugin"]["version"], "2.0.0(engine@2.0.0)");
    assert_eq!(
        pins["observer"]["version"],
        "1.0.0(engine@2.0.0(plugin@2.0.0))"
    );
    roundtrip(&result);
}

#[test]
fn a_linked_peer_can_distinguish_variants_without_a_package_record() {
    let input = lock(json!({"lockfileVersion":"13.0",
        "projects":{".":{},"first":{"dependencies":{"plugin":{"specifier":"1.0.0","with":{"host":"link:a"}}}},
            "second":{"dependencies":{"plugin":{"specifier":"1.0.0","with":{"host":"link:b"}}}}},
        "packages":{"plugin@1.0.0":{"integrity":"sha512-plugin","peerDependencies":{"host":"*"},"snapshots":[
            {"peerDependencies":{"host":{"version":"link:a"}}},
            {"peerDependencies":{"host":{"version":"link:b"}}}
        ]}}
    }));
    let graph = input.project().unwrap();
    for (project, link) in [("first", "link:a"), ("second", "link:b")] {
        let version = graph["importers"][project]["dependencies"]["plugin"]["version"]
            .as_str()
            .unwrap();
        assert_eq!(
            graph["snapshots"][format!("plugin@{version}")]["dependencies"]["host"],
            link
        );
    }
    roundtrip(&input);
}

#[test]
fn a_deduplicated_child_does_not_bind_its_provider_in_an_unbound_parent() {
    for (limit, flat) in [(4, true), (4, false), (1000, false)] {
        for host in ["real@1.0.0", "link:../host"] {
            let mut doc = json!({
                "lockfileVersion":"13.0",
                "settings":{"dedupePeers":flat,"peersSuffixMaxLength":limit},
                "projects":{".":{"dependencies":{"wrapper":"1.0.0"}}},
                "packages":{
                    "wrapper@1.0.0":{"integrity":"sha512-wrapper","dependencies":{"child":"1.0.0"},
                        "peerDependencies":{"host":{"specifier":"*","version":host}},
                        "unboundPeerDependencies":["x"]},
                    "child@1.0.0":{"integrity":"sha512-child",
                        "peerDependencies":{"x":{"specifier":"*","version":"1.0.0"}}},
                    "x@1.0.0":{"integrity":"sha512-x"}
                }
            });
            if host == "real@1.0.0" {
                doc["packages"][host] = json!({"integrity":"sha512-host"});
            }
            let input = lock(doc);
            roundtrip(&input);
        }
    }
}

#[test]
fn a_peer_extension_can_introduce_its_optional_types_peer() {
    use locksmith::{ConvergeOptions, converge};
    let runner = "13.0.0-alpha.0".parse().unwrap();
    let config = |settings: Value| WorkspaceConfig::from_pnpm_version(&settings, &runner).unwrap();
    let before = config(json!({}));
    let after =
        config(json!({"packageExtensions":{"is-even@1.0.0":{"peerDependencies":{"kleur":"^4"}}}}));
    let options = ConvergeOptions {
        baseline_configuration: Some(&before),
        configuration: Some(&after),
        ..Default::default()
    };
    let mut doc = json!({
        "lockfileVersion":"13.0",
        "settings":{"addMissingPeerTypes":true,"autoDedupe":true,"autoInstallPeers":true,
            "dedupeInjectedDeps":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":false},
        "projects":{".":{"dependencies":{"is-even":"1.0.0","kleur":"4.1.4"}}},
        "packages":{"is-even@1.0.0":{"integrity":"sha512-even"},"kleur@4.1.4":{"integrity":"sha512-kleur"}}
    });
    let base = lock(doc.clone());
    // Checksum written by pnpm 13.0.0-alpha.0 for the extension above.
    doc["settings"]["packageExtensionsChecksum"] =
        "sha256-O+dSbnrgG9ejGRoWe60lSeF318ONva1UUUD8kVDneKI=".into();
    doc["packages"]["is-even@1.0.0"]["peerDependencies"] = json!({
        "kleur":{"specifier":"^4","version":"4.1.4"},
        "@types/kleur":{"specifier":"*","optional":true}
    });
    let installed = lock(doc.clone());
    let result = converge(&base, &installed, &[], options).unwrap();
    assert_eq!(result.project(), installed.project());
    roundtrip(&result);
    doc["packages"]["is-even@1.0.0"]["peerDependencies"]["@types/kleur"]["specifier"] = "^2".into();
    assert!(converge(&base, &lock(doc), &[], options).is_err());
}

#[test]
fn rebinding_an_alias_flattens_only_the_selected_providers_cycle() {
    for cycle in ["1.0.0", "2.0.0"] {
        let deps = |plugin: &str, engine: &str| json!({"x":format!("npm:engine@{engine}"),"plugin":plugin,"c":"1.0.0"});
        let branch = |plugin: &str, engine: &str| {
            let peers = if engine == cycle {
                json!({"plugin":{"specifier":"*","version":plugin}})
            } else {
                json!({"c":{"specifier":"*","version":"1.0.0"}})
            };
            lock(
                json!({"lockfileVersion":"13.0","projects":{".":{"dependencies":deps(plugin,engine)}},"packages":{
                    format!("engine@{engine}"):{"integrity":format!("sha512-engine-{engine}"),"peerDependencies":peers},
                    format!("plugin@{plugin}"):{"integrity":format!("sha512-plugin-{plugin}"),"peerDependencies":{"x":{"specifier":"*","version":format!("engine@{engine}")}}},
                    "c@1.0.0":{"integrity":"sha512-c"}
                }}),
            )
        };
        let cfg = WorkspaceConfig::default();
        let ctx = locksmith::MergeContext {
            target: locksmith::MergeTarget::Ours,
            manifests: &BTreeMap::from([(
                ".".into(),
                json!({"dependencies":deps("2.0.0","2.0.0")}),
            )]),
            configurations: [&cfg; 3],
            configuration: &cfg,
            patches: &BTreeMap::new(),
            registry: None,
        };
        let result = merge(
            &branch("1.0.0", "1.0.0"),
            &branch("2.0.0", "1.0.0"),
            &branch("1.0.0", "2.0.0"),
            Some(&ctx),
        )
        .unwrap();
        let expected = branch("2.0.0", "2.0.0");
        for section in ["importers", "snapshots"] {
            assert_eq!(
                result.project().unwrap()[section],
                expected.project().unwrap()[section]
            );
        }
        roundtrip(&result);
    }
}

#[test]
fn a_hashed_suffix_binds_only_the_peers_that_contributed_to_the_identity() {
    let input = lock(json!({
        "lockfileVersion":"13.0","settings":{"peersSuffixMaxLength":0},
        "projects":{".":{"dependencies":{"plugin":"1.0.0","engine":"1.0.0"}}},
        "packages":{
            "plugin@1.0.0":{"integrity":"sha512-plugin","dependencies":{"host":"1.0.0"},
                "peerDependencies":{"host":"*","engine":{"specifier":"*","version":"1.0.0"}}},
            "host@1.0.0":{"integrity":"sha512-host"},
            "engine@1.0.0":{"integrity":"sha512-engine"}
        }
    }));
    let output: Value = serde_saphyr::from_str(&roundtrip(&input)).unwrap();
    let plugin = &output["packages"]["plugin@1.0.0"];
    assert_eq!(plugin["dependencies"]["host"], "1.0.0");
    assert_eq!(plugin["peerDependencies"]["host"], "*");
}

fn flat_document(host: &str) -> Value {
    json!({
        "lockfileVersion":"13.0","settings":{"dedupePeers":true},
        "projects":{".":{"dependencies":{
            "consumer":"1.0.0","first":{"specifier":"npm:engine@1.0.0","version":"engine@1.0.0","with":{"host":"1.0.0"}},
            "second":{"specifier":"npm:engine@1.0.0","version":"engine@1.0.0","with":{"host":"2.0.0"}}
        }}},
        "packages":{
            "consumer@1.0.0":{"integrity":"sha512-consumer","peerDependencies":{"engine":{"version":"1.0.0","below":true,"with":{"host":host}}}},
            "engine@1.0.0":{"integrity":"sha512-engine","peerDependencies":{"host":"*"},"snapshots":[
                {"peerDependencies":{"host":{"version":"1.0.0"}}},{"peerDependencies":{"host":{"version":"2.0.0"}}}
            ]},
            "host@1.0.0":{"integrity":"sha512-host-1"},"host@2.0.0":{"integrity":"sha512-host-2"}
        }
    })
}

fn flat_choice(host: &str) -> Lockfile {
    lock(flat_document(host))
}

#[test]
fn flat_transitive_bindings_keep_explicit_provider_variants() {
    let input = flat_choice("2.0.0");
    let output: Value = serde_saphyr::from_str(&roundtrip(&input)).unwrap();
    assert_eq!(
        output["packages"]["consumer@1.0.0"]["peerDependencies"]["engine"]["with"]["host"],
        "2.0.0"
    );
}

#[test]
fn an_independent_below_choice_survives_readers_with_other_provider_variants() {
    let branch = |host, extra: bool, split: bool| {
        let mut doc = flat_document(host);
        doc["settings"]["autoInstallPeers"] = true.into();
        doc["settings"]["excludeLinksFromLockfile"] = false.into();
        doc["projects"]["app"] = json!({});
        if extra {
            doc["projects"]["app"] = json!({"dependencies":{"leaf":"1.0.0"}});
            doc["packages"]["leaf@1.0.0"] = json!({"integrity":"sha512-leaf"});
        }
        for (name, host) in [("reader", "1.0.0"), ("second-reader", "2.0.0")] {
            if split || name == "reader" {
                doc["packages"]["consumer@1.0.0"]["dependencies"][name] = "1.0.0".into();
                doc["packages"][format!("{name}@1.0.0")] = json!({
                    "integrity":format!("sha512-{name}"), "peerDependencies":{
                        "engine":{"specifier":"*","version":"1.0.0","with":{"host":host}}
                    }
                });
            }
        }
        lock(doc)
    };
    let config = WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"dependencies":{"consumer":"1.0.0",
            "first":"npm:engine@1.0.0","second":"npm:engine@1.0.0"}}),
        ),
        ("app".into(), json!({"dependencies":{"leaf":"1.0.0"}})),
    ]);
    for split in [false, true] {
        let base = branch("1.0.0", false, split);
        let other = branch("1.0.0", true, split);
        let changed = branch("2.0.0", false, split);
        let expected = branch("2.0.0", true, split);
        for target in [locksmith::MergeTarget::Ours, locksmith::MergeTarget::Theirs] {
            let result = merge(
                &base,
                &other,
                &changed,
                Some(&locksmith::MergeContext {
                    target,
                    manifests: &manifests,
                    configuration: &config,
                    configurations: [&config; 3],
                    patches: &BTreeMap::new(),
                    registry: None,
                }),
            )
            .unwrap();
            let actual = Lockfile::parse(&roundtrip(&result)).unwrap();
            assert!(actual.documents_equal(&expected));
        }
    }
}

#[test]
fn a_large_suffix_setting_cannot_expand_a_compact_peer_graph_without_bound() {
    let mut doc = json!({"lockfileVersion":"13.0","projects":{".":{"dependencies":{"a23":"1.0.0","b23":"1.0.0"}}}});
    for i in 0..24 {
        for name in ["a", "b"] {
            let mut record = json!({"integrity":"sha512-layer"});
            if i > 0 {
                for peer in ["a", "b"] {
                    record["peerDependencies"][format!("{peer}{}", i - 1)] =
                        json!({"specifier":"*","version":"1.0.0"});
                }
            }
            doc["packages"][format!("{name}{i}@1.0.0")] = record;
        }
    }
    // The normal threshold hashes long keys and preserves the same graph.
    roundtrip(&lock(doc.clone()));
    doc["settings"] = json!({"peersSuffixMaxLength":100_000_000});
    let error = Lockfile::parse(&doc.to_string()).unwrap_err();
    assert!(error.to_string().contains("peer key expansion"), "{error}");
}

#[test]
fn a_new_peer_instance_does_not_absorb_an_ordinary_dependency() {
    for (limit, additional) in [(0, 0), (0, 12), (1000, 0)] {
        let branch = |plugin: &str, engine: &str| {
            let mut doc = json!({
                "lockfileVersion":"13.0","settings":{"peersSuffixMaxLength":limit,"dedupePeers":true},
                "projects":{".":{"dependencies":{"plugin":plugin,"engine":engine}}},
                "packages":{
                    format!("plugin@{plugin}"):{"integrity":"sha512-plugin","dependencies":{"host":"1.0.0"},
                        "peerDependencies":{"host":"*","engine":{"specifier":"*","version":engine}}},
                    "host@1.0.0":{"integrity":"sha512-host"},
                    format!("engine@{engine}"):{"integrity":"sha512-engine"}
                }
            });
            for i in 0..additional {
                let name = format!("extra-{i}");
                doc["projects"]["."]["dependencies"][&name] = "1.0.0".into();
                doc["packages"][format!("{name}@1.0.0")] = json!({"integrity":"sha512-extra"});
                doc["packages"][format!("plugin@{plugin}")]["peerDependencies"][&name] =
                    json!({"specifier":"*","version":"1.0.0"});
            }
            lock(doc)
        };
        let result = merge(
            &branch("1.0.0", "1.0.0"),
            &branch("2.0.0", "1.0.0"),
            &branch("1.0.0", "2.0.0"),
            None,
        )
        .unwrap();
        let expected = branch("2.0.0", "2.0.0");
        assert_eq!(
            result.project().unwrap()["snapshots"],
            expected.project().unwrap()["snapshots"]
        );
        roundtrip(&result);
    }
}

#[test]
fn linked_peer_rebinding_preserves_literal_path_parentheses() {
    let branch = |plugin: &str, host: &str| {
        lock(json!({
            "lockfileVersion":"13.0","projects":{".":{"dependencies":{"plugin":plugin,"host":host}}},
            "packages":{format!("plugin@{plugin}"):{"integrity":"sha512-plugin","peerDependencies":{"host":{"specifier":"*","version":host}}}}
        }))
    };
    let old = "link:old";
    for (from, to) in [(old, "link:host)"), ("link:host)", old)] {
        let result = merge(
            &branch("1.0.0", from),
            &branch("2.0.0", from),
            &branch("1.0.0", to),
            None,
        )
        .unwrap();
        let expected = branch("2.0.0", to);
        assert_eq!(
            result.project().unwrap()["snapshots"],
            expected.project().unwrap()["snapshots"]
        );
        roundtrip(&result);
    }
}

#[test]
fn implicit_flat_peers_are_shared_after_project_selectors_settle() {
    let project = |version: &str| {
        json!({"dependencies":{
            "engine":{"specifier":"1.0.0","with":{"host":version}},
            "consumer":{"specifier":"1.0.0","with":{"tag":version}}
        }})
    };
    let input = lock(json!({
        "lockfileVersion":"13.0","settings":{"dedupePeers":true},
        "projects":{".":{},"one":project("1.0.0"),"two":project("2.0.0")},
        "packages":{
            "consumer@1.0.0":{"integrity":"sha512-consumer","peerDependencies":{"tag":"*","engine":{"version":"1.0.0","below":true}},"snapshots":[
                {"peerDependencies":{"tag":{"version":"1.0.0"}}},{"peerDependencies":{"tag":{"version":"2.0.0"}}}
            ]},
            "engine@1.0.0":{"integrity":"sha512-engine","peerDependencies":{"host":"*"},"snapshots":[
                {"peerDependencies":{"host":{"version":"1.0.0"}}},{"peerDependencies":{"host":{"version":"2.0.0"}}}
            ]},
            "host@1.0.0":{"integrity":"sha512-host-1"},"host@2.0.0":{"integrity":"sha512-host-2"},
            "tag@1.0.0":{"integrity":"sha512-tag-1"},"tag@2.0.0":{"integrity":"sha512-tag-2"}
        }
    }));
    let output: Value = serde_saphyr::from_str(&roundtrip(&input)).unwrap();
    assert_eq!(
        output["packages"]["consumer@1.0.0"]["peerDependencies"]["engine"],
        json!({"version":"1.0.0","below":true})
    );
}

#[test]
fn a_new_transitive_alias_uses_the_name_declared_by_its_child() {
    let branch = |wrapper: &str, host: &str| {
        lock(json!({
            "lockfileVersion":"13.0","projects":{".":{"dependencies":{"wrapper":wrapper,"alias":format!("npm:host@{host}")}}},
            "packages":{
                format!("host@{host}"):{"integrity":"sha512-host"},
                format!("wrapper@{wrapper}"):{"integrity":"sha512-wrapper","dependencies":{"plugin":"1.0.0"},
                    "peerDependencies":{"alias":{"version":format!("host@{host}"),"below":true}}},
                "plugin@1.0.0":{"integrity":"sha512-plugin",
                    "peerDependencies":{"alias":{"specifier":"*","version":format!("host@{host}")}}}
            }
        }))
    };
    let result = merge(
        &branch("1.0.0", "1.0.0"),
        &branch("2.0.0", "1.0.0"),
        &branch("1.0.0", "2.0.0"),
        None,
    )
    .unwrap();
    let output: Value = serde_saphyr::from_str(&roundtrip(&result)).unwrap();
    assert_eq!(
        output["packages"]["wrapper@2.0.0"]["peerDependencies"]["alias"],
        json!({"version":"host@2.0.0","below":true})
    );
}

#[test]
fn independently_updated_peers_apply_the_final_v13_hash_rule() {
    let branch = |host: &str, engine: &str| {
        lock(json!({
            "lockfileVersion":"13.0","projects":{".":{"dependencies":{"plugin":"1.0.0","host":host,"engine":engine}}},
            "packages":{
                format!("engine@{engine}"):{"integrity":"sha512-engine"},
                "plugin@1.0.0":{"integrity":"sha512-plugin","peerDependencies":{
                    "host":{"specifier":"*","version":host},"engine":{"specifier":"*","version":engine}
                }}
            }
        }))
    };
    for (from, to) in [("link:old", "link:host)"), ("link:host)", "link:old")] {
        let result = merge(
            &branch(from, "1.0.0"),
            &branch(to, "1.0.0"),
            &branch(from, "2.0.0"),
            None,
        )
        .unwrap();
        assert_eq!(
            result.project().unwrap()["snapshots"],
            branch(to, "2.0.0").project().unwrap()["snapshots"]
        );
        roundtrip(&result);
    }
}

#[test]
fn a_transitive_binding_can_mix_a_cyclic_peer_with_a_qualified_provider() {
    for limit in [0, 1000] {
        let branch = |d: &str, e: &str| {
            lock(
                json!({"lockfileVersion":"13.0","settings":{"peersSuffixMaxLength":limit},
                    "projects":{".":{"dependencies":{"wrapper":"1.0.0","a":"1.0.0","b":"1.0.0","c":"1.0.0","d":d,"e":e}}},
                    "packages":{
                        "wrapper@1.0.0":{"integrity":"sha512-wrapper","dependencies":{"a":"1.0.0"},
                            "peerDependencies":{"b":{"below":true,"version":"1.0.0"},
                                "c":{"below":true,"version":"1.0.0"},"e":{"below":true,"version":e}}},
                        "a@1.0.0":{"integrity":"sha512-a","peerDependencies":{
                            "b":{"specifier":"*","version":"1.0.0"},
                            "c":{"specifier":"*","version":"1.0.0"},
                            "e":{"specifier":"*","version":e}
                        }},
                        "b@1.0.0":{"integrity":"sha512-b","peerDependencies":{"a":{"specifier":"*","version":"1.0.0"}}},
                        "c@1.0.0":{"integrity":"sha512-c","peerDependencies":{"d":{"specifier":"*","version":d}}},
                        format!("d@{d}"):{"integrity":format!("sha512-d-{d}")},
                        format!("e@{e}"):{"integrity":format!("sha512-e-{e}")}
                    }
                }),
            )
        };
        let merged = merge(
            &branch("1.0.0", "1.0.0"),
            &branch("1.0.0", "2.0.0"),
            &branch("2.0.0", "1.0.0"),
            None,
        )
        .unwrap();
        assert_eq!(merged.project(), branch("2.0.0", "2.0.0").project());
        roundtrip(&merged);
    }
}

#[test]
fn an_alias_to_another_release_does_not_close_a_peer_cycle() {
    let branch = |c: &str, d: &str| {
        lock(json!({"lockfileVersion":"13.0",
            "projects":{".":{"dependencies":{"a":"1.0.0","x":"npm:b@1.0.0","y":"npm:a@2.0.0","c":c,"d":d}}},
            "packages":{
                "a@1.0.0":{"integrity":"sha512-a","peerDependencies":{"x":{"specifier":"*","version":"b@1.0.0"}}},
                "a@2.0.0":{"integrity":"sha512-a2"},
                "b@1.0.0":{"integrity":"sha512-b","peerDependencies":{
                    "y":{"specifier":"*","version":"a@2.0.0"},
                    "c":{"specifier":"*","version":c},
                    "d":{"specifier":"*","version":d}
                }},
                format!("c@{c}"):{"integrity":format!("sha512-c-{c}")},
                format!("d@{d}"):{"integrity":format!("sha512-d-{d}")}
            }
        }))
    };
    let merged = merge(
        &branch("1.0.0", "1.0.0"),
        &branch("2.0.0", "1.0.0"),
        &branch("1.0.0", "2.0.0"),
        None,
    )
    .unwrap();
    assert_eq!(merged.project(), branch("2.0.0", "2.0.0").project());
    roundtrip(&merged);
}

#[test]
fn bound_metadata_only_peers_participate_in_hashed_merges() {
    let branch = |b: &str, c: &str| {
        lock(json!({
            "lockfileVersion":"13.0","settings":{"peersSuffixMaxLength":0},
            "projects":{".":{"dependencies":{"a":"1.0.0","b":b,"c":c}}},
            "packages":{
                "a@1.0.0":{"integrity":"sha512-a","peerDependencies":{
                    "b":{"optional":true,"version":b},
                    "unused":{"optional":true},
                    "c":{"specifier":"*","version":c}}},
                format!("b@{b}"):{"integrity":format!("sha512-b-{b}")},
                format!("c@{c}"):{"integrity":format!("sha512-c-{c}")}
            }
        }))
    };
    let merged = merge(
        &branch("1.0.0", "1.0.0"),
        &branch("2.0.0", "1.0.0"),
        &branch("1.0.0", "2.0.0"),
        None,
    )
    .unwrap();
    assert_eq!(merged.project(), branch("2.0.0", "2.0.0").project());
    roundtrip(&merged);
}

#[test]
fn a_provider_that_enters_or_leaves_a_cycle_changes_how_the_consumer_is_encoded() {
    for depth in 0..=2 {
        let branch = |b: &str, c: &str| {
            let mut provider = json!({"integrity":format!("sha512-b-{b}")});
            if b == "2.0.0" {
                provider["peerDependencies"] = json!({"a":{"specifier":"*","version":"1.0.0"}});
            }
            let mut doc = json!({"lockfileVersion":"13.0",
                "projects":{".":{"dependencies":{"a":"1.0.0","b":b,"c":c}}},
                "packages":{
                    "a@1.0.0":{"integrity":"sha512-a","peerDependencies":{
                        "b":{"specifier":"*","version":b},"c":{"specifier":"*","version":c}}},
                    format!("b@{b}"):provider,
                    format!("c@{c}"):{"integrity":format!("sha512-c-{c}")}
                }
            });
            if depth == 2 {
                let children = &mut doc["projects"]["."]["dependencies"];
                let version = children.as_object_mut().unwrap().remove("b").unwrap();
                children["mid"] = "1.0.0".into();
                doc["packages"]["mid@1.0.0"] = json!({"integrity":"sha512-mid","dependencies":{"b":version,"also-b":format!("b@{}",version.as_str().unwrap())}});
            }
            if depth > 0 {
                let children = doc["projects"]["."]["dependencies"].take();
                doc["packages"]["root@1.0.0"] =
                    json!({"integrity":"sha512-root","dependencies":children});
                doc["projects"]["."]["dependencies"] = json!({"root":"1.0.0"});
            }
            lock(doc)
        };
        for (from, to) in [("1.0.0", "2.0.0"), ("2.0.0", "1.0.0")] {
            let base = branch(from, "1.0.0");
            let one = branch(to, "1.0.0");
            let two = branch(from, "2.0.0");
            for (ours, theirs) in [(&one, &two), (&two, &one)] {
                let merged = merge(&base, ours, theirs, None).unwrap();
                assert_eq!(merged.project(), branch(to, "2.0.0").project());
                roundtrip(&merged);
            }
        }
    }
}

#[test]
fn independent_identity_settings_still_frame_v13_link_paths() {
    let branch = |x: &str, y: &str, limit: u32, flat: bool| {
        lock(json!({
            "lockfileVersion":"13.0","settings":{"peersSuffixMaxLength":limit,"dedupePeers":flat},
            "projects":{".":{"dependencies":{"plugin":"1.0.0","x":x,"y":y,"host":"link:packages/(host)"}}},
            "packages":{
                "plugin@1.0.0":{"integrity":"sha512-plugin","peerDependencies":{
                    "host":{"specifier":"*","version":"link:packages/(host)"},
                    "x":{"specifier":"*","version":x},"y":{"specifier":"*","version":y}}},
                format!("x@{x}"):{"integrity":format!("sha512-x-{x}")},
                format!("y@{y}"):{"integrity":format!("sha512-y-{y}")}
            }
        }))
    };
    let merged = merge(
        &branch("1.0.0", "1.0.0", 1000, false),
        &branch("2.0.0", "1.0.0", 0, false),
        &branch("1.0.0", "2.0.0", 1000, true),
        None,
    )
    .unwrap();
    assert_eq!(
        merged.project(),
        branch("2.0.0", "2.0.0", 0, true).project()
    );
    roundtrip(&merged);
}

#[test]
fn inherited_peers_are_recovered_with_literal_parentheses_in_a_direct_link() {
    let branch = |v: &str, host: &str| {
        lock(json!({
            "lockfileVersion":"13.0","projects":{".":{"dependencies":{"wrapper":v,"host":host,"p":"1.0.0"}}},
            "packages":{
                format!("wrapper@{v}"):{"integrity":format!("sha512-wrapper-{v}"),"dependencies":{"child":"1.0.0"},
                    "peerDependencies":{"host":{"specifier":"*","version":host},"p":{"below":true,"version":"1.0.0"}}},
                "child@1.0.0":{"integrity":"sha512-child","peerDependencies":{"p":{"specifier":"*","version":"1.0.0"}}},
                "p@1.0.0":{"integrity":"sha512-p"}
            }
        }))
    };
    let result = merge(
        &branch("1.0.0", "link:host)"),
        &branch("2.0.0", "link:host)"),
        &branch("1.0.0", "link:next"),
        None,
    )
    .unwrap();
    assert_eq!(result.project(), branch("2.0.0", "link:next").project());
    roundtrip(&result);
}

#[test]
fn a_hashed_alias_cycle_is_local_to_one_variant_of_the_same_release() {
    let branch = |x: &str, y: &str| {
        let variant = |host: &str, x: &str, y: &str| {
            json!({"peerDependencies":{"host":{"version":host},
            "alias":{"version":"engine@1.0.0"},"x":{"version":x},"y":{"version":y}}})
        };
        let project = |host: &str, x: &str, y: &str| {
            json!({"dependencies":{
                "plugin":{"specifier":"1.0.0","version":"1.0.0","with":{"host":host}},
                "host":host,"x":x,"y":y,"alias":"npm:engine@1.0.0"
            }})
        };
        let mut doc = json!({"lockfileVersion":"13.0","settings":{"peersSuffixMaxLength":0},
            "projects":{"one":project("1.0.0","1.0.0","1.0.0"),"two":project("2.0.0",x,y)},
            "packages":{
                "plugin@1.0.0":{"integrity":"sha512-plugin","peerDependencies":{"alias":"*","host":"*","x":"*","y":"*"},
                    "snapshots":[variant("1.0.0","1.0.0","1.0.0"),variant("2.0.0",x,y)]},
                "engine@1.0.0":{"integrity":"sha512-engine","peerDependencies":{"plugin":{"specifier":"*","version":"1.0.0","with":{"host":"1.0.0"}}}},
                "host@1.0.0":{"integrity":"sha512-host1"},"host@2.0.0":{"integrity":"sha512-host2"},
                "x@1.0.0":{"integrity":"sha512-x"},"y@1.0.0":{"integrity":"sha512-y"}
            }
        });
        doc["packages"][format!("x@{x}")] = json!({"integrity":"sha512-x"});
        doc["packages"][format!("y@{y}")] = json!({"integrity":"sha512-y"});
        lock(doc)
    };
    let merged = merge(
        &branch("1.0.0", "1.0.0"),
        &branch("2.0.0", "1.0.0"),
        &branch("1.0.0", "2.0.0"),
        None,
    )
    .unwrap();
    assert_eq!(merged.project(), branch("2.0.0", "2.0.0").project());
    roundtrip(&merged);
}

#[test]
fn an_adopted_subgraph_uses_the_final_suffix_policy() {
    let branch = |included: bool, limit: u32| {
        let mut doc = json!({"lockfileVersion":"13.0","settings":{"peersSuffixMaxLength":limit},
           "projects":{".":{"dependencies":{"host":"1.0.0"}}},"packages":{"host@1.0.0":{"integrity":"sha512-host"}}});
        if included {
            doc["projects"]["."]["dependencies"]["plugin"] = "1.0.0".into();
            doc["packages"]["plugin@1.0.0"] = json!({"integrity":"sha512-plugin","peerDependencies":{
              "host":{"specifier":"*","version":"1.0.0"}}});
        }
        lock(doc)
    };
    for (from, to) in [(1000, 0), (0, 1000)] {
        let result = merge(
            &branch(false, from),
            &branch(true, from),
            &branch(false, to),
            None,
        )
        .unwrap();
        assert_eq!(result.project(), branch(true, to).project());
        roundtrip(&result);
    }
}

#[test]
fn a_new_name_cycle_can_shorten_a_different_importers_provider() {
    let branch = |cycle: bool, wrapper: bool| {
        let mut doc = json!({"lockfileVersion":"13.0",
        "projects":{"first":{"dependencies":{"host":"1.0.0","engine":"1.0.0"}}},
        "packages":{
            "host@1.0.0":{"integrity":"sha512-h"},
            "engine@1.0.0":{"integrity":"sha512-e","peerDependencies":{"host":{"specifier":"*","version":"1.0.0"}}}
        }});
        if cycle {
            doc["projects"]["second"] =
                json!({"dependencies":{"engine":"2.0.0","observer":"1.0.0"}});
            doc["packages"]["engine@2.0.0"] = json!({"integrity":"sha512-e2","peerDependencies":{"observer":{"specifier":"*","version":"1.0.0"}}});
            doc["packages"]["observer@1.0.0"] = json!({"integrity":"sha512-o","peerDependencies":{"engine":{"specifier":"*","version":"2.0.0"}}});
        }
        if wrapper {
            doc["projects"]["first"]["dependencies"]["wrapper"] = "1.0.0".into();
            doc["packages"]["wrapper@1.0.0"] = json!({"integrity":"sha512-w","peerDependencies":{
                "engine":{"specifier":"*","version":"1.0.0"}}});
        }
        lock(doc)
    };
    let result = merge(
        &branch(false, false),
        &branch(true, false),
        &branch(false, true),
        None,
    )
    .unwrap();
    assert_eq!(result.project(), branch(true, true).project());
    roundtrip(&result);
}

#[test]
fn a_hashed_nested_provider_stays_qualified_and_divergent_versions_conflict() {
    let branch = |x: &str, y: &str| {
        lock(
            json!({"lockfileVersion":"13.0","settings":{"peersSuffixMaxLength":0},
            "projects":{".":{"dependencies":{"plugin":"1.0.0","engine":"1.0.0","host":"1.0.0","x":x,"y":y}}},
            "packages":{
                "plugin@1.0.0":{"integrity":"sha512-p","peerDependencies":{
                    "x":{"specifier":"*","version":x},"y":{"specifier":"*","version":y},
                    "engine":{"specifier":"*","version":"1.0.0"}}},
                "engine@1.0.0":{"integrity":"sha512-e","peerDependencies":{"host":{"specifier":"*","version":"1.0.0"}}},
                "host@1.0.0":{"integrity":"sha512-h"},
                format!("x@{x}"):{"integrity":"sha512-x"},format!("y@{y}"):{"integrity":"sha512-y"}
            }}),
        )
    };
    let base = branch("1.0.0", "1.0.0");
    let ours = branch("2.0.0", "1.0.0");
    let result = merge(&base, &ours, &branch("1.0.0", "2.0.0"), None).unwrap();
    assert_eq!(result.project(), branch("2.0.0", "2.0.0").project());
    roundtrip(&result);
    assert!(matches!(
        merge(&base, &ours, &branch("3.0.0", "1.0.0"), None),
        Err(locksmith::LockfileError::Conflicts(_))
    ));
}

#[test]
fn a_shared_cyclic_provider_keeps_the_other_scopes_selected_instance() {
    for nested in [false, true] {
        let branch = |b: &str, c: &str| {
            let app = |b: &str, c: &str| json!({"dependencies":{"a":"1.0.0","b":b,"c":c}});
            let variant = |b: &str, c: &str| json!({"peerDependencies":{"b":{"version":b},"c":{"version":c}}});
            let mut variants = vec![variant("2.0.0", "1.0.0")];
            if (b, c) != ("2.0.0", "1.0.0") {
                variants.push(variant(b, c));
            }
            let mut doc = json!({"lockfileVersion":"13.0",
            "projects":{"existing":app("2.0.0","1.0.0"),"changed":app(b,c)},
            "packages":{
                "a@1.0.0":{"integrity":"sha512-a","peerDependencies":{"b":"*","c":"*"},"snapshots":variants},
                "b@2.0.0":{"integrity":"sha512-b2","peerDependencies":{"a":{"specifier":"*","version":"1.0.0","with":{"b":"2.0.0","c":"1.0.0"}}}},
                "c@1.0.0":{"integrity":"sha512-c"}
            }});
            if b == "1.0.0" {
                doc["packages"]["b@1.0.0"] = json!({"integrity":"sha512-b1"});
            }
            if c == "2.0.0" {
                doc["packages"]["c@2.0.0"] = json!({"integrity":"sha512-c2"});
            }
            if nested {
                for id in ["existing", "changed"] {
                    let mut root = doc["projects"][id].take();
                    root["integrity"] = json!(format!("sha512-{id}"));
                    doc["packages"][format!("{id}@1.0.0")] = root;
                }
                doc["projects"] =
                    json!({".":{"dependencies":{"existing":"1.0.0","changed":"1.0.0"}}});
            }
            lock(doc)
        };
        let merged = merge(
            &branch("1.0.0", "1.0.0"),
            &branch("2.0.0", "1.0.0"),
            &branch("1.0.0", "2.0.0"),
            None,
        )
        .unwrap();
        assert_eq!(merged.project(), branch("2.0.0", "2.0.0").project());
        roundtrip(&merged);
    }
}

#[test]
fn peer_scope_walk_compares_scope_and_package_name_separately() {
    // pnpm visits the last child first. The scope "a-b" sorts after "a",
    // even though the full key "@a-b/q" would sort before "@a/p".
    let branch = |host: &str| {
        json!({
            "integrity": format!("sha512-branch-{host}"),
            "dependencies":{"host":host,"leaf":"1.0.0","peer":"1.0.0"}
        })
    };
    let input = lock(json!({
        "lockfileVersion":"13.0",
        "projects":{".":{"dependencies":{"@a/p":"npm:left@1.0.0","@a-b/q":"npm:right@1.0.0"}}},
        "packages":{
            "left@1.0.0":branch("1.0.0"), "right@1.0.0":branch("2.0.0"),
            "host@1.0.0":{"integrity":"sha512-one"},
            "host@2.0.0":{"integrity":"sha512-two"},
            "peer@1.0.0":{"integrity":"sha512-peer","peerDependencies":{"host":"*"},
                "snapshots":[{"peerDependencies":{"host":{"version":"1.0.0"}}},
                             {"peerDependencies":{"host":{"version":"2.0.0"}}}]},
            "leaf@1.0.0":{"integrity":"sha512-leaf","peerDependencies":{"peer":{"specifier":"*","version":"1.0.0"}}}
        }
    }));
    assert_eq!(
        input.project().unwrap()["snapshots"]["right@1.0.0"]["dependencies"]["leaf"],
        "1.0.0(peer@1.0.0(host@2.0.0))"
    );
    roundtrip(&input);
}

#[test]
fn a_missing_optional_peer_cannot_close_a_name_cycle_in_a_hashed_graph() {
    let branch = |c: &str, e: &str| {
        lock(json!({
            "lockfileVersion":"13.0","settings":{"peersSuffixMaxLength":0},
            "projects":{".":{"dependencies":{"a":"1.0.0","b":"1.0.0","c":c,"e":e,"x":"1.0.0","regular":"1.0.0"}}},
            "packages":{
                "regular@1.0.0":{"integrity":"sha512-r","peerDependencies":{"a":"*"},"dependencies":{"a":"1.0.0"}},
            "a@1.0.0":{"integrity":"sha512-a","peerDependencies":{
                    "b":{"specifier":"*","optional":true},"c":{"specifier":"*","version":c}}},
                "b@1.0.0":{"integrity":"sha512-b","peerDependencies":{"a":{"specifier":"*","version":"1.0.0"}}},
                "x@1.0.0":{"integrity":"sha512-x","peerDependencies":{
                    "b":{"specifier":"*","version":"1.0.0"},"e":{"specifier":"*","version":e}}},
                format!("c@{c}"):{"integrity":format!("sha512-c-{c}")},
                format!("e@{e}"):{"integrity":format!("sha512-e-{e}")}
            }
        }))
    };
    let result = merge(
        &branch("1.0.0", "1.0.0"),
        &branch("2.0.0", "1.0.0"),
        &branch("1.0.0", "2.0.0"),
        None,
    )
    .unwrap();
    assert_eq!(result.project(), branch("2.0.0", "2.0.0").project());
    roundtrip(&result);
}

#[test]
fn a_bound_peer_without_a_range_follows_a_rebound_release() {
    for limit in [0, 1000] {
        let branch = |a: &str, b: &str| {
            lock(json!({
                "lockfileVersion":"13.0","settings":{"peersSuffixMaxLength":limit},
                "projects":{".":{"dependencies":{"a":a,"b":b}}},
                "packages":{
                    format!("a@{a}"):{"integrity":format!("sha512-a-{a}"),"peerDependencies":{
                        "b":{"optional":true,"version":b},"unbound":{"optional":true}}},
                    format!("b@{b}"):{"integrity":format!("sha512-b-{b}")}
                }
            }))
        };
        let result = merge(
            &branch("1.0.0", "1.0.0"),
            &branch("2.0.0", "1.0.0"),
            &branch("1.0.0", "2.0.0"),
            None,
        )
        .unwrap();
        assert_eq!(result.project(), branch("2.0.0", "2.0.0").project());
        roundtrip(&result);
    }
}

#[test]
fn a_direct_peer_and_an_ordinary_alias_share_one_provider_without_sharing_its_role() {
    for limit in [0, 1000] {
        for (alias, peer) in [
            ("fallback", "engine"),
            ("alternative", "engine"),
            ("engine", "fallback"),
        ] {
            let pin = |name: &str| {
                if name == "engine" {
                    "1.0.0"
                } else {
                    "engine@1.0.0"
                }
            };
            let input = lock(json!({
                "lockfileVersion":"13.0", "settings":{"peersSuffixMaxLength":limit},
                "projects":{".":{"dependencies":{"plugin":"1.0.0"}}},
                "packages":{
                    "plugin@1.0.0":{"integrity":"sha512-plugin","dependencies":{alias:pin(alias)},
                        "peerDependencies":{alias:"*",peer:{"specifier":"*","version":pin(peer)}}},
                    "engine@1.0.0":{"integrity":"sha512-engine"}
                }
            }));
            let yaml: Value = serde_saphyr::from_str(&roundtrip(&input)).unwrap();
            let out = &yaml["packages"]["plugin@1.0.0"];
            assert_eq!(out["dependencies"][alias], pin(alias));
            assert_eq!(out["peerDependencies"][peer]["version"], pin(peer));
        }
    }
}

#[test]
fn below_only_peers_survive_a_change_to_opaque_keys() {
    let branch = |consumer: bool, limit: u32| {
        let mut doc = json!({
            "lockfileVersion":"13.0", "settings":{"peersSuffixMaxLength":limit},
            "projects":{".":{"dependencies":{"engine":"1.0.0"}}},
            "packages":{"engine@1.0.0":{"integrity":"sha512-engine"}}
        });
        if consumer {
            doc["projects"]["."]["dependencies"]["consumer"] = "1.0.0".into();
            doc["packages"]["consumer@1.0.0"] = json!({"integrity":"sha512-consumer","peerDependencies":{"engine":{"version":"1.0.0","below":true}}});
        }
        lock(doc)
    };
    for (initial, limit) in [(1000, 0), (0, 1000)] {
        let merged = merge(
            &branch(false, initial),
            &branch(true, initial),
            &branch(false, limit),
            None,
        )
        .unwrap();
        assert_eq!(merged.project(), branch(true, limit).project());
        let wire: Value = serde_saphyr::from_str(&roundtrip(&merged)).unwrap();
        assert_eq!(
            wire["packages"]["consumer@1.0.0"]["peerDependencies"]["engine"],
            json!({"version":"1.0.0","below":true})
        );
    }
}

#[test]
fn a_change_to_only_the_flattened_peer_target_applies_in_either_direction() {
    let first = flat_choice("1.0.0");
    let second = flat_choice("2.0.0");
    for (base, changed) in [(&first, &second), (&second, &first)] {
        let expected = roundtrip(changed);
        for (ours, theirs) in [(base, changed), (changed, base)] {
            let merged = merge(base, ours, theirs, None).unwrap();
            let written =
                Lockfile::parse(&merged.to_yaml(FormatOptions::default()).unwrap()).unwrap();
            assert_eq!(roundtrip(&written), expected);
            assert_eq!(roundtrip(&merged), expected);
        }
    }
}

#[test]
fn flattened_peer_choices_compose_per_alias_and_reject_disagreement() {
    let branch = |engine: &str, alias: &str| {
        let mut doc = flat_document(engine);
        doc["settings"]["autoInstallPeers"] = true.into();
        doc["settings"]["excludeLinksFromLockfile"] = false.into();
        doc["projects"]["."]["dependencies"]["third"] = json!({"specifier":"npm:engine@1.0.0","version":"engine@1.0.0","with":{"host":"3.0.0"}});
        doc["packages"]["engine@1.0.0"]["snapshots"]
            .as_array_mut()
            .unwrap()
            .push(json!({"peerDependencies":{"host":{"version":"3.0.0"}}}));
        doc["packages"]["host@3.0.0"] = json!({"integrity":"sha512-host3"});
        doc["packages"]["consumer@1.0.0"]["peerDependencies"]["alias"] =
            json!({"version":"engine@1.0.0","below":true,"with":{"host":alias}});
        lock(doc)
    };
    let base = branch("1.0.0", "1.0.0");
    let ours = branch("2.0.0", "1.0.0");
    let theirs = branch("1.0.0", "3.0.0");
    let expected = branch("2.0.0", "3.0.0");
    let conflict = branch("3.0.0", "1.0.0");
    let config = WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{
          "consumer":"1.0.0", "first":"npm:engine@1.0.0","second":"npm:engine@1.0.0","third":"npm:engine@1.0.0"
        }}),
    )]);
    let context = locksmith::MergeContext {
        target: locksmith::MergeTarget::Ours,
        manifests: &manifests,
        configurations: [&config; 3],
        configuration: &config,
        patches: &BTreeMap::new(),
        registry: None,
    };
    let selected = |lock: &Lockfile| {
        let yaml: Value = serde_saphyr::from_str(&roundtrip(lock)).unwrap();
        yaml["packages"]["consumer@1.0.0"]["peerDependencies"].clone()
    };
    for ctx in [None, Some(&context)] {
        let merged = merge(&base, &ours, &theirs, ctx).unwrap();
        assert_eq!(selected(&merged), selected(&expected));
        assert_eq!(
            selected(&Lockfile::parse(&merged.to_yaml(FormatOptions::default()).unwrap()).unwrap()),
            selected(&expected)
        );
        assert!(matches!(merge(&base,&ours,&conflict,ctx),
            Err(locksmith::LockfileError::Conflicts(errors)) if errors.iter().any(|issue| issue.path.last().is_some_and(|k|k=="engine"))));
    }
    assert!(
        context
            .accepts_candidate(&ours, [&ours, &theirs], |_| Ok(None))
            .unwrap()
    );
    assert!(
        !context
            .accepts_candidate(&conflict, [&ours, &theirs], |_| Ok(None))
            .unwrap()
    );
}

#[test]
fn moving_a_direct_peer_between_two_aliases_changes_the_lockfile_even_with_identical_pins() {
    let branch = |direct: &str, ordinary: &str| {
        lock(json!({
            "lockfileVersion":"13.0","projects":{".":{"dependencies":{"plugin":"1.0.0"}}},
            "packages":{
                "plugin@1.0.0":{"integrity":"sha512-plugin","dependencies":{ordinary:"engine@1.0.0"},
                  "peerDependencies":{direct:{"specifier":"*","version":"engine@1.0.0"},ordinary:"*"}},
                "engine@1.0.0":{"integrity":"sha512-e"}
            }
        }))
    };
    let first = branch("first", "last");
    let last = branch("last", "first");
    assert!(!first.documents_equal(&last));
    let merged = merge(&first, &first, &last, None).unwrap();
    assert!(merged.documents_equal(&last));
    let output = Lockfile::parse(&roundtrip(&merged)).unwrap();
    assert!(output.documents_equal(&last));
    let empty = lock(json!({"lockfileVersion":"13.0","projects":{".":{}}}));
    assert!(matches!(
        merge(&empty, &first, &last, None),
        Err(locksmith::LockfileError::Conflicts(_))
    ));
}

#[test]
fn a_shared_optional_flag_applies_even_to_variants_marked_required() {
    let mut doc = peer_instances();
    for id in ["one", "two"] {
        let project = &mut doc["projects"][id];
        let pin = project["dependencies"]
            .as_object_mut()
            .unwrap()
            .remove("outer")
            .unwrap();
        project["optionalDependencies"]["outer"] = pin;
    }
    let package = &mut doc["packages"]["outer@1.0.0"];
    package["optional"] = true.into();
    package["snapshots"][0]["optional"] = false.into();
    let parsed = lock(doc);
    let output = Lockfile::parse(&roundtrip(&parsed)).unwrap();
    for host in ["1.0.0", "2.0.0"] {
        let project = output.project().unwrap();
        let version=project["importers"][if host=="1.0.0"{"one"}else{"two"}]["optionalDependencies"]["outer"]["version"].as_str().unwrap();
        assert_eq!(
            project["snapshots"][format!("outer@{version}")]["optional"],
            true
        );
    }
}

#[test]
fn a_new_readable_key_retains_the_below_peer_when_no_child_requires_it() {
    let branch = |x: &str, y: &str| {
        lock(json!({
            "lockfileVersion":"13.0","projects":{".":{"dependencies":{"wrapper":"1.0.0","x":x,"y":y}}},
            "packages":{
                "wrapper@1.0.0":{"integrity":"sha512-wrapper",
                    "peerDependencies":{"x":{"version":x,"below":true},"y":{"version":y,"below":true}}},
                format!("x@{x}"):{"integrity":format!("sha512-x-{x}")},
                format!("y@{y}"):{"integrity":format!("sha512-y-{y}")}
            }
        }))
    };
    let merged = merge(
        &branch("1.0.0", "1.0.0"),
        &branch("2.0.0", "1.0.0"),
        &branch("1.0.0", "2.0.0"),
        None,
    )
    .unwrap();
    assert_eq!(roundtrip(&merged), roundtrip(&branch("2.0.0", "2.0.0")));
}

#[test]
fn a_changed_consumer_key_keeps_an_independent_flat_peer_selection() {
    for limit in [0, 1000] {
        let branch = |host: &str, x: &str, y: &str| {
            let mut doc = flat_document(host);
            doc["settings"]["peersSuffixMaxLength"] = json!(limit);
            for (name, version) in [("x", x), ("y", y)] {
                doc["projects"]["."]["dependencies"][name] = version.into();
                doc["packages"][format!("{name}@{version}")] =
                    json!({"integrity":format!("sha512-{name}-{version}")});
                doc["packages"]["consumer@1.0.0"]["peerDependencies"][name] =
                    json!({"specifier":"*","version":version});
            }
            lock(doc)
        };
        let config =
            WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true,"peersSuffixMaxLength":limit}))
                .unwrap();
        for y in ["1.0.0", "2.0.0"] {
            let manifests = BTreeMap::from([(
                ".".into(),
                json!({"dependencies":{
                    "consumer":"1.0.0","first":"npm:engine@1.0.0","second":"npm:engine@1.0.0","x":"2.0.0","y":y
                }}),
            )]);
            let context = locksmith::MergeContext {
                target: locksmith::MergeTarget::Ours,
                manifests: &manifests,
                configurations: [&config; 3],
                configuration: &config,
                patches: &BTreeMap::new(),
                registry: None,
            };
            let base = branch("1.0.0", "1.0.0", "1.0.0");
            let left = branch("1.0.0", "2.0.0", "1.0.0");
            let right = branch("2.0.0", "1.0.0", y);
            for ctx in [None, Some(&context)] {
                for (ours, theirs) in [(&left, &right), (&right, &left)] {
                    let merged = merge(&base, ours, theirs, ctx).unwrap();
                    let wire: Value = serde_saphyr::from_str(&roundtrip(&merged)).unwrap();
                    let peers = &wire["packages"]["consumer@1.0.0"]["peerDependencies"];
                    assert_eq!(peers["engine"]["with"]["host"], "2.0.0");
                    assert_eq!(peers["x"]["version"], "2.0.0");
                    assert_eq!(peers["y"]["version"], y);
                }
            }
        }
    }
}

#[test]
fn dropping_independent_optional_peers_can_remove_the_last_qualification() {
    for (limit, below) in [(0, false), (1000, false), (0, true), (1000, true)] {
        let branch = |peers: &[&str]| {
            let mut doc = json!({"lockfileVersion":"13.0","settings":{"peersSuffixMaxLength":limit},
            "projects":{".":{"dependencies":{"a":"1.0.0","b":"1.0.0","static":"1.0.0","p":"1.0.0"}}},
            "packages":{
                "p@1.0.0":{"integrity":"sha512-p","dependencies":{"static":"1.0.0"},
                    "peerDependencies":{"a":{"specifier":"*","optional":true},"b":{"specifier":"*","optional":true}}},
                "a@1.0.0":{"integrity":"sha512-a"},"b@1.0.0":{"integrity":"sha512-b"},"static@1.0.0":{"integrity":"sha512-static"}
            }});
            let bindings = &mut doc["packages"]["p@1.0.0"]["peerDependencies"];
            if below {
                *bindings = json!({});
            }
            for &name in peers {
                if below {
                    bindings[name]["below"] = true.into();
                }
                bindings[name]["version"] = "1.0.0".into();
            }
            lock(doc)
        };
        let result = merge(&branch(&["a", "b"]), &branch(&["a"]), &branch(&["b"]), None).unwrap();
        assert_eq!(roundtrip(&result), roundtrip(&branch(&[])));
    }
}

#[test]
fn sharing_a_consumer_requires_compatible_selections_on_every_path() {
    for limit in [0, 1000] {
        let branch = |shared: bool, hosts: [&str; 2]| {
            let mut doc = flat_document(hosts[0]);
            doc["settings"]["peersSuffixMaxLength"] = limit.into();
            doc["projects"]["."]["dependencies"]
                .as_object_mut()
                .unwrap()
                .remove("consumer");
            let mut variants = Vec::new();
            for (i, id) in ["one", "two"].into_iter().enumerate() {
                let x = if shared || i == 0 { "1.0.0" } else { "2.0.0" };
                doc["projects"][id] = json!({"dependencies":{"consumer":"1.0.0","x":x}});
                doc["packages"][format!("x@{x}")] = json!({"integrity":format!("sha512-{x}")});
                if !shared || i == 0 {
                    variants.push(json!({"peerDependencies":{
                        "x":{"version":x},"engine":{"version":"1.0.0","below":true,"with":{"host":hosts[i]}}
                    }}));
                }
            }
            doc["packages"]["consumer@1.0.0"] = json!({"integrity":"sha512-consumer",
                    "peerDependencies":{"x":"*"},"snapshots":variants});
            lock(doc)
        };
        let one = "1.0.0";
        let two = "2.0.0";
        let base = branch(false, [one, one]);
        let shared = branch(true, [one, one]);
        for targets in [[one, two], [two, one]] {
            let changed = branch(false, targets);
            for (left, right) in [(&changed, &shared), (&shared, &changed)] {
                assert!(matches!(merge(&base,left,right,None),
                    Err(locksmith::LockfileError::Conflicts(errors)) if errors.iter().any(|c|c.path.last().is_some_and(|n|n=="engine"))));
            }
        }
        let changed = branch(false, [two, two]);
        let merged = merge(&base, &shared, &changed, None).unwrap();
        let wire: Value = serde_saphyr::from_str(&roundtrip(&merged)).unwrap();
        assert_eq!(
            wire["packages"]["consumer@1.0.0"]["peerDependencies"]["engine"]["with"]["host"],
            two
        );
    }
}

#[test]
fn upgrading_a_release_preserves_the_independently_rebound_below_peer() {
    let branch = |v: &str, host: &str| {
        lock(json!({
            "lockfileVersion":"13.0","projects":{".":{"dependencies":{"wrapper":v,"host":host}}},
            "packages":{
                format!("wrapper@{v}"):{"integrity":format!("sha512-{v}"),
                    "peerDependencies":{"host":{"version":host,"below":true}}},
                format!("host@{host}"):{"integrity":format!("sha512-host-{host}")}
            }
        }))
    };
    let result = merge(
        &branch("1.0.0", "1.0.0"),
        &branch("2.0.0", "1.0.0"),
        &branch("1.0.0", "2.0.0"),
        None,
    )
    .unwrap();
    assert_eq!(roundtrip(&result), roundtrip(&branch("2.0.0", "2.0.0")));
}

#[test]
fn flat_below_peers_follow_the_consumer_across_releases() {
    let branch = |name: &str, release: &str, host: &str| {
        let mut doc = flat_document(host);
        let record = doc["packages"]
            .as_object_mut()
            .unwrap()
            .remove("consumer@1.0.0")
            .unwrap();
        doc["packages"][format!("{name}@{release}")] = record;
        doc["projects"]["."]["dependencies"]["consumer"] = if name == "consumer" {
            release.into()
        } else {
            json!({"specifier":format!("npm:{name}@{release}"),"version":format!("{name}@{release}")})
        };
        lock(doc)
    };
    let base = flat_choice("1.0.0");
    let rebound = flat_choice("2.0.0");
    for name in ["consumer", "replacement"] {
        let upgrade = branch(name, "2.0.0", "1.0.0");
        let host = if name == "consumer" { "2.0.0" } else { "1.0.0" };
        let expected = branch(name, "2.0.0", host);
        for (ours, theirs) in [(&upgrade, &rebound), (&rebound, &upgrade)] {
            let result = merge(&base, ours, theirs, None).unwrap();
            assert_eq!(roundtrip(&result), roundtrip(&expected));
        }
    }
}

#[test]
fn convergence_keeps_the_installed_peer_of_an_adopted_consumer() {
    use locksmith::{ConvergeOptions, ManifestChange, converge};
    let config = WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
    let changed =
        WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true,"overrides":{"unused":"1.0.0"}}))
            .unwrap();
    let app = json!({"dependencies":{"consumer":"1.0.0"}});
    let mut expected = flat_document("2.0.0");
    expected["projects"]["app"] = app.clone();
    let mut base = flat_document("1.0.0");
    for doc in [&mut base, &mut expected] {
        doc["settings"]["autoInstallPeers"] = true.into();
        doc["settings"]["excludeLinksFromLockfile"] = false.into();
        doc["projects"]["."]["dependencies"]["stable"] = json!({"specifier":"*","version":"1.0.0"});
        doc["packages"]["stable@1.0.0"] = json!({"integrity":"sha512-one"});
    }
    let inputs = [ManifestChange {
        importer: "app",
        before: None,
        after: Some(&app),
    }];
    for (shared, unbind) in [(true, false), (false, false), (false, true)] {
        let mut baseline = base.clone();
        let mut output = expected.clone();
        if unbind {
            output["packages"]["consumer@1.0.0"] =
                json!({"integrity":"sha512-consumer","unboundPeerDependencies":["engine"]});
        }
        if shared {
            output["settings"]["overrides"] = json!({"unused":"1.0.0"});
        } else {
            baseline["projects"]["."]["dependencies"]
                .as_object_mut()
                .unwrap()
                .remove("consumer");
            output["projects"]["."]["dependencies"]
                .as_object_mut()
                .unwrap()
                .remove("consumer");
        }
        let mut installed = output.clone();
        installed["projects"]["."]["dependencies"]["stable"]["version"] = "2.0.0".into();
        installed["packages"]
            .as_object_mut()
            .unwrap()
            .remove("stable@1.0.0");
        installed["packages"]["stable@2.0.0"] = json!({"integrity":"sha512-two"});
        let options = ConvergeOptions {
            baseline_configuration: Some(&config),
            configuration: Some(if shared { &changed } else { &config }),
            no_orphans: true,
            ..Default::default()
        };
        if shared {
            // An unrelated bootstrap change in the installed file must
            // not replace the retained package manager environment.
            let with_env=Lockfile::parse(&format!("---\nlockfileVersion: '9.0'\nimporters: {{.: {{configDependencies: {{}}}}}}\n---\n{output}\n")).unwrap();
            let chosen = converge(&lock(baseline.clone()), &with_env, &inputs, options).unwrap();
            assert_eq!(chosen.environment(), None);
            assert_eq!(roundtrip(&chosen), roundtrip(&lock(output.clone())));
        }
        let result = converge(&lock(baseline), &lock(installed), &inputs, options).unwrap();
        assert_eq!(
            roundtrip(&result),
            roundtrip(&lock(output)),
            "shared={shared}, unbind={unbind}"
        );
    }
}

#[test]
fn adding_a_consumer_during_a_provider_change_keeps_its_indirect_peers() {
    for (limit, flat, count) in [(1000, false, 0), (0, false, 0), (0, true, 13)] {
        let manifest = |install: bool, host: &str| {
            let mut deps = json!({"host":host,"local":"link:local","tool":"1.0.0"});
            if install {
                deps["wrapper"] = "1.0.0".into();
            }
            for i in 0..count {
                deps[format!("p{i}")] = "1.0.0".into();
            }
            json!({"dependencies":deps})
        };
        let branch = |install: bool, host: &str| {
            let mut doc = json!({
                "lockfileVersion":"13.0","settings":{"peersSuffixMaxLength":limit,
                    "autoInstallPeers":true,"excludeLinksFromLockfile":false},
                "projects":{".":manifest(install,host)},
                "packages":{format!("host@{host}"):{"integrity":format!("sha512-host-{host}"),
                    "peerDependencies":{"tool":{"specifier":"*","version":"1.0.0"}}},
                   "tool@1.0.0":{"integrity":"sha512-tool"}}
            });
            if flat {
                doc["settings"]["dedupePeers"] = true.into();
            }
            for i in 0..count {
                doc["packages"][format!("p{i}@1.0.0")] =
                    json!({"integrity":format!("sha512-p{i}")});
            }
            if install {
                // An ordinary fallback is not a peer assignment. A hash can
                // hide both that distinction and an inherited host.
                let pkgs = &mut doc["packages"];
                pkgs["wrapper@1.0.0"] = json!({"integrity":"sha512-wrapper",
                    "dependencies":{"inner":"1.0.0","bridge":"1.0.0","vendor":"link:vendor","fallback":"1.0.0"},
                    "peerDependencies":{"host":{"version":host,"below":true},"local":{"specifier":"*","version":"link:local"},
                      "fallback":"*"}});
                for i in 0..count {
                    pkgs["wrapper@1.0.0"]["peerDependencies"][format!("p{i}")] =
                        json!({"specifier":"*","version":"1.0.0"});
                }
                pkgs["fallback@1.0.0"] = json!({"integrity":"sha512-fallback"});
                pkgs["bridge@1.0.0"] = json!({"integrity":"sha512-bridge","dependencies":{"inner":"1.0.0"},
                    "peerDependencies":{"host":{"version":host,"below":true}}});
                pkgs["inner@1.0.0"] = json!({"integrity":"sha512-inner","dependencies":{"plugin":"1.0.0"},
                    "peerDependencies":{"host":{"version":host,"below":true}}});
                pkgs["plugin@1.0.0"] = json!({"integrity":"sha512-plugin",
                    "peerDependencies":{"host":{"specifier":"*","version":host},"optional":{"specifier":"*","optional":true}}});
                if limit > 0 {
                    pkgs["bridge@1.0.0"]
                        .as_object_mut()
                        .unwrap()
                        .remove("dependencies");
                }
            }
            lock(doc)
        };
        let base = branch(false, "1.0.0");
        let added = branch(true, "1.0.0");
        let changed = branch(false, "2.0.0");
        let expected = branch(true, "2.0.0");
        let config = WorkspaceConfig::from_pnpm(
            &json!({"lockfile":{"format":"v13"},"peersSuffixMaxLength":limit,"dedupePeers":flat}),
        )
        .unwrap();
        let manifests = BTreeMap::from([(".".into(), manifest(true, "2.0.0"))]);
        let context = locksmith::MergeContext {
            target: locksmith::MergeTarget::Ours,
            manifests: &manifests,
            configuration: &config,
            configurations: [&config; 3],
            patches: &BTreeMap::new(),
            registry: None,
        };
        for (ours, theirs) in [(&added, &changed), (&changed, &added)] {
            let merged = merge(&base, ours, theirs, Some(&context)).unwrap();
            assert_eq!(merged.project(), expected.project(), "{limit} {flat}");
            assert_eq!(roundtrip(&merged), roundtrip(&expected));
        }
    }
}

#[test]
fn an_adopted_project_rebinds_its_peer_to_the_retained_root() {
    use locksmith::{ConvergeOptions, ManifestChange, converge};
    let app = json!({"dependencies":{"widget":"1.0.0"}});
    let project = |host: &str, add: bool| {
        let mut doc = json!({"lockfileVersion":"13.0",
            "projects":{".":{"dependencies":{"host":{"specifier":"*","version":host}}}},
            "packages":{format!("host@{host}"):{"integrity":format!("sha512-host-{host}")}}
        });
        if add {
            doc["projects"]["app"] = app.clone();
            doc["packages"]["widget@1.0.0"] = json!({"integrity":"sha512-widget",
                "peerDependencies":{"host":{"specifier":"*","version":host}}});
        }
        doc
    };
    let changes = [ManifestChange {
        importer: "app",
        before: None,
        after: Some(&app),
    }];
    let mut baseline = project("1.0.0", false);
    // A retired instance can have the same suffix as the new direct peer.
    baseline["packages"]["widget@1.0.0"] = json!({"integrity":"sha512-widget",
        "peerDependencies":{"host":{"below":true,"version":"1.0.0"}}});
    let installed = lock(project("2.0.0", true));
    let result = converge(
        &lock(baseline),
        &installed,
        &changes,
        ConvergeOptions {
            no_orphans: true,
            ..Default::default()
        },
    )
    .unwrap();
    let expected = lock(project("1.0.0", true));
    assert_eq!(result.project(), expected.project());
    assert_eq!(roundtrip(&result), roundtrip(&expected));
}

#[test]
fn rebinding_an_inherited_host_traverses_an_ordinary_peer_fallback() {
    use locksmith::{ConvergeOptions, ManifestChange, converge};
    let app = json!({"dependencies":{"wrapper":"1.0.0"}});
    let changes = [ManifestChange {
        importer: "app",
        before: None,
        after: Some(&app),
    }];
    for fallback in [
        json!({"optional":true}),
        json!({"optional":true,"specifier":"*"}),
    ] {
        let project = |host: &str, add: bool| {
            let mut doc = json!({"lockfileVersion":"13.0",
                "projects":{".":{"dependencies":{"host":{"specifier":"*","version":host}}}},
                "packages":{format!("host@{host}"):{"integrity":format!("sha512-host-{host}")}}
            });
            if add {
                doc["projects"]["app"] = app.clone();
                doc["packages"]["wrapper@1.0.0"] = json!({"integrity":"sha512-wrapper",
                    "dependencies":{"child":"1.0.0"},
                    "peerDependencies":{"child":fallback,"host":{"version":host,"below":true}}});
                doc["packages"]["child@1.0.0"] = json!({"integrity":"sha512-child",
                    "peerDependencies":{"host":{"specifier":"*","version":host}}});
            }
            lock(doc)
        };
        let result = converge(
            &project("1.0.0", false),
            &project("2.0.0", true),
            &changes,
            ConvergeOptions {
                no_orphans: true,
                ..Default::default()
            },
        )
        .unwrap();
        let expected = project("1.0.0", true);
        assert_eq!(result.project(), expected.project());
        assert_eq!(roundtrip(&result), roundtrip(&expected));
    }
}

#[test]
fn overriding_a_sibling_rebinds_a_selected_optional_peer_without_a_range() {
    let manifest = json!({"dependencies":{"parent":"1.0.0"}});
    let config = |rules: Value| {
        WorkspaceConfig::from_pnpm(&json!({"lockfile":{"format":"v13"},"overrides":rules})).unwrap()
    };
    let before = config(json!({}));
    let after = config(json!({"parent@1>host":"2.0.0"}));
    let base = lock(json!({"lockfileVersion":"13.0",
        "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
        "projects":{".":manifest},
        "packages":{"parent@1.0.0":{"integrity":"sha512-parent","dependencies":{"host":"1.0.0","plugin":"1.0.0"}},
            "plugin@1.0.0":{"integrity":"sha512-plugin","peerDependencies":{"host":{"optional":true,"version":"1.0.0"}}},
            "host@1.0.0":{"integrity":"sha512-host1"}}
    }));
    let donor = lock(json!({"lockfileVersion":"13.0",
        "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
        "projects":{".":{"dependencies":{"host":"2.0.0"}}},
        "packages":{"host@2.0.0":{"integrity":"sha512-host2"}}
    }));
    let result = merge(
        &base,
        &donor,
        &base,
        Some(&locksmith::MergeContext {
            target: locksmith::MergeTarget::Theirs,
            manifests: &BTreeMap::from([(".".into(), manifest)]),
            configuration: &after,
            configurations: [&before; 3],
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap();
    let snapshots = &result.project().unwrap()["snapshots"];
    let parent = &snapshots["parent@1.0.0"]["dependencies"];
    assert_eq!(parent["host"], "2.0.0");
    assert_eq!(parent["plugin"], "1.0.0(host@2.0.0)");
    assert_eq!(
        snapshots["plugin@1.0.0(host@2.0.0)"]["optionalDependencies"]["host"],
        "2.0.0"
    );
    roundtrip(&result);
}

#[test]
fn repair_restores_the_direct_peer_of_a_missing_injected_instance() {
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"}}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    let root = json!({"dependencies":{"host":"1.0.0","lib":"file:lib"}});
    let manifests = BTreeMap::from([
        (".".into(), root),
        (
            "lib".into(),
            json!({"name":"lib","dependencies":{"host":"^2"},"peerDependencies":{"host":"*"}}),
        ),
    ]);
    let mut doc = json!({"lockfileVersion":"13.0","settings":{
        "autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":true,
        "dedupePeerDependents":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":false},
        "projects":{".":{"dependencies":{"host":"1.0.0","lib":{"specifier":"file:lib","with":{"host":"1.0.0"}}}},
                   "lib":{"dependencies":{"host":{"specifier":"^2","version":"2.0.0"}}}},
        "packages":{"lib@file:lib":{"dependencies":{"host":{"specifier":"^2","version":"1.0.0"}},
                   "peerDependencies":{"host":{"specifier":"*","version":"1.0.0"}}},
                   "host@1.0.0":{"integrity":"sha512-host-1"},"host@2.0.0":{"integrity":"sha512-host-2"}}});
    let parent = lock(doc.clone());
    // A missing compact package entry cannot decode a `with` selector.
    // The damaged input still records the exact instance reference.
    doc["projects"]["."]["dependencies"]["lib"]["version"] =
        parent.project().unwrap()["importers"]["."]["dependencies"]["lib"]["version"].clone();
    doc["packages"]
        .as_object_mut()
        .unwrap()
        .remove("lib@file:lib");
    let repaired = locksmith::repair(
        &doc.to_string(),
        &locksmith::RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[(&parent, &config)],
            registry: None,
            no_orphans: false,
        },
    )
    .unwrap();
    let lib = parent.project().unwrap()["importers"]["."]["dependencies"]["lib"]["version"]
        .as_str()
        .unwrap();
    assert_eq!(
        repaired.project().unwrap()["snapshots"][format!("lib@{lib}")]["dependencies"]["host"],
        "1.0.0"
    );
    assert_eq!(roundtrip(&repaired), roundtrip(&parent));
}

#[test]
fn removing_an_ordinary_fallback_binds_the_exposed_peer_from_the_importer() {
    use locksmith::{MergeContext, MergeTarget, RegistryMetadata, RegistryRequest};
    let config = |rules: Value| {
        WorkspaceConfig::from_pnpm_version(
            &json!({"lockfile":{"format":"v13"},"overrides":rules}),
            &"12.29.0".parse().unwrap(),
        )
        .unwrap()
    };
    let before = config(json!({}));
    let after = config(json!({"plugin>host:optional":"-"}));
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let root = json!({"dependencies":{"plugin":"1.0.0","host":"2.0.0"}});
    let manifests = BTreeMap::from([(".".into(), root.clone())]);
    let base = lock(json!({"lockfileVersion":"13.0","settings":{
        "autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":true,
        "dedupePeerDependents":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":false},
        "projects":{".":root},"packages":{
            "plugin@1.0.0":{"integrity":integrity,"optionalDependencies":{"host":"1.0.0"},
                            "peerDependencies":{"host":"*"}},
            "host@1.0.0":{"integrity":integrity},"host@2.0.0":{"integrity":integrity}}}));
    let mut registry = RegistryMetadata::default();
    registry
        .insert(
            &RegistryRequest::Manifest {
                name: "plugin".into(),
                version: "1.0.0".into(),
            },
            json!({"name":"plugin","version":"1.0.0","optionalDependencies":{"host":"1.0.0"},
               "peerDependencies":{"host":"*"},"dist":{"integrity":integrity,
               "tarball":"https://example.org/plugin/-/plugin-1.0.0.tgz"}}),
            "https://example.org/",
            false,
        )
        .unwrap();
    let merged = merge(
        &base,
        &base,
        &base,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configuration: &after,
            configurations: [&before; 3],
            patches: &BTreeMap::new(),
            registry: Some(&registry),
        }),
    )
    .unwrap();
    let project = merged.project().unwrap();
    let plugin = &project["snapshots"]["plugin@1.0.0(host@2.0.0)"];
    assert_eq!(plugin["dependencies"]["host"], "2.0.0");
    assert!(plugin.get("transitivePeerDependencies").is_none());
    let written = Lockfile::parse(&merged.to_yaml(Default::default()).unwrap()).unwrap();
    assert_eq!(written.project(), merged.project());
}

#[test]
fn directory_reconciliation_uses_the_peer_binding_of_the_compatible_record() {
    let config = |extensions: Value| {
        WorkspaceConfig::from_pnpm_version(
            &json!({"lockfile":{"format":"v13"},"packageExtensions":extensions}),
            &"12.29.0".parse().unwrap(),
        )
        .unwrap()
    };
    let retired = config(json!({"lib":{"dependencies":{"old":"1.0.0"}}}));
    let other = config(json!({"unrelated":{"dependencies":{"old":"1.0.0"}}}));
    let final_config = config(json!({}));
    let root = json!({"dependencies":{"host":"1.0.0","lib":"file:lib"}});
    let manifests = BTreeMap::from([
        (".".into(), root.clone()),
        (
            "lib".into(),
            json!({"name":"lib","dependencies":{"host":"^2"},"peerDependencies":{"host":"*"}}),
        ),
    ]);
    let mut current = json!({"lockfileVersion":"13.0","settings":{
        "autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":true,
        "dedupePeerDependents":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":false},
        "projects":{".":root, "lib":{"dependencies":{"host":{"specifier":"^2","version":"2.0.0"}}}},
        "packages":{"lib@file:lib":{"dependencies":{"host":{"specifier":"^2","version":"1.0.0"}},
                   "peerDependencies":{"host":{"specifier":"*","version":"1.0.0"}}},
                   "host@1.0.0":{"integrity":"sha512-host-1"},"host@2.0.0":{"integrity":"sha512-host-2"}}});
    let selected = lock(current.clone());
    let lib = &mut current["packages"]["lib@file:lib"];
    lib["peerDependencies"]["host"]["below"] = json!(true);
    lib["dependencies"]["host"]["version"] = json!("2.0.0");
    lib["dependencies"]["old"] = json!("1.0.0");
    current["packages"]["old@1.0.0"] = json!({"integrity":"sha512-old"});
    let first = lock(current);
    let merged = merge(
        &first,
        &first,
        &selected,
        Some(&locksmith::MergeContext {
            target: locksmith::MergeTarget::Ours,
            manifests: &manifests,
            configuration: &final_config,
            configurations: [&retired, &retired, &other],
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap();
    let record = &merged.project().unwrap()["snapshots"]["lib@file:lib(host@1.0.0)"];
    assert_eq!(record["dependencies"]["host"], "1.0.0");
    assert!(record["dependencies"].get("old").is_none());
    assert!(record.get("transitivePeerDependencies").is_none());
    let written = Lockfile::parse(&merged.to_yaml(Default::default()).unwrap()).unwrap();
    assert_eq!(written.project(), merged.project());
}

#[test]
fn rebuilding_a_borrowed_snapshot_rebinds_its_direct_alias_only() {
    let config = |extensions: Value, rules: Value| {
        WorkspaceConfig::from_pnpm_version(
            &json!({"lockfile":{"format":"v13"},"packageExtensions":extensions,"overrides":rules}),
            &"12.29.0".parse().unwrap(),
        )
        .unwrap()
    };
    let first_config = config(json!({"plugin":{"dependencies":{}}}), json!({}));
    let other_config = config(
        json!({"unrelated":{"dependencies":{"old":"1.0.0"}}}),
        json!({}),
    );
    let final_config = config(json!({}), json!({"parent>fallback":"npm:engine@2.0.0"}));
    let root = json!({"dependencies":{"parent":"1.0.0","available":"npm:engine@2.0.0"}});
    let manifests = BTreeMap::from([(".".into(), root.clone())]);
    let branch = |direct: &str, ordinary: &str| {
        let pin = |name| {
            if name == "engine" {
                "1.0.0"
            } else {
                "engine@1.0.0"
            }
        };
        lock(json!({"lockfileVersion":"13.0","settings":{
            "autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":true,
            "dedupePeerDependents":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":false},
            "projects":{".":root},"packages":{
            "parent@1.0.0":{"integrity":"sha512-parent","dependencies":{"plugin":"1.0.0","engine":"1.0.0","fallback":"engine@1.0.0"}},
            "plugin@1.0.0":{"integrity":"sha512-plugin","dependencies":{ordinary:pin(ordinary)},
                "peerDependencies":{ordinary:"*",direct:{"specifier":"*","version":pin(direct)}}},
            "engine@1.0.0":{"integrity":"sha512-engine-1"},"engine@2.0.0":{"integrity":"sha512-engine-2"}
        }}))
    };
    let first = branch("engine", "fallback");
    let other = branch("fallback", "engine");
    let merged = merge(
        &first,
        &first,
        &other,
        Some(&locksmith::MergeContext {
            target: locksmith::MergeTarget::Ours,
            manifests: &manifests,
            configuration: &final_config,
            configurations: [&first_config, &first_config, &other_config],
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap();
    let snapshots = &merged.project().unwrap()["snapshots"];
    let parent = &snapshots["parent@1.0.0"]["dependencies"];
    assert_eq!(parent["fallback"], "engine@2.0.0");
    let plugin =
        &snapshots[format!("plugin@{}", parent["plugin"].as_str().unwrap())]["dependencies"];
    assert_eq!(plugin["fallback"], "engine@2.0.0");
    assert_eq!(plugin["engine"], "1.0.0");
    let written = Lockfile::parse(&merged.to_yaml(Default::default()).unwrap()).unwrap();
    assert_eq!(written.project(), merged.project());
}
