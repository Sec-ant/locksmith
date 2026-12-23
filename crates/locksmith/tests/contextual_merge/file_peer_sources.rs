use locksmith::{Lockfile, LockfileError, MergeContext, MergeTarget, WorkspaceConfig, merge};
use serde_json::json;
use std::collections::BTreeMap;

const ENGINE: &str = "1.0.0";
const FILE: &str = "file:assets/engine.tgz";
const WIDGET: &str = "widget@1.0.0(engine@1.0.0)";
const BASE: &str = include_str!("../fixtures/file-provider/merge-base.yaml");
const DONOR: &str = include_str!("../fixtures/file-provider/merge-donor.yaml");

const OPPOSED: [&str; 3] = [
    include_str!("../fixtures/file-provider/opposed-ancestor.yaml"),
    include_str!("../fixtures/file-provider/opposed-ours.yaml"),
    include_str!("../fixtures/file-provider/opposed-theirs.yaml"),
];

// The native histories take apps/new from the second parent. The first
// parent supplies apps/stable and, when present, the independent apps/other.
fn each_direction(inputs: [&str; 3], check: impl Fn(bool, [&Lockfile; 3], &MergeContext)) {
    let [base, ours, theirs] = inputs.map(|source| Lockfile::parse(source).unwrap());
    let native = ours.project().unwrap();
    let mut manifests = BTreeMap::new();
    for id in native["importers"].as_object().unwrap().keys() {
        let doc = if id == "apps/new" {
            theirs.project().unwrap()
        } else {
            native
        };
        let deps: BTreeMap<_, _> = doc["importers"][id]["dependencies"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, dep)| (name, &dep["specifier"]))
            .collect();
        manifests.insert(id.clone(), json!({"dependencies": deps}));
    }
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"autoInstallPeers":true,"dedupePeers":true,"linkWorkspacePackages":false,"overrides":native["overrides"]}),
        &"10.33.2".parse().unwrap(),
    ).unwrap();
    for (left, right, first) in [(&ours, &theirs, true), (&theirs, &ours, false)] {
        for (target, prefers_first) in [(MergeTarget::Ours, first), (MergeTarget::Theirs, !first)] {
            let context = MergeContext {
                target,
                configuration: &config,
                configurations: [&config; 3],
                manifests: &manifests,
                patches: &BTreeMap::new(),
                registry: None,
            };
            check(prefers_first, [&base, left, right], &context);
        }
    }
}

#[test]
fn an_adopted_consumer_keeps_the_importers_registry_engine() {
    let unrelated = [
        include_str!("../fixtures/file-provider/unrelated-ancestor.yaml"),
        include_str!("../fixtures/file-provider/unrelated-ours.yaml"),
        include_str!("../fixtures/file-provider/unrelated-theirs.yaml"),
    ];
    for (inputs, note) in [([BASE, BASE, DONOR], false), (unrelated, true)] {
        each_direction(inputs, |_, [base, ours, theirs], context| {
            let merged = merge(base, ours, theirs, Some(context)).unwrap();
            let doc = merged.project().unwrap();
            let provider = &doc["importers"]["apps/new"]["dependencies"]["engine"]["version"];
            assert_eq!(provider, ENGINE);
            assert_eq!(
                &doc["snapshots"][WIDGET]["dependencies"]["engine"],
                provider
            );
            if note {
                assert_eq!(
                    doc["importers"]["apps/other"]["dependencies"]["note"]["version"],
                    "1.0.0"
                );
            }
        });
    }
}

#[test]
fn a_consumer_without_an_independent_provider_can_reuse_the_target_instance() {
    let base = include_str!("../fixtures/file-provider/noimport-base.yaml");
    let donor = include_str!("../fixtures/file-provider/noimport-donor.yaml");
    each_direction(
        [base, base, donor],
        |prefers_base, [base, ours, theirs], context| {
            let merged = merge(base, ours, theirs, Some(context)).unwrap();
            let doc = merged.project().unwrap();
            assert_eq!(
                doc["snapshots"][WIDGET]["dependencies"]["engine"],
                if prefers_base { FILE } else { ENGINE }
            );
        },
    );
}

#[test]
fn independently_witnessed_file_and_registry_providers_cannot_share_one_flat_key() {
    for inputs in [
        OPPOSED,
        [
            include_str!("../fixtures/file-provider/watched-ancestor.yaml"),
            include_str!("../fixtures/file-provider/watched-ours.yaml"),
            include_str!("../fixtures/file-provider/watched-theirs.yaml"),
        ],
    ] {
        each_direction(inputs, |_, [base, ours, theirs], context| {
            let result = merge(base, ours, theirs, Some(context));
            assert!(
                matches!(result, Err(LockfileError::ResolutionRequired{ref path,..})
                if path==&["snapshots",WIDGET,"engine"]),
                "{result:?}"
            );
        });
    }
}

#[test]
fn two_provider_requirements_need_one_complete_consumer_record() {
    let inputs = [
        include_str!("../fixtures/file-provider/two-required-providers/ancestor.yaml"),
        include_str!("../fixtures/file-provider/two-required-providers/ours.yaml"),
        include_str!("../fixtures/file-provider/two-required-providers/theirs.yaml"),
    ];
    each_direction(inputs, |_, [base, ours, theirs], context| {
        // The new widget tarball binds codec and engine. Each parent shares one
        // registry instance with its own importer, and uses a file for the other.
        let result = merge(base, ours, theirs, Some(context));
        assert!(matches!(
            result,
            Err(LockfileError::ResolutionRequired { path, .. })
                if path == ["snapshots", "widget@file:assets/widget.tgz(codec@1.0.0)(engine@1.0.0)"]
        ));
    });
}

#[test]
fn file_peers_follow_the_effective_host_and_importer_declarations() {
    fn configuration(lock: &str) -> WorkspaceConfig {
        let native = Lockfile::parse(lock).unwrap();
        WorkspaceConfig::from_pnpm_version(
            &json!({"autoInstallPeers":true,"dedupePeers":true,"linkWorkspacePackages":false,
                "overrides": native.project().unwrap()["overrides"]}),
            &"10.33.2".parse().unwrap(),
        )
        .unwrap()
    }

    let registry_to_file = [
        include_str!("../fixtures/file-provider/scoped-host/registry-to-file/base.yaml"),
        include_str!("../fixtures/file-provider/scoped-host/registry-to-file/ours.yaml"),
        include_str!("../fixtures/file-provider/scoped-host/registry-to-file/theirs.yaml"),
    ];
    let file_to_registry = [
        include_str!("../fixtures/file-provider/scoped-host/file-to-registry/base.yaml"),
        include_str!("../fixtures/file-provider/scoped-host/file-to-registry/ours.yaml"),
        include_str!("../fixtures/file-provider/scoped-host/file-to-registry/theirs.yaml"),
    ];
    let nested = [
        include_str!("../fixtures/file-provider/scoped-host/through-relay/base.yaml"),
        include_str!("../fixtures/file-provider/scoped-host/through-relay/ours.yaml"),
        include_str!("../fixtures/file-provider/scoped-host/through-relay/theirs.yaml"),
    ];
    let global = [
        include_str!("../fixtures/file-provider/scoped-host/global/base.yaml"),
        include_str!("../fixtures/file-provider/scoped-host/global/ours.yaml"),
        include_str!("../fixtures/file-provider/scoped-host/global/theirs.yaml"),
    ];
    for (inputs, explicit, prior, current, observer) in [
        (registry_to_file, None, ENGINE, FILE, ENGINE),
        (file_to_registry, None, FILE, ENGINE, FILE),
        (nested, None, ENGINE, FILE, ENGINE),
        (global, None, ENGINE, FILE, FILE),
        (
            registry_to_file,
            Some(include_str!(
                "../fixtures/file-provider/scoped-host/registry-to-file/theirs-direct.yaml"
            )),
            ENGINE,
            FILE,
            ENGINE,
        ),
        (
            file_to_registry,
            Some(include_str!(
                "../fixtures/file-provider/scoped-host/file-to-registry/theirs-direct.yaml"
            )),
            FILE,
            ENGINE,
            FILE,
        ),
    ] {
        let [ancestor, configured, donor] = inputs;
        let old = configuration(ancestor);
        let new = configuration(configured);
        each_direction(
            [ancestor, configured, explicit.unwrap_or(donor)],
            |_, [base, ours, theirs], parents| {
                let native = [ours, theirs].map(|lock| lock.project().unwrap());
                let branch_configs = native.map(|doc| {
                    if doc["overrides"] == base.project().unwrap()["overrides"] {
                        &old
                    } else {
                        &new
                    }
                });
                for (final_config, host, observer) in
                    [(&old, prior, prior), (&new, current, observer)]
                {
                    let context = MergeContext {
                        configuration: final_config,
                        configurations: [&old, branch_configs[0], branch_configs[1]],
                        ..*parents
                    };
                    let merged = merge(base, ours, theirs, Some(&context)).unwrap();
                    let doc = merged.project().unwrap();
                    let records = &doc["snapshots"];
                    assert_eq!(
                        records["observer@1.0.0"]["dependencies"]["engine"],
                        observer
                    );
                    assert_eq!(records["host@2.0.0"]["dependencies"]["engine"], host);
                    let provider = if explicit.is_some() { prior } else { host };
                    assert_eq!(records[WIDGET]["dependencies"]["engine"], provider);
                    if inputs == nested {
                        // These parents retain an independently installed optional consumer.
                        let relay = &records["relay@1.0.0(engine@1.0.0)"];
                        assert_eq!(relay["dependencies"]["absent-view"], ENGINE);
                        assert!(records["absent-view@1.0.0"].get("dependencies").is_none());
                    }
                    for (key, body) in records.as_object().unwrap() {
                        if key.starts_with("widget@") || key.starts_with("relay@") {
                            assert!(
                                native
                                    .iter()
                                    .any(|parent| parent["snapshots"].get(key) == Some(body)),
                                "the provider binding must use a complete native record for {key}"
                            );
                        }
                    }
                }
            },
        );
    }
}

// The configured parent is the second input in these histories.
fn each_configured_merge(inputs: [&str; 3], version: &str, check: impl Fn(&serde_json::Value)) {
    let runner = version.parse().unwrap();
    let configuration = |lock: &Lockfile| {
        let doc = lock.project().unwrap();
        let mut settings = doc["settings"].clone();
        settings["overrides"] = doc["overrides"].clone();
        settings["linkWorkspacePackages"] = false.into();
        WorkspaceConfig::from_pnpm_version(&settings, &runner).unwrap()
    };
    let final_config = configuration(&Lockfile::parse(inputs[1]).unwrap());
    each_direction(inputs, |_, locks @ [base, ours, theirs], parents| {
        let configs = locks.map(configuration);
        let context = MergeContext {
            configuration: &final_config,
            configurations: configs.each_ref(),
            ..*parents
        };
        let output = merge(base, ours, theirs, Some(&context)).unwrap();
        check(&output.project().unwrap()["snapshots"]);
    });
}

#[test]
fn a_nested_npm_alias_supplies_its_real_name_under_the_runners_peer_rules() {
    const BASE: &str =
        include_str!("../fixtures/file-provider/scoped-host/through-relay/base.yaml");
    let before = [
        BASE,
        include_str!("../fixtures/file-provider/scoped-host/nested-alias/11.7/ours.yaml"),
        include_str!("../fixtures/file-provider/scoped-host/nested-alias/11.7/theirs.yaml"),
    ];
    let after = [
        BASE,
        include_str!("../fixtures/file-provider/scoped-host/nested-alias/11.8/ours.yaml"),
        include_str!("../fixtures/file-provider/scoped-host/nested-alias/11.8/theirs.yaml"),
    ];
    let requested = [
        include_str!("../fixtures/file-provider/scoped-host/nested-alias/requested/base.yaml"),
        include_str!("../fixtures/file-provider/scoped-host/nested-alias/requested/ours.yaml"),
        include_str!("../fixtures/file-provider/scoped-host/nested-alias/requested/theirs.yaml"),
    ];
    for (version, inputs, bound_release, bound_reference) in [
        ("11.7.0", before, ENGINE, FILE),
        ("11.7.0", requested, "2.0.0", "2.0.0"),
        ("11.8.0", after, "2.0.0", "2.0.0"),
    ] {
        each_configured_merge(inputs, version, |records| {
            let context_ref = format!("1.0.0(engine@{bound_release})");
            let host = &records["host@2.0.0"]["dependencies"];
            assert_eq!(host["engine"], FILE);
            assert_eq!(host["relay"], context_ref);
            let relay = &records[format!("relay@{context_ref}")]["dependencies"];
            assert_eq!(relay["archive-view"], "engine@2.0.0");
            assert_eq!(relay["widget"], context_ref);
            assert_eq!(
                records[format!("widget@{context_ref}")]["dependencies"]["engine"],
                bound_reference
            );
            assert_eq!(records["observer@1.0.0"]["dependencies"]["engine"], ENGINE);
        });
    }
}

#[test]
fn removing_nested_consumers_retires_only_the_peer_no_child_uses() {
    let base =
        include_str!("../fixtures/file-provider/scoped-host/nested-alias/retirement/base.yaml");
    let donor = include_str!(
        "../fixtures/file-provider/scoped-host/nested-alias/retirement/with-consumers.yaml"
    );
    let remove_one = include_str!(
        "../fixtures/file-provider/scoped-host/nested-alias/retirement/remove-sidecar.yaml"
    );
    let remove_both = include_str!(
        "../fixtures/file-provider/scoped-host/nested-alias/retirement/remove-both.yaml"
    );
    for (rules, keep_widget) in [(remove_one, true), (remove_both, false)] {
        each_configured_merge([base, rules, donor], "11.8.0", |records| {
            // The importer reaches host through a plugin's peer. Changing relay
            // can change the host's reference while the host keeps its key.
            let reference = if keep_widget {
                "1.0.0(engine@2.0.0)"
            } else {
                ENGINE
            };
            assert_eq!(records["host@2.0.0"]["dependencies"]["relay"], reference);
            let relay = &records[format!("relay@{reference}")];
            assert_eq!(relay["dependencies"]["archive-view"], "engine@2.0.0");
            assert!(relay["dependencies"].get("sidecar").is_none());
            if keep_widget {
                assert_eq!(relay["dependencies"]["widget"], reference);
                assert_eq!(relay["transitivePeerDependencies"], json!(["engine"]));
            } else {
                assert!(relay["dependencies"].get("widget").is_none());
                assert!(relay.get("transitivePeerDependencies").is_none());
            }
        });
    }
}

#[test]
fn a_strict_peer_range_must_accept_the_file_instance_that_the_importer_shares() {
    let inputs = [
        include_str!("../fixtures/file-provider/required-range/base.yaml"),
        include_str!("../fixtures/file-provider/required-range/ours.yaml"),
        include_str!("../fixtures/file-provider/required-range/theirs.yaml"),
    ];
    let original = Lockfile::parse(inputs[0]).unwrap();
    let config = |range: &str, strict: bool| {
        let mut overrides = original.project().unwrap()["overrides"].clone();
        overrides["widget@1.0.0>engine"] = range.into();
        WorkspaceConfig::from_pnpm_version(
            &json!({"autoInstallPeers":true,"dedupePeers":true,"linkWorkspacePackages":false,
                "strictPeerDependencies":strict,"overrides":overrides}),
            &"10.33.2".parse().unwrap(),
        )
        .unwrap()
    };
    let base_config = config("2.0.0", false);
    let matching = config("1.0.0", true);
    let incompatible = config("2.0.0", true);
    each_direction(inputs, |_, [base, ours, theirs], parents| {
        let context = MergeContext {
            configuration: &matching,
            configurations: [&base_config, parents.configuration, parents.configuration],
            ..*parents
        };
        let merged = merge(base, ours, theirs, Some(&context)).unwrap();
        let doc = merged.project().unwrap();
        let importer = &doc["importers"]["apps/new"]["dependencies"]["engine"]["version"];
        assert_eq!(importer, FILE);
        assert_eq!(
            &doc["snapshots"][WIDGET]["dependencies"]["engine"],
            importer
        );

        // Another project supplies registry engine@2. It cannot also be the
        // local engine@1 that this importer and its consumer share.
        let context = MergeContext {
            configuration: &incompatible,
            ..context
        };
        assert!(matches!(merge(base, ours, theirs, Some(&context)),
            Err(LockfileError::ResolutionRequired { path, .. }) if path == ["snapshots", WIDGET, "engine"]));
    });
}

#[test]
fn a_file_elsewhere_in_the_ancestor_does_not_witness_the_consumers_binding() {
    let prior = include_str!("../fixtures/file-provider/existing-registry-observer.yaml");
    let recorded_file = include_str!("../fixtures/file-provider/noimport-base.yaml");
    let final_config = WorkspaceConfig::from_pnpm_version(
        &json!({"autoInstallPeers":true,"dedupePeers":true,"linkWorkspacePackages":false,
            "overrides":{"host@1.0.0>engine":FILE,"host@2.0.0>engine":FILE,"widget@1.0.0>engine":ENGINE}}),
        &"10.33.2".parse().unwrap(),
    ).unwrap();
    // An incomplete ancestor can retain the tarball's metadata after its last
    // installed instance is gone. Only a recorded consumer establishes a binding.
    let metadata_only =
        include_str!("../fixtures/file-provider/new-published-consumer/metadata-only.yaml");
    for ancestor in [prior, metadata_only] {
        let lock = Lockfile::parse(ancestor).unwrap();
        let doc = lock.project().unwrap();
        let mut settings = doc["settings"].clone();
        settings["overrides"] = doc["overrides"].clone();
        settings["linkWorkspacePackages"] = false.into();
        let ancestor_config =
            WorkspaceConfig::from_pnpm_version(&settings, &"10.33.2".parse().unwrap()).unwrap();
        each_direction(
            [ancestor, recorded_file, prior],
            |_, [base, ours, theirs], parents| {
                let context = MergeContext {
                    configuration: &final_config,
                    configurations: [
                        &ancestor_config,
                        parents.configuration,
                        parents.configuration,
                    ],
                    ..*parents
                };
                let merged = merge(base, ours, theirs, Some(&context)).unwrap();
                let records = &merged.project().unwrap()["snapshots"];
                assert_eq!(records[WIDGET]["dependencies"]["engine"], FILE);
                assert_eq!(records["observer@1.0.0"]["dependencies"]["engine"], ENGINE);
                let complete_file_record = Lockfile::parse(recorded_file).unwrap();
                assert_eq!(
                    &records[WIDGET],
                    &complete_file_record.project().unwrap()["snapshots"][WIDGET]
                );
            },
        );
    }
}

#[test]
fn a_clean_git_text_merge_cannot_publish_incompatible_native_peers() {
    // The ancestor already contains widget through apps/older. One branch
    // only adds an importer edge, so git merge-file succeeds without ever
    // comparing the file and registry bindings that the two new roots need.
    let text = Lockfile::parse(include_str!(
        "../fixtures/file-provider/opposed-text-candidate.yaml"
    ))
    .unwrap();
    each_direction(OPPOSED, |_, parents @ [_, ours, theirs], context| {
        assert!(
            !context
                .accepts_candidate(&text, [ours, theirs], |_| Ok(None))
                .unwrap()
        );
        assert!(
            context
                .resolve_candidate(&text, parents, |_| Ok(None))
                .unwrap()
                .is_none()
        );
    });
}

#[test]
fn a_sibling_that_only_sees_engine_through_widget_is_not_an_independent_holder() {
    let inputs = [
        include_str!("../fixtures/file-provider/same-consumer-ancestor.yaml"),
        include_str!("../fixtures/file-provider/same-consumer-ours.yaml"),
        include_str!("../fixtures/file-provider/same-consumer-theirs.yaml"),
    ];
    each_direction(inputs, |_, [base, ours, theirs], context| {
        let merged = merge(base, ours, theirs, Some(context)).unwrap();
        let doc = merged.project().unwrap();
        assert_eq!(doc["snapshots"][WIDGET]["dependencies"]["engine"], ENGINE);
        assert_eq!(
            doc["importers"]["apps/new"]["dependencies"]["engine"]["version"],
            ENGINE
        );
    });
}

#[test]
fn removing_the_only_adopted_consumer_releases_its_provider() {
    let after_removal = Lockfile::parse(BASE).unwrap();
    each_direction([DONOR, DONOR, BASE], |_, parents, context| {
        let merged = context
            .resolve_candidate(&after_removal, parents, |_| Ok(None))
            .unwrap()
            .expect("the native lock records the one-sided removal");
        let doc = merged.project().unwrap();
        assert!(
            doc["importers"]["apps/new"]["dependencies"]
                .get("plugin")
                .is_none()
        );
        assert_eq!(
            doc["importers"]["apps/new"]["dependencies"]["engine"]["version"],
            ENGINE
        );
    });
}

#[test]
fn removing_an_extension_keeps_the_provider_of_the_remaining_transitive_peer() {
    let inputs = [
        include_str!("../fixtures/file-provider/peer-extension/original.yaml"),
        include_str!("../fixtures/file-provider/peer-extension/file-parent.yaml"),
        include_str!("../fixtures/file-provider/peer-extension/registry-parent.yaml"),
    ];
    let extended = WorkspaceConfig::from_pnpm_version(
        &json!({
            "autoInstallPeers": true,
            "dedupePeers": true,
            "linkWorkspacePackages": false,
            "overrides": {"host@1.0.0>engine": FILE},
            "packageExtensions": {"widget@1.0.0": {"peerDependencies": {"engine": "^1.0.0"}}}
        }),
        &"10.33.2".parse().unwrap(),
    )
    .unwrap();
    each_direction(inputs, |_, [base, ours, theirs], final_workspace| {
        let context = MergeContext {
            configurations: [final_workspace.configuration, &extended, &extended],
            ..*final_workspace
        };
        let merged = merge(base, ours, theirs, Some(&context)).unwrap();
        let doc = merged.project().unwrap();
        let widget = &doc["snapshots"][WIDGET]["dependencies"];
        assert!(widget.get("engine").is_none());
        let relay = format!("relay@{}", widget["relay"].as_str().unwrap());
        let importer = &doc["importers"]["apps/new"]["dependencies"]["engine"]["version"];
        assert_eq!(importer, ENGINE);
        assert_eq!(&doc["snapshots"][relay]["dependencies"]["engine"], importer);
    });
}

#[test]
fn a_narrowed_peer_range_keeps_the_native_provider_bindings() {
    let base = include_str!("../fixtures/file-provider/narrowed-peer-base.yaml");
    let narrowed = WorkspaceConfig::from_pnpm_version(
        &json!({
            "autoInstallPeers": true,
            "dedupePeers": true,
            "linkWorkspacePackages": false,
            "overrides": {"host@1.0.0>engine": FILE, "widget@1.0.0>engine": ENGINE}
        }),
        &"10.33.2".parse().unwrap(),
    )
    .unwrap();
    each_direction([base, BASE, DONOR], |_, [base, ours, theirs], parents| {
        let context = MergeContext {
            configuration: &narrowed,
            configurations: [&narrowed, parents.configuration, parents.configuration],
            ..*parents
        };
        let merged = merge(base, ours, theirs, Some(&context)).unwrap();
        let doc = merged.project().unwrap();
        assert_eq!(
            doc["packages"]["widget@1.0.0"]["peerDependencies"]["engine"],
            ENGINE
        );
        let importer = &doc["importers"]["apps/new"]["dependencies"]["engine"]["version"];
        assert_eq!(importer, ENGINE);
        assert_eq!(
            &doc["snapshots"][WIDGET]["dependencies"]["engine"],
            importer
        );
    });
    each_direction(OPPOSED, |_, [base, ours, theirs], parents| {
        let context = MergeContext {
            configuration: &narrowed,
            ..*parents
        };
        // Both native bindings still satisfy 1.0.0, but their callers need different files.
        assert!(matches!(
            merge(base, ours, theirs, Some(&context)),
            Err(LockfileError::ResolutionRequired { path, .. })
                if path == ["snapshots", WIDGET, "engine"]
        ));
    });
}

#[test]
fn a_consumer_selected_from_publication_binds_the_importers_file_provider() {
    use locksmith::{RegistryMetadata, RegistryRequest};

    let empty = Lockfile::parse(include_str!(
        "../fixtures/file-provider/new-published-consumer/empty.yaml"
    ))
    .unwrap();
    let file = Lockfile::parse(include_str!(
        "../fixtures/file-provider/new-published-consumer/file-only.yaml"
    ))
    .unwrap();
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"autoInstallPeers":false,"dedupePeers":true,"linkWorkspacePackages":false,"overrides":{"host@1.0.0>engine":FILE}}),
        &"10.33.2".parse().unwrap(),
    ).unwrap();
    let manifests = BTreeMap::from([
        (".".into(), json!({})),
        ("apps/stable".into(), json!({})),
        (
            "apps/new".into(),
            json!({"dependencies":{"engine":"file:../../assets/engine.tgz","widget":"1.0.0"}}),
        ),
    ]);
    let native = Lockfile::parse(BASE).unwrap();
    let package = &native.project().unwrap()["packages"]["widget@1.0.0"];
    let mut registry = RegistryMetadata::default();
    registry.insert(
        &RegistryRequest::Version { name: "widget".into(), selector: "1.0.0".into() },
        json!({"name":"widget","version":"1.0.0","peerDependencies":package["peerDependencies"],
            "dist":{"integrity":package["resolution"]["integrity"],"tarball":"https://example.org/widget/-/widget-1.0.0.tgz"}}),
        "https://example.org/",
        false,
    ).unwrap();
    let context = MergeContext {
        target: MergeTarget::Ours,
        configuration: &config,
        configurations: [&config; 3],
        manifests: &manifests,
        patches: &BTreeMap::new(),
        registry: Some(&registry),
    };
    let merged = merge(&empty, &file, &file, Some(&context)).unwrap();
    let doc = merged.project().unwrap();
    let roots = &doc["importers"]["apps/new"]["dependencies"];
    let consumer = format!("widget@{}", roots["widget"]["version"].as_str().unwrap());
    assert_eq!(roots["engine"]["version"], FILE);
    assert_eq!(
        doc["snapshots"][consumer]["dependencies"]["engine"],
        roots["engine"]["version"]
    );
}

#[test]
fn a_fold_propagates_the_callers_publication_error() {
    let base = include_str!("../fixtures/file-provider/noimport-base.yaml");
    let donor = include_str!("../fixtures/file-provider/noimport-donor.yaml");
    each_direction([base, base, donor], |prefers_base, parents, context| {
        if prefers_base {
            let (_, _, merge) = context
                .target
                .workspace_for_candidate(
                    context.manifests.get("."),
                    parents.map(locksmith::MergeInput::from),
                    |_| Ok::<_, LockfileError>(((), context.configuration.clone())),
                )
                .unwrap();
            let unavailable = "failed to read the hook-processed publication";
            let errors = merge
                .merge_with_verified_subtrees(
                    context,
                    std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
                    |_| Ok(None),
                    Some(&|_| Err(LockfileError::WorkspaceInput(unavailable.into()))),
                )
                .unwrap_err();
            assert!(
                matches!(errors.as_slice(), [LockfileError::WorkspaceInput(reason)] if reason == unavailable)
            );
        }
    });
}

#[test]
fn only_an_optional_observer_still_present_in_the_merge_can_keep_its_engine() {
    let inputs = [
        include_str!("../fixtures/file-provider/optional-observer-ancestor.yaml"),
        include_str!("../fixtures/file-provider/optional-observer-ours.yaml"),
        include_str!("../fixtures/file-provider/optional-observer-theirs.yaml"),
    ];
    each_direction(inputs, |prefers_file, [base, ours, theirs], context| {
        let result = merge(base, ours, theirs, Some(context));
        if prefers_file {
            // This parent's installed observer still reaches the local engine through relay.
            assert!(matches!(
                result,
                Err(LockfileError::ResolutionRequired { .. })
            ));
        } else {
            let merged = result.unwrap();
            let graph = merged.project().unwrap();
            // This parent installed successfully while the optional relay was unavailable.
            assert!(
                graph["snapshots"]["observer@1.0.0"]["optionalDependencies"]
                    .get("relay")
                    .is_none()
            );
            assert_eq!(graph["snapshots"][WIDGET]["dependencies"]["engine"], ENGINE);
        }
    });
}
