use locksmith::{
    Disposition, Lockfile, LockfileError, PeerRules, PeerStatus, PeerVersionMatching,
    UnknownReason, Value, inspect, inspect_peers,
};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

fn lock(doc: &Value) -> Lockfile {
    Lockfile::parse(&doc.to_string()).unwrap()
}

#[test]
fn workspace_peer_rules_require_a_mapping() {
    let rules = json!({"peerDependencyRules": ["allowAny"]});
    assert!(matches!(
        locksmith::WorkspaceConfig::from_pnpm(&rules),
        Err(LockfileError::InvalidDocument(message)) if message.contains("peerDependencyRules")
    ));
}

#[test]
fn external_links_respect_exact_members_ancestors_and_unique_publish_directories() {
    let doc = json!({"lockfileVersion":"9.0","importers":{
        ".":{"dependencies":{
            "exact":{"specifier":"link:member","version":"link:member"},
            "nested":{"specifier":"link:owner/dist","version":"link:owner/dist"},
            "unique":{"specifier":"link:out/one","version":"link:out/one"},
            "ambiguous":{"specifier":"link:out/two","version":"link:out/two"},
            "disabled":{"specifier":"link:out/unused","version":"link:out/unused"}
        }},
        "member":{"dependencies":{"root":{"specifier":"workspace:*","version":"link:.."}}},
        "also-member":{"publishDirectory":"../member"},
        "owner":{"publishDirectory":"dist"}, "other":{"publishDirectory":"../owner/dist"},
        "one":{"publishDirectory":"../out/one"},
        "two":{"publishDirectory":"../out/two"}, "three":{"publishDirectory":"../out/two"},
        "unused":{"publishDirectory":"../out/unused","linkDirectory":false}
    }});
    let lock = lock(&doc);
    let closure = lock.dependency_closure(".").unwrap();
    assert_eq!(
        closure.importers,
        [".", "member", "owner", "one"].map(String::from).into()
    );
    assert_eq!(
        lock.dependency_closure("member").unwrap().importers,
        closure.importers
    );
    let report = inspect(&lock, &PeerRules::default(), None).unwrap();
    let outside: Vec<_> = report
        .external_links
        .iter()
        .map(|link| link.target.as_str())
        .collect();
    assert_eq!(outside, ["out/two", "out/unused"]);
}

#[test]
fn inspection_attributes_a_full_aliased_snapshot_reference_to_its_workspace() {
    let lock = lock(&json!({
        "lockfileVersion": "9.0",
        "importers":{"app":{"dependencies":{"alias":{"specifier":"npm:widget@1","version":"widget@1.0.0"}}}},
        "packages":{"widget@1.0.0":{"resolution":{},"peerDependencies":{"peer":"^1"}}},
        "snapshots":{"widget@1.0.0":{}}
    }));
    let report = inspect(&lock, &PeerRules::default(), None).unwrap();
    assert_eq!(report.summary.reachable_snapshots, 1);
    assert_eq!(report.peers[0].requirement.status, PeerStatus::Missing);
    assert_eq!(report.peers[0].direct_workspaces, ["app"]);
    assert_eq!(
        report.peers[0].example_path.as_ref().unwrap(),
        &["app", "widget@1.0.0"]
    );
}

#[test]
fn peer_inspection_uses_the_manifest_from_the_loaded_directory() {
    for reference in ["link:packages/host/dist", "file:packages/host/dist"] {
        let mut doc = json!({
            "lockfileVersion":"9.0",
            "importers":{".":{"dependencies":{"plugin":{"specifier":"1.0.0","version":"1.0.0(host@2.0.0)"}}},"packages/host":{"publishDirectory":"dist"}},
            "packages":{"plugin@1.0.0":{"resolution":{},"peerDependencies":{"host":"^1"}}},
            "snapshots":{"plugin@1.0.0(host@2.0.0)":{"dependencies":{"host":reference}}}
        });
        if reference.starts_with("file:") {
            let key = format!("host@{reference}");
            doc["packages"][&key] =
                json!({"resolution":{"directory":"packages/host/dist","type":"directory"}});
            doc["snapshots"][key] = json!({});
        }
        let lock = lock(&doc);
        assert_eq!(
            lock.linked_peer_projects(),
            BTreeSet::from(["packages/host/dist".to_owned()])
        );
        let rules = PeerRules::default();
        let mut manifests = BTreeMap::from([(
            "packages/host".into(),
            json!({"name":"host","version":"1.1.0"}),
        )]);
        let report = inspect(&lock, &rules, Some(&manifests)).unwrap();
        assert_eq!(
            report.peers[0].requirement.reason,
            Some(UnknownReason::ProviderVersion)
        );

        manifests.insert(
            "packages/host/dist".into(),
            json!({"name":"host","version":"2.0.0"}),
        );
        let report = inspect(&lock, &rules, Some(&manifests)).unwrap();
        let observed = &report.peers[0].requirement;
        assert_eq!(observed.status, PeerStatus::OutOfRange);
        assert_eq!(observed.resolved_version.as_deref(), Some("2.0.0"));

        manifests.insert(
            "packages/host/dist".into(),
            json!({"name":"host","version":"1.1.0"}),
        );
        assert!(inspect_peers(&lock, &rules, Some(&manifests)).is_empty());
    }
}

fn binding(wanted: &str, pin: &str, package: Value) -> Value {
    let snapshot = format!("plugin@1.0.0(host@{pin})");
    json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"plugin":{"specifier":"1","version":snapshot.strip_prefix("plugin@").unwrap()}}}},
        "packages":{"plugin@1.0.0":{"resolution":{},"peerDependencies":{"host":wanted}},format!("host@{pin}"):package},
        "snapshots":{snapshot:{"dependencies":{"host":pin}},format!("host@{pin}"): {}}})
}

#[test]
fn peer_policy_handles_partial_upper_bounds_exact_prereleases_and_nonregistry_sources() {
    for major in [9, 10, 11, 12] {
        let version = format!("{major}.0.0").parse().unwrap();
        let rules = PeerRules::from_pnpm(&json!({}), PeerVersionMatching::for_pnpm(Some(&version)))
            .unwrap();
        for (range, pin) in [
            (">=0.11 <=15", "15.8.0"),
            (">=0.26 <=0.34", "0.34.33"),
            ("^1", "1.4.0-rc.1"),
        ] {
            assert!(
                inspect_peers(
                    &lock(&binding(range, pin, json!({"resolution":{}}))),
                    &rules,
                    None
                )
                .is_empty(),
                "{major}: {range} with {pin}"
            );
        }
        let bad = lock(&binding(
            "19.0.0-rc.7",
            "19.0.0-rc.4",
            json!({"resolution":{}}),
        ));
        let result = inspect(&bad, &rules, None).unwrap();
        assert_eq!(result.peers[0].requirement.status, PeerStatus::OutOfRange);
        assert_eq!(
            result.peers[0].requirement.disposition,
            Disposition::Rejected
        );
        let local = lock(&binding(
            "^1",
            "file:host.tgz",
            json!({"resolution":{"tarball":"file:host.tgz"},"version":"1.4.0"}),
        ));
        // pnpm 12.0 checks the tarball locator, even for a declared 1.4.0.
        assert_eq!(inspect_peers(&local, &rules, None).is_empty(), major != 12);
        let dist_tag = inspect(
            &lock(&binding("latest", "1.4.0", json!({"resolution":{}}))),
            &rules,
            None,
        )
        .unwrap();
        assert_eq!(dist_tag.peers[0].requirement.status, PeerStatus::Unknown);
        assert_eq!(
            dist_tag.peers[0].requirement.reason,
            Some(UnknownReason::OpaqueSpecifier)
        );
        assert_eq!(
            dist_tag.peers[0].requirement.disposition,
            if major < 11 {
                Disposition::Rejected
            } else {
                Disposition::Accepted
            }
        );
    }
}

#[test]
fn known_non_semver_tarball_versions_follow_the_installers_peer_disposition() {
    let disposition = |runner: Option<&str>, wanted: &str, raw: Option<&str>| {
        let mut package = json!({"resolution":{"tarball":"file:host.tgz"}});
        if let Some(v) = raw {
            package["version"] = v.into();
        }
        let lock = lock(&binding(wanted, "file:host.tgz", package));
        let version = runner.map(|v| v.parse().unwrap());
        let rules =
            PeerRules::from_pnpm(&json!({}), PeerVersionMatching::for_pnpm(version.as_ref()))
                .unwrap();
        let report = inspect(&lock, &rules, None).unwrap();
        report
            .peers
            .first()
            .map_or((Disposition::Accepted, None), |p| {
                (p.requirement.disposition, p.requirement.reason)
            })
    };
    for pm in ["10.33.2", "11.28.0", "12.0.0", "12.29.0", "13.0.0-alpha.0"] {
        let native = pm.starts_with("12.") || pm.starts_with("13.");
        assert_eq!(
            disposition(Some(pm), "^1.0.0", Some("not-semver")),
            (Disposition::Rejected, None),
            "{pm}"
        );
        assert_eq!(
            disposition(Some(pm), "* || ^1.0.0", Some("not-semver")),
            (Disposition::Rejected, None),
            "{pm}"
        );
        assert_eq!(
            disposition(Some(pm), "*", Some("not-semver")),
            (
                if native {
                    Disposition::Accepted
                } else {
                    Disposition::Rejected
                },
                None
            ),
            "{pm}"
        );
        assert_eq!(
            disposition(Some(pm), "", Some("not-semver")).0,
            if native {
                Disposition::Accepted
            } else {
                Disposition::Rejected
            },
            "{pm}"
        );
        assert_eq!(
            disposition(Some(pm), "file:../host.tgz", Some("not-semver")).0,
            if native {
                Disposition::Accepted
            } else {
                Disposition::Rejected
            },
            "{pm}"
        );
        assert_eq!(
            disposition(Some(pm), "*", None),
            (Disposition::Unknown, Some(UnknownReason::ProviderVersion)),
            "{pm}"
        );
    }
    assert_eq!(
        disposition(None, "^1.0.0", Some("not-semver")),
        (Disposition::Rejected, None)
    );
    assert_eq!(
        disposition(None, "*", Some("not-semver")),
        (Disposition::Unknown, Some(UnknownReason::PackageManager))
    );
    assert_eq!(
        disposition(None, "*", None),
        (Disposition::Unknown, Some(UnknownReason::ProviderVersion))
    );

    // The comparison falls back to raw equality when the provider does not
    // parse. pnpm 12.7 started supplying the tarball's version to that check.
    for (pm, matches) in [
        ("11.28.0", false),
        ("12.6.0", false),
        ("12.7.0", true),
        ("13.0.0-alpha.0", true),
    ] {
        assert_eq!(
            disposition(Some(pm), "^1.0.0", Some("^1.0.0")).0 == Disposition::Accepted,
            matches,
            "{pm}"
        );
    }
    assert_eq!(
        disposition(Some("12.4.0"), "workspace:^", Some("not-semver")).0,
        Disposition::Rejected
    );
    assert_eq!(
        disposition(Some("12.4.1"), "workspace:^", Some("not-semver")).0,
        Disposition::Accepted
    );
    for (wanted, outcome) in [
        ("another-tag", Disposition::Accepted),
        ("npm:host@*", Disposition::Accepted),
        ("npm:host@^1", Disposition::Rejected),
        ("work:*", Disposition::Accepted),
        ("workspace:1", Disposition::Rejected),
    ] {
        assert_eq!(
            disposition(Some("12.29.0"), wanted, Some("not-semver")).0,
            outcome,
            "{wanted}"
        );
    }
    let opaque = lock(&binding(
        "file:other.tgz",
        "file:host.tgz",
        json!({"version":"not-semver","resolution":{"tarball":"file:host.tgz"}}),
    ));
    let standard = inspect(&opaque, &PeerRules::default(), None).unwrap();
    assert_eq!(
        standard.peers[0].requirement.disposition,
        Disposition::Unknown
    );
    assert_eq!(
        standard.peers[0].requirement.reason,
        Some(UnknownReason::OpaqueSpecifier)
    );
    // A remote archive locator without a manifest version supplies no raw
    // version to compare, even when the native runner accepts a wildcard.
    let url = "https://example.org/host.tgz";
    let remote = lock(&binding("*", url, json!({"resolution":{"tarball":url}})));
    let rules = PeerRules::from_pnpm(&json!({}), PeerVersionMatching::Pnpm12).unwrap();
    assert_eq!(
        inspect(&remote, &rules, None).unwrap().peers[0]
            .requirement
            .reason,
        Some(UnknownReason::ProviderVersion)
    );
}

#[test]
fn tarball_peer_providers_do_not_require_an_external_directory_manifest() {
    let native = Lockfile::parse(include_str!("fixtures/file-provider/merge-base.yaml")).unwrap();
    assert!(native.linked_peer_projects().is_empty());
}

#[test]
fn peer_diagnostics_preserve_the_recorded_reference_when_its_package_is_missing() {
    let mut doc = binding("^1", "1.0.0", json!({"resolution":{}}));
    doc["packages"]
        .as_object_mut()
        .unwrap()
        .remove("host@1.0.0");
    let incomplete = lock(&doc);
    let issues = inspect_peers(&incomplete, &PeerRules::default(), None);
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].peer, "host");
    assert_eq!(issues[0].resolved.as_deref(), Some("1.0.0"));
    assert!(matches!(
        inspect(&incomplete, &PeerRules::default(), None),
        Err(LockfileError::InvalidGraph(_))
    ));
}

#[test]
fn reports_distinct_policy_exceptions_and_unknown_link_versions() {
    let data = binding("^1", "2.0.0", json!({"resolution":{}}));
    for major in [9, 10, 11, 12] {
        let version = format!("{major}.0.0").parse().unwrap();
        let mode = PeerVersionMatching::for_pnpm(Some(&version));
        let rules = PeerRules::from_pnpm(
            &json!({"peerDependencyRules":{"allowedVersions":{"plugin@1>host":"2"}}}),
            mode,
        )
        .unwrap();
        let output = inspect(&lock(&data), &rules, None).unwrap();
        assert_eq!(output.peers[0].requirement.status, PeerStatus::Allowed);
        assert_eq!(
            output.peers[0].requirement.exception.as_deref(),
            Some("allowedVersions/plugin@1>host")
        );
        assert_eq!(
            output.peers[0].requirement.disposition,
            if major == 9 {
                Disposition::Rejected
            } else {
                Disposition::Accepted
            }
        );
    }
    let impossible_exception = PeerRules::from_pnpm(
        &json!({"peerDependencyRules":{"allowedVersions":{"host":">=2.0.0 <1.0.0"}}}),
        PeerVersionMatching::Pnpm10,
    )
    .unwrap();
    assert_eq!(
        inspect(&lock(&data), &impossible_exception, None)
            .unwrap()
            .peers[0]
            .requirement
            .status,
        PeerStatus::OutOfRange
    );
    let unclear = inspect(
        &lock(&binding("latest", "1.0.0-rc.1", json!({"resolution":{}}))),
        &PeerRules::from_pnpm(&json!({}), PeerVersionMatching::Unspecified).unwrap(),
        None,
    )
    .unwrap();
    assert_eq!(
        unclear.peers[0].requirement.reason,
        Some(UnknownReason::PackageManager)
    );
    let mut data = data;
    data["snapshots"]["plugin@1.0.0(host@2.0.0)"]["dependencies"]["host"] = json!("link:linked");
    data["importers"]["linked"] = json!({});
    let lock = lock(&data);
    let policy = PeerRules::default();
    let report = inspect(&lock, &policy, None).unwrap();
    assert_eq!(report.peers[0].requirement.status, PeerStatus::Unknown);
    assert_eq!(
        report.peers[0].requirement.reason,
        Some(UnknownReason::ProviderVersion)
    );
    assert_eq!(
        report.peers[0].requirement.disposition,
        Disposition::Unknown
    );
    assert_eq!(
        report.peers[0].bindings[0].reference.as_deref(),
        Some("link:linked")
    );
    let manifests = BTreeMap::from([("linked".into(), json!({"name":"host","version":"1.0.0"}))]);
    assert!(
        inspect(&lock, &policy, Some(&manifests))
            .unwrap()
            .peers
            .is_empty()
    );
}

#[test]
fn counts_each_workspace_once_across_links_cycles_dev_edges_and_orphans() {
    let dep = |v: &str| json!({"specifier":"*","version":v});
    let mut data = json!({"lockfileVersion":"9.0","importers":{
        "host":{"dependencies":{"leaf":dep("1.0.0")},"devDependencies":{"devtool":dep("1.0.0")}},
        "isolated":{}
    },"packages":{
        "adapter@1.0.0":{"resolution":{}},"leaf@1.0.0":{"resolution":{},"peerDependencies":{"peer":"^1"}},
        "peer@1.5.0":{"resolution":{}}, "devtool@1.0.0":{"resolution":{},"peerDependencies":{"types":"*"}},
        "orphan@1.0.0":{"resolution":{},"peerDependencies":{"gone":"*"}}
    },"snapshots":{"adapter@1.0.0":{"dependencies":{"host":"link:host","sibling":"link:../external"}},
        "leaf@1.0.0":{"dependencies":{"adapter":"1.0.0"}},"devtool@1.0.0":{},"orphan@1.0.0":{},
        "peer@1.5.0":{}}});
    for i in 0..70 {
        data["importers"][format!("apps/{i:02}")] =
            json!({"dependencies":{"adapter":dep("1.0.0")}});
    }
    let input = lock(&data);
    let output = inspect(&input, &PeerRules::default(), None).unwrap();
    let group = |peer: &str| {
        output
            .peers
            .iter()
            .find(|g| g.requirement.peer == peer)
            .unwrap()
    };
    assert_eq!(group("peer").direct_workspaces, ["host"]);
    assert_eq!(group("peer").reachable_workspaces.len(), 71);
    assert_eq!(group("peer").matching_versions_in_lock, ["1.5.0"]);
    assert_eq!(
        group("peer").example_path.as_deref().unwrap(),
        ["host", "leaf@1.0.0"]
    );
    assert_eq!(group("types").reachable_workspaces, ["host"]);
    assert!(group("gone").example_path.is_none());
    assert_eq!(
        output.external_links.iter().next().unwrap().target,
        "../external"
    );
    for g in &output.peers {
        let expected: BTreeSet<_> = data["importers"]
            .as_object()
            .unwrap()
            .keys()
            .filter(|id| {
                let reached = input.dependency_closure(id).unwrap();
                g.bindings
                    .iter()
                    .any(|s| reached.snapshots.contains(&s.snapshot))
            })
            .cloned()
            .collect();
        assert_eq!(expected, g.reachable_workspaces.iter().cloned().collect());
    }
    let from_app = input.dependency_closure("apps/69").unwrap();
    assert!(from_app.importers.contains("host") && from_app.snapshots.contains("leaf@1.0.0"));
    assert!(!from_app.snapshots.contains("devtool@1.0.0"));
}

#[test]
fn rejects_malformed_peer_declarations_with_their_location() {
    for (field, value, tail) in [
        ("peerDependencies", json!([]), vec![]),
        ("peerDependencies", json!({"host":["^1"]}), vec!["host"]),
        (
            "peerDependenciesMeta",
            json!({"host":{"optional":"true"}}),
            vec!["host", "optional"],
        ),
    ] {
        let mut data = binding("^1", "1.0.0", json!({"resolution":{}}));
        data["packages"]["plugin@1.0.0"][field] = value;
        let mut path = vec!["packages", "plugin@1.0.0", field];
        path.extend(tail);
        assert!(
            matches!(Lockfile::parse(&data.to_string()),Err(LockfileError::InvalidGraph(issues)) if issues.iter().any(|i|i.path==path))
        );
    }
}

#[test]
fn comparator_intersections_wildcards_and_prerelease_bounds_hold_in_every_policy() {
    for policy in [
        PeerVersionMatching::Pnpm9,
        PeerVersionMatching::Pnpm10,
        PeerVersionMatching::Pnpm11,
        PeerVersionMatching::Pnpm12,
        PeerVersionMatching::Pnpm12Strict,
        PeerVersionMatching::Pnpm12UpdatedWildcards,
        PeerVersionMatching::Unspecified,
    ] {
        let rules = PeerRules {
            version_matching: policy,
            ..PeerRules::default()
        };
        // The real pnpm peers-check oracle exercises these same disjoint
        // ranges. Native sets retain disjoint comparator bounds; npm sets
        // intersect them. The 12.28 boundary also changes ordered wildcard bounds.
        for (wanted, version, expected) in [
            ("^4.0.0-rc.7", "4.0.0-rc.6", [false; 3]),
            ("^4.0.0-rc.7", "4.0.0-rc.7", [true; 3]),
            (">1.0.0-rc.1", "1.0.0-rc.1", [false; 3]),
            (">1.0.0-rc.1", "1.0.0-alpha.1", [false; 3]),
            (">1.0.0-rc.1", "1.0.0-rc.2", [true; 3]),
            (">=2.0.0 <1.0.0", "0.8.0", [false, true, true]),
            (">=2.0.0 <1.0.0", "2.1.0", [false, true, true]),
            (">=2.0.0 <3.0.0", "2.1.0", [true; 3]),
            (">= 2.0.0 < 1.0.0 || ^4", "2.1.0", [false, true, true]),
            (">=2.0.0 <1.0.0 || ^4", "4.1.0", [true; 3]),
            (">*", "2.1.0", [false, true, false]),
            ("*", "2.1.0", [true; 3]),
            (">1", "2.1.0", [true; 3]),
            ("1.0.0 - 3.0.0", "2.1.0", [true; 3]),
        ] {
            let satisfies = match policy {
                PeerVersionMatching::Pnpm12 | PeerVersionMatching::Pnpm12Strict => expected[1],
                PeerVersionMatching::Pnpm12UpdatedWildcards => expected[2],
                PeerVersionMatching::Unspecified => expected.iter().all(|value| *value),
                _ => expected[0],
            };
            let report = inspect(
                &lock(&binding(wanted, version, json!({"resolution":{}}))),
                &rules,
                None,
            )
            .unwrap();
            assert_eq!(
                report.peers.is_empty(),
                satisfies,
                "{policy:?}: {version} in {wanted}"
            );
            if !satisfies {
                let g = &report.peers[0];
                let ambiguous = policy == PeerVersionMatching::Unspecified
                    && expected.iter().any(|value| *value != expected[0]);
                assert_eq!(
                    g.requirement.status,
                    if ambiguous {
                        PeerStatus::Unknown
                    } else {
                        PeerStatus::OutOfRange
                    }
                );
                assert_eq!(
                    g.requirement.disposition,
                    if ambiguous {
                        Disposition::Unknown
                    } else {
                        Disposition::Rejected
                    }
                );
                assert!(g.matching_versions_in_lock.is_empty());
            }
        }
    }
}

#[test]
fn external_links_identify_importers_and_snapshots_with_the_same_key() {
    let key = "app@1.0.0";
    let data = json!({"lockfileVersion":"9.0",
        "importers":{key:{"dependencies":{"other":{"specifier":"link:../shared","version":"link:../shared"}}}},
        "packages":{key:{"resolution":{}}},
        "snapshots":{key:{"dependencies":{"other":"link:shared"}}}});
    let report = inspect(&lock(&data), &PeerRules::default(), None).unwrap();
    let kinds: BTreeSet<_> = report
        .external_links
        .iter()
        .filter(|l| l.from == key && l.dependency == "other" && l.target == "shared")
        .map(|l| l.source_kind)
        .collect();
    assert_eq!(
        kinds,
        BTreeSet::from([
            locksmith::LinkSource::Importer,
            locksmith::LinkSource::Snapshot
        ])
    );
}

#[test]
fn allowed_exceptions_update_unknown_reasons_and_check_all_scoped_rules() {
    let mut linked = binding("^1", "2.0.0", json!({"resolution":{}}));
    linked["snapshots"]["plugin@1.0.0(host@2.0.0)"]["dependencies"]["host"] = json!("link:linked");
    linked["importers"]["linked"] = json!({});
    let linked_lock = lock(&linked);
    let allow_any_pnpm12 = PeerRules::from_pnpm(
        &json!({"peerDependencyRules":{"allowAny":["host"]}}),
        PeerVersionMatching::Pnpm12,
    )
    .unwrap();
    let accepted_link = inspect(&linked_lock, &allow_any_pnpm12, None).unwrap();
    assert_eq!(
        accepted_link.peers[0].requirement.status,
        PeerStatus::Allowed
    );
    assert_eq!(
        accepted_link.peers[0].requirement.disposition,
        Disposition::Accepted
    );
    assert_eq!(accepted_link.peers[0].requirement.reason, None);

    let allow_any_unspecified = PeerRules::from_pnpm(
        &json!({"peerDependencyRules":{"allowAny":["host"]}}),
        PeerVersionMatching::Unspecified,
    )
    .unwrap();
    let unknown_link = inspect(&linked_lock, &allow_any_unspecified, None).unwrap();
    assert_eq!(
        unknown_link.peers[0].requirement.disposition,
        Disposition::Unknown
    );
    assert_eq!(
        unknown_link.peers[0].requirement.reason,
        Some(UnknownReason::ProviderVersion)
    );

    let out_of_range = lock(&binding("^1", "2.0.0", json!({"resolution":{}})));
    let unknown_pm = inspect(&out_of_range, &allow_any_unspecified, None).unwrap();
    assert_eq!(unknown_pm.peers[0].requirement.status, PeerStatus::Allowed);
    assert_eq!(
        unknown_pm.peers[0].requirement.disposition,
        Disposition::Unknown
    );
    assert_eq!(
        unknown_pm.peers[0].requirement.reason,
        Some(UnknownReason::PackageManager)
    );

    let multi_scoped = PeerRules::from_pnpm(
        &json!({"peerDependencyRules":{"allowedVersions":{"plugin@1>host":"2","plugin@1.0.0>host":"3"}}}),
        PeerVersionMatching::Pnpm12,
    )
    .unwrap();
    let multi_report = inspect(&out_of_range, &multi_scoped, None).unwrap();
    assert_eq!(
        multi_report.peers[0].requirement.status,
        PeerStatus::Allowed
    );
    assert_eq!(
        multi_report.peers[0].requirement.disposition,
        Disposition::Accepted
    );
    assert_eq!(
        multi_report.peers[0].requirement.exception.as_deref(),
        Some("allowedVersions/plugin@1>host")
    );

    for non_matching in [
        json!({"another-peer": "2"}),
        json!({"host@2": "2"}),
        json!({"host@1": "2"}),
        json!({"plugin>host@1": "2"}),
    ] {
        let rules = PeerRules::from_pnpm(
            &json!({"peerDependencyRules":{"allowedVersions":non_matching}}),
            PeerVersionMatching::Pnpm12,
        )
        .unwrap();
        let report = inspect(&out_of_range, &rules, None).unwrap();
        assert_eq!(
            report.peers[0].requirement.status,
            PeerStatus::OutOfRange,
            "{non_matching}"
        );
        assert_eq!(
            report.peers[0].requirement.disposition,
            Disposition::Rejected,
            "{non_matching}"
        );
    }

    let matching_peer_range = PeerRules::from_pnpm(
        &json!({"peerDependencyRules":{"allowedVersions":{"plugin>host@2":"2"}}}),
        PeerVersionMatching::Pnpm12,
    )
    .unwrap();
    let matched = inspect(&out_of_range, &matching_peer_range, None).unwrap();
    assert_eq!(matched.peers[0].requirement.status, PeerStatus::Allowed);
    assert_eq!(
        matched.peers[0].requirement.disposition,
        Disposition::Accepted
    );
}

#[test]
fn inspection_distinguishes_pnpm_12_range_policies_within_the_same_family() {
    let input = lock(&binding(">*", "1.0.0", json!({"resolution":{}})));
    for (version, detail) in [
        ("12.0.0", None),
        ("12.4.1", None),
        ("12.21.0", None),
        ("12.22.0", Some("pnpm12Strict")),
        ("12.27.0", Some("pnpm12Strict")),
        ("12.28.0", Some("pnpm12UpdatedWildcards")),
        ("12.29.0", Some("pnpm12UpdatedWildcards")),
        ("12.30.0", Some("pnpm12NpmRanges")),
        ("12.30.1", Some("pnpm12NpmRanges")),
        ("13.0.0-alpha.0", Some("pnpm12UpdatedWildcards")),
    ] {
        let rules = PeerRules {
            version_matching: PeerVersionMatching::for_pnpm(Some(&version.parse().unwrap())),
            ..Default::default()
        };
        let report = serde_json::to_value(inspect(&input, &rules, None).unwrap()).unwrap();
        assert_eq!(report["peerPolicy"], "pnpm12");
        assert_eq!(
            report.get("peerRangePolicy").and_then(Value::as_str),
            detail,
            "{version}"
        );
    }
}

#[test]
fn a_legacy_prerelease_lower_bound_is_not_replaced_by_the_stable_core() {
    let rules = PeerRules {
        version_matching: PeerVersionMatching::Pnpm10,
        ..Default::default()
    };
    let lock = lock(&binding(
        ">=2.0.0-rc.02 <3.0.0",
        "2.0.0-rc.1",
        json!({"resolution":{}}),
    ));
    let report = inspect(&lock, &rules, None).unwrap();
    assert_eq!(report.peers[0].requirement.status, PeerStatus::OutOfRange);
}

#[test]
fn peer_reports_follow_the_runner_on_either_side_of_the_numeric_limit() {
    for (wanted, old, new) in [
        ("==*", true, false),
        ("= =*", false, false),
        ("npm:host@1.2+build", true, true),
        ("1.2.3 - 2.3.4 +build", false, true),
        (">=2.0.0 <2.0.9007199254740991", false, true),
    ] {
        let input = lock(&binding(wanted, "1.1.0", json!({"resolution":{}})));
        for (version, rejected) in [("12.29.0", old), ("12.30.1", new)] {
            let rules = PeerRules {
                version_matching: PeerVersionMatching::for_pnpm(Some(&version.parse().unwrap())),
                ..Default::default()
            };
            let report = inspect(&input, &rules, None).unwrap();
            assert_eq!(
                report
                    .peers
                    .iter()
                    .any(|group| group.requirement.disposition == Disposition::Rejected),
                rejected,
                "{version} {wanted}"
            );
        }
    }
}

#[test]
fn pnpm_12_30_peer_reports_distinguish_wildcards_builds_and_wide_components() {
    for (wanted, pin, accepted) in [
        ("* >=0.0.0", "0.0.0-rc.1", true),
        ("==*", "1.2.3-rc.1", true),
        ("^v*", "0.0.0-rc.1", true),
        ("1.2+build", "1.2.3", false),
        ("1.2.3+build", "1.2.3", true),
        ("1.0.9007199254740991", "1.0.9007199254740991", true),
        ("1.0.9007199254740991", "1.0.900719925474100", false),
        (">=1.0.900719925474100", "1.1.0-rc.0", true),
        ("1.x", "1.0.900719925474100-rc.1", true),
        ("workspace:x", "file:host.tgz", true),
    ] {
        let package = if pin.starts_with("file:") {
            json!({"version":"not-semver","resolution":{"tarball":pin}})
        } else {
            json!({"resolution":{}})
        };
        let input = lock(&binding(wanted, pin, package));
        let rules = PeerRules {
            version_matching: PeerVersionMatching::for_pnpm(Some(&"12.30.1".parse().unwrap())),
            ..Default::default()
        };
        let report = inspect(&input, &rules, None).unwrap();
        assert_eq!(
            report.peers.is_empty(),
            accepted,
            "{pin} with {wanted}: {:?}",
            report.peers
        );
        if !accepted {
            assert_eq!(
                report.peers[0].requirement.disposition,
                Disposition::Rejected
            );
        }
    }
}

#[test]
fn pnpm12_peer_reports_respect_prerelease_comparator_lower_bounds() {
    let input = lock(&binding("^1", "1.0.0-rc.1", json!({"resolution":{}})));
    for (policy, expected) in [
        (PeerVersionMatching::Pnpm9, None),
        (PeerVersionMatching::Pnpm10, None),
        (PeerVersionMatching::Pnpm11, None),
        (
            PeerVersionMatching::Pnpm12,
            Some((PeerStatus::OutOfRange, Disposition::Rejected)),
        ),
        (
            PeerVersionMatching::Unspecified,
            Some((PeerStatus::Unknown, Disposition::Unknown)),
        ),
    ] {
        let rules = PeerRules {
            version_matching: policy,
            ..Default::default()
        };
        let report = inspect(&input, &rules, None).unwrap();
        assert_eq!(
            report
                .peers
                .first()
                .map(|p| (p.requirement.status, p.requirement.disposition)),
            expected,
            "{policy:?}"
        );
        if let Some(peer) = report.peers.first() {
            assert!(peer.matching_versions_in_lock.is_empty(), "{policy:?}");
        }
    }
}

#[test]
fn inventory_distinguishes_releases_from_installed_instances_and_deduplicates_versions() {
    let doc = json!({
        "lockfileVersion":"9.0",
        "importers":{
            ".":{"dependencies":{"plugin":{"specifier":"1.0.0","version":"1.0.0(host@1.0.0)"}}},
            "other":{"dependencies":{"plugin":{"specifier":"1.0.0","version":"1.0.0(host@2.0.0)"}}}
        },
        "packages":{
            "plugin@1.0.0":{"resolution":{},"peerDependencies":{"host":"^1.0.0"}},
            "host@2.0.0":{"resolution":{}},
            "host@file:../local":{"resolution":{},"name":"host","version":"1.0.0"},
            "host@1.0.0":{"resolution":{}},
            "singleton@1.0.0":{"resolution":{}}
        },
        "snapshots":{
            "plugin@1.0.0(host@1.0.0)":{"dependencies":{"host":"1.0.0"}},
            "plugin@1.0.0(host@2.0.0)":{"dependencies":{"host":"2.0.0"}},
            "host@1.0.0":{}, "host@2.0.0":{}, "host@file:../local":{}, "singleton@1.0.0":{}
        }
    });
    let result = inspect(&lock(&doc), &PeerRules::default(), None).unwrap();
    assert_eq!(
        result
            .multiplicity
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>(),
        ["host", "plugin"]
    );
    let host = &result.multiplicity[0];
    assert_eq!(
        host.releases
            .iter()
            .map(|r| (r.id.as_str(), r.version.as_deref(), r.snapshots))
            .collect::<Vec<_>>(),
        [
            ("host@1.0.0", Some("1.0.0"), 1),
            ("host@2.0.0", Some("2.0.0"), 1),
            ("host@file:../local", Some("1.0.0"), 1),
        ]
    );
    let plugin = &result.multiplicity[1];
    assert_eq!(plugin.releases.len(), 1);
    assert_eq!(plugin.releases[0].snapshots, 2);
    assert_eq!(result.peers.len(), 1);
    assert_eq!(result.peers[0].requirement.status, PeerStatus::OutOfRange);
    assert_eq!(result.peers[0].matching_versions_in_lock, ["1.0.0"]);
}
