use super::{cfg, lock};
use locksmith::{Lockfile, LockfileError, MergeContext, MergeTarget, Value, merge};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn empty_snapshots_account_for_matching_removal_rules() {
    let mut doc = json!({
        "lockfileVersion":"9.0",
        "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
        "importers":{".":{"dependencies":{"consumer":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "packages":{"consumer@1.0.0":{"resolution":{}}},
        "snapshots":{"consumer@1.0.0":{}}
    });
    let candidate = Lockfile::parse(&doc.to_string()).unwrap();
    let empty = Lockfile::parse("lockfileVersion: '9.0'\nimporters: {.: {}}\n").unwrap();
    let config = cfg(&json!({}));
    for (selector, value, accepted) in [
        ("consumer>leaf", "-", false),
        ("other>leaf", "-", true),
        ("consumer>leaf", "1.0.0", true),
    ] {
        doc["overrides"] = json!({selector:value});
        let source = Lockfile::parse(&doc.to_string()).unwrap();
        let before = cfg(&json!({"overrides":doc["overrides"]}));
        let context = MergeContext {
            target: MergeTarget::Ours,
            manifests: &BTreeMap::from([(
                ".".into(),
                json!({"dependencies":{"consumer":"1.0.0"}}),
            )]),
            configurations: [&before, &before, &config],
            configuration: &config,
            patches: &BTreeMap::new(),
            registry: None,
        };
        assert_eq!(
            context
                .accepts_candidate(&candidate, [&source, &empty], |_| Ok(None))
                .unwrap(),
            accepted,
            "{selector}: {value}"
        );
    }
}

#[test]
fn catalog_overrides_are_written_as_effective_specifiers() {
    let base = lock(1, 1, false);
    let new = lock(2, 1, false);
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"a":"catalog:","b":"*","lib":"1.0.0"}}),
    )]);
    let old = json!({});
    let config = json!({"catalog":{"a":"2.0.0"},"overrides":{"lib>a":"catalog:"}});
    let patches = BTreeMap::new();
    let normalized_old = cfg(&old);
    let normalized_config = cfg(&config);
    let context = MergeContext {
        target: MergeTarget::Theirs,
        manifests: &manifests,
        configurations: [&normalized_old; 3],
        configuration: &normalized_config,
        patches: &patches,
        registry: None,
    };
    let output = merge(&base, &new, &base, Some(&context)).unwrap();
    assert_eq!(output.project().unwrap()["overrides"]["lib>a"], "2.0.0");
}

#[test]
fn missing_catalog_declarations_do_not_resolve_an_unrelated_dependency() {
    let source = Lockfile::parse("lockfileVersion: '9.0'\nimporters: {.: {}}\n").unwrap();
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"foo":"catalog:missing"}}),
    )]);
    let configuration = cfg(&json!({}));
    let error = merge(
        &source,
        &source,
        &source,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&configuration; 3],
            configuration: &configuration,
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap_err();
    assert!(
        matches!(error, LockfileError::ResolutionRequired {path,..} if path==["catalogs","missing","foo"])
    );
}

#[test]
fn changed_qualified_transitive_overrides_require_the_original_declaration() {
    let mut value = lock(1, 1, false).project().unwrap().clone();
    value["packages"]["parent@1.0.0"] = json!({"resolution":{"integrity":"sha512-parent"}});
    value["snapshots"]["parent@1.0.0"] = json!({"dependencies":{"a":"1.0.0"}});
    value["importers"]["."] =
        json!({"dependencies":{"parent":{"specifier":"1.0.0","version":"1.0.0"}}});
    let input = Lockfile::parse(&value.to_string()).unwrap();
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"parent":"1.0.0"}}))]);
    let before = json!({});
    let after = json!({"overrides":{"a@^1":"1.0.0"}});
    let patches = BTreeMap::new();
    let error = merge(
        &input,
        &input,
        &input,
        Some(&MergeContext {
            target: MergeTarget::Theirs,
            manifests: &manifests,
            configurations: [&cfg(&before); 3],
            configuration: &cfg(&after),
            patches: &patches,
            registry: None,
        }),
    )
    .unwrap_err();
    assert!(
        matches!(error,LockfileError::ResolutionRequired {path,..} if path==["snapshots","parent@1.0.0","a"])
    );
}

#[test]
fn a_failed_transitive_choice_keeps_the_target_pin_for_unrelated_dependencies() {
    let make = |version: &str, has_child: bool| {
        let mut doc = json!({
            "lockfileVersion": "9.0",
            "settings": {"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "importers": {".": {"dependencies": {
                "parent": {"specifier":"*","version":version},
                "other": {"specifier":"*","version":version}
            }}},
            "packages": {
                format!("parent@{version}"): {"resolution":{"integrity":"sha512-parent"}},
                format!("other@{version}"): {"resolution":{"integrity":"sha512-other"}}
            },
            "snapshots": {format!("parent@{version}"): {}, format!("other@{version}"): {}}
        });
        if has_child {
            doc["snapshots"][format!("parent@{version}")]["dependencies"] =
                json!({"child":"1.0.0"});
            doc["packages"]["child@1.0.0"] = json!({"resolution":{"integrity":"sha512-child"}});
            doc["snapshots"]["child@1.0.0"] = json!({});
        }
        Lockfile::parse(&doc.to_string()).unwrap()
    };
    let ours = make("1.0.0", true);
    let theirs = make("2.0.0", false);
    let before = cfg(&json!({}));
    let after = cfg(&json!({"overrides":{"child@^1":"1.0.1"}}));
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"parent":"*","other":"*"}}),
    )]);
    let output = merge(
        &ours,
        &ours,
        &theirs,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&before; 3],
            configuration: &after,
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap();
    output
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    let pins = &output.project().unwrap()["importers"]["."]["dependencies"];
    assert_eq!(pins["parent"]["version"], "2.0.0");
    assert_eq!(pins["other"]["version"], "1.0.0");
}

#[test]
fn qualified_override_changes_reuse_a_resolution_proven_in_another_context() {
    let make = |provider, runtime, overrides: Value| {
        let mut data = lock(provider, 1, false).project().unwrap().clone();
        data["overrides"] = overrides;
        data["packages"][format!("runtime@{runtime}.0.0")] =
            json!({"resolution":{"integrity":"sha512-runtime"}});
        data["snapshots"][format!("runtime@{runtime}.0.0")] = json!({});
        data["snapshots"][format!("lib@1.0.0(a@{provider}.0.0)(b@1.0.0)")]["dependencies"]["runtime"] =
            json!(format!("{runtime}.0.0"));
        Lockfile::parse(&data.to_string()).unwrap()
    };
    let before = json!({"overrides":{"runtime":"2.0.0"}});
    let after = json!({"overrides":{"runtime@1":"2.0.0"}});
    let base = make(1, 2, before["overrides"].clone());
    let ours = make(2, 2, after["overrides"].clone());
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"a":"1.0.0","b":"1.0.0","lib":"1.0.0"}}),
    )]);
    let patches = BTreeMap::new();
    let result = merge(
        &base,
        &ours,
        &base,
        Some(&MergeContext {
            target: MergeTarget::Theirs,
            manifests: &manifests,
            configurations: [&cfg(&before), &cfg(&after), &cfg(&before)],
            configuration: &cfg(&after),
            patches: &patches,
            registry: None,
        }),
    )
    .unwrap();
    result
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    assert_eq!(
        result.project().unwrap()["snapshots"]["lib@1.0.0(a@1.0.0)(b@1.0.0)"]["dependencies"]["runtime"],
        "2.0.0"
    );
    assert_eq!(result.project().unwrap()["overrides"], after["overrides"]);

    let upgraded = json!({"overrides":{"runtime@1":"3.0.0"}});
    let upgraded_lock = make(2, 3, upgraded["overrides"].clone());
    let result = merge(
        &base,
        &upgraded_lock,
        &base,
        Some(&MergeContext {
            target: MergeTarget::Theirs,
            manifests: &manifests,
            configurations: [&cfg(&before), &cfg(&upgraded), &cfg(&before)],
            configuration: &cfg(&upgraded),
            patches: &patches,
            registry: None,
        }),
    )
    .unwrap();
    result
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    assert_eq!(
        result.project().unwrap()["snapshots"]["lib@1.0.0(a@1.0.0)(b@1.0.0)"]["dependencies"]["runtime"],
        "3.0.0"
    );

    let mut changed_artifact = ours.project().unwrap().clone();
    changed_artifact["packages"]["lib@1.0.0"]["resolution"]["integrity"] =
        json!("sha512-different-content");
    let changed_artifact = Lockfile::parse(&changed_artifact.to_string()).unwrap();
    assert!(matches!(
        merge(
            &base,
            &changed_artifact,
            &base,
            Some(&MergeContext {
                target: MergeTarget::Theirs,
                manifests: &manifests,
                configurations: [&cfg(&before), &cfg(&after), &cfg(&before)],
                configuration: &cfg(&after),
                patches: &patches,
                registry: None,
            })
        ),
        Err(LockfileError::ResolutionRequired { .. })
    ));
}

#[test]
fn reordered_overrides_select_the_final_resolution_and_survive_rendering() {
    let before = json!({"overrides":{"runtime@^1":"2.0.0","runtime@1":"3.0.0"}});
    let after = json!({"overrides":{"runtime@1":"3.0.0","runtime@^1":"2.0.0"}});
    let make = |rules: &Value, runtime: &str| {
        Lockfile::parse(&json!({
            "lockfileVersion":"9.0",
            "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "overrides": rules["overrides"],
            "importers":{".":{"dependencies":{"lib":{"specifier":"1.0.0","version":"1.0.0"}}}},
            "packages":{
                "lib@1.0.0":{"resolution":{"integrity":"sha512-lib"}},
                format!("runtime@{runtime}"):{"resolution":{"integrity":"sha512-runtime"}}
            },
            "snapshots":{"lib@1.0.0":{"dependencies":{"runtime":runtime}},format!("runtime@{runtime}"):{}}
        }).to_string()).unwrap()
    };
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"lib":"1.0.0"}}))]);
    let patches = BTreeMap::new();
    for previous in ["3.0.0", "2.0.0"] {
        let base = make(&before, previous);
        let ours = make(&after, "2.0.0");
        let result = merge(
            &base,
            &ours,
            &base,
            Some(&MergeContext {
                target: MergeTarget::Theirs,
                manifests: &manifests,
                configurations: [&cfg(&before), &cfg(&after), &cfg(&before)],
                configuration: &cfg(&after),
                patches: &patches,
                registry: None,
            }),
        )
        .unwrap();
        assert_eq!(
            result.project().unwrap()["snapshots"]["lib@1.0.0"]["dependencies"]["runtime"],
            "2.0.0"
        );
        let rendered =
            Lockfile::parse(&result.to_yaml(locksmith::FormatOptions::default()).unwrap()).unwrap();
        assert_eq!(
            cfg(rendered.project().unwrap()).overrides,
            cfg(&after).overrides
        );
    }
}

#[test]
fn reordering_rules_for_unrelated_names_preserves_the_target_resolution() {
    let make = |runtime: &str, overrides: Value| {
        let mut data = lock(1, 1, false).project().unwrap().clone();
        data["overrides"] = overrides;
        data["packages"][format!("runtime@{runtime}")] =
            json!({"resolution":{"integrity":"sha512-runtime"}});
        data["snapshots"][format!("runtime@{runtime}")] = json!({});
        data["snapshots"]["lib@1.0.0(a@1.0.0)(b@1.0.0)"]["dependencies"]["runtime"] =
            json!(runtime);
        Lockfile::parse(&data.to_string()).unwrap()
    };
    let before = json!({"overrides":{"x":"1.0.0","y":"1.0.0","left>runtime":"1.0.0","right>runtime":"2.0.0"}});
    let after = json!({"overrides":{"y":"1.0.0","x":"1.0.0","right>runtime":"2.0.0","left>runtime":"1.0.0"}});
    let base = make("1.0.0", before["overrides"].clone());
    let ours = make("2.0.0", after["overrides"].clone());
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"a":"*","b":"*","lib":"1.0.0"}}),
    )]);
    let patches = BTreeMap::new();
    let result = merge(
        &base,
        &ours,
        &base,
        Some(&MergeContext {
            target: MergeTarget::Theirs,
            manifests: &manifests,
            configurations: [&cfg(&before), &cfg(&after), &cfg(&before)],
            configuration: &cfg(&after),
            patches: &patches,
            registry: None,
        }),
    )
    .unwrap();
    assert_eq!(
        result.project().unwrap()["snapshots"]["lib@1.0.0(a@1.0.0)(b@1.0.0)"]["dependencies"]["runtime"],
        "1.0.0"
    );
    let rendered =
        Lockfile::try_from(result.to_yaml(locksmith::FormatOptions::default()).unwrap()).unwrap();
    assert_eq!(rendered.project(), base.project());
    assert!(
        rendered.project().unwrap()["overrides"]
            .as_object()
            .unwrap()
            .keys()
            .eq(after["overrides"].as_object().unwrap().keys())
    );
}

#[test]
fn only_effective_direct_catalog_references_have_catalog_snapshots() {
    let locks = lock(1, 1, false);
    let config = cfg(&json!({"catalog":{"a":"1.0.0","b":"1.0.0"},"overrides":{"a":"catalog:"}}));
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"a":"catalog:","b":"catalog:"}}),
    )]);
    let graph = merge(
        &locks,
        &locks,
        &locks,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&config; 3],
            configuration: &config,
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap();
    let doc = graph.project().unwrap();
    assert_eq!(
        doc["importers"]["."]["dependencies"]["a"]["specifier"],
        "1.0.0"
    );
    assert_eq!(
        doc["catalogs"],
        json!({"default":{"b":{"specifier":"1.0.0","version":"1.0.0"}}})
    );
}

#[test]
fn override_repair_tries_all_deferred_candidates_when_earlier_fails() {
    // Both ours and theirs provide `child@2.0.0` with a newly required peer (`extra`),
    // where ours binds `shared` to `1.0.0` (which cannot recontextualize to `shared@2.0.0`
    // in parent's scope) while theirs binds `shared` to `2.0.0`.
    let base = Lockfile::parse(
        &json!({
            "lockfileVersion": "9.0",
            "importers": {".": {"dependencies": {
                "parent": {"specifier": "1.0.0", "version": "1.0.0(shared@2.0.0)"},
                "shared": {"specifier": "2.0.0", "version": "2.0.0"}
            }}},
            "packages": {
                "parent@1.0.0": {"resolution": {"integrity": "sha512-parent"}, "peerDependencies": {"shared": "*"}},
                "child@1.0.0": {"resolution": {"integrity": "sha512-child1"}},
                "shared@2.0.0": {"resolution": {"integrity": "sha512-shared2"}}
            },
            "snapshots": {
                "parent@1.0.0(shared@2.0.0)": {"dependencies": {"child": "1.0.0", "shared": "2.0.0"}},
                "child@1.0.0": {},
                "shared@2.0.0": {}
            }
        })
        .to_string(),
    )
    .unwrap();

    let ours = Lockfile::parse(
        &json!({
            "lockfileVersion": "9.0",
            "overrides": {"parent>child": "2.0.0"},
            "importers": {".": {"dependencies": {
                "parent": {"specifier": "1.0.0", "version": "1.0.0(shared@1.0.0)"},
                "shared": {"specifier": "1.0.0", "version": "1.0.0"}
            }}},
            "packages": {
                "parent@1.0.0": {"resolution": {"integrity": "sha512-parent"}, "peerDependencies": {"shared": "*"}},
                "child@2.0.0": {"resolution": {"integrity": "sha512-child2"}, "peerDependencies": {"extra": "*", "shared": "*"}},
                "extra@1.0.0": {"resolution": {"integrity": "sha512-extra1"}},
                "shared@1.0.0": {"resolution": {"integrity": "sha512-shared1"}}
            },
            "snapshots": {
                "parent@1.0.0(shared@1.0.0)": {"dependencies": {"child": "2.0.0(extra@1.0.0)(shared@1.0.0)", "shared": "1.0.0"}},
                "child@2.0.0(extra@1.0.0)(shared@1.0.0)": {"dependencies": {"extra": "1.0.0", "shared": "1.0.0"}},
                "extra@1.0.0": {},
                "shared@1.0.0": {}
            }
        })
        .to_string(),
    )
    .unwrap();

    let theirs = Lockfile::parse(
        &json!({
            "lockfileVersion": "9.0",
            "overrides": {"parent>child": "2.0.0"},
            "importers": {".": {"dependencies": {
                "parent": {"specifier": "1.0.0", "version": "1.0.0(shared@2.0.0)"},
                "shared": {"specifier": "2.0.0", "version": "2.0.0"}
            }}},
            "packages": {
                "parent@1.0.0": {"resolution": {"integrity": "sha512-parent"}, "peerDependencies": {"shared": "*"}},
                "child@2.0.0": {"resolution": {"integrity": "sha512-child2"}, "peerDependencies": {"extra": "*", "shared": "*"}},
                "extra@2.0.0": {"resolution": {"integrity": "sha512-extra2"}},
                "shared@2.0.0": {"resolution": {"integrity": "sha512-shared2"}}
            },
            "snapshots": {
                "parent@1.0.0(shared@2.0.0)": {"dependencies": {"child": "2.0.0(extra@2.0.0)(shared@2.0.0)", "shared": "2.0.0"}},
                "child@2.0.0(extra@2.0.0)(shared@2.0.0)": {"dependencies": {"extra": "2.0.0", "shared": "2.0.0"}},
                "extra@2.0.0": {},
                "shared@2.0.0": {}
            }
        })
        .to_string(),
    )
    .unwrap();

    let before = cfg(&json!({}));
    let after = cfg(&json!({"overrides": {"parent>child": "2.0.0"}}));
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies": {"parent": "1.0.0", "shared": "2.0.0"}}),
    )]);
    let result = merge(
        &base,
        &ours,
        &theirs,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&before, &after, &after],
            configuration: &after,
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap();
    result
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    assert_eq!(
        result.project().unwrap()["snapshots"]["parent@1.0.0(shared@2.0.0)"]["dependencies"]["child"],
        "2.0.0(extra@2.0.0)(shared@2.0.0)"
    );
}

#[test]
fn a_runner_change_reuses_only_overrides_with_the_same_meaning() {
    use locksmith::{RegistryMetadata, RegistryRequest, WorkspaceConfig};
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let mut publications = RegistryMetadata::default();
    publications
        .insert(
            &RegistryRequest::Manifest {
                name: "parent".into(),
                version: "1.0.0".into(),
            },
            json!({"name":"parent","version":"1.0.0","dependencies":{"child":"1.2.0"},
            "dist":{"integrity":integrity,"tarball":"https://example.org/parent.tgz"}}),
            "https://example.org/",
            false,
        )
        .unwrap();
    // Independent workspace dependencies provide both child artifacts. Only
    // the parent declaration or an installation under the final rule can say
    // which of those artifacts belongs on this particular edge.
    let manifest = json!({"dependencies":{"parent":"1.0.0","old-child":"npm:child@1.2.0","new-child":"npm:child@1.5.0"}});
    let manifests = BTreeMap::from([(".".into(), manifest)]);
    let make = |overrides: &Value, child: &str| {
        Lockfile::parse(&json!({
            "lockfileVersion":"9.0","overrides":overrides,
            "importers":{".":{"dependencies":{
                "parent":{"specifier":"1.0.0","version":"1.0.0"},
                "old-child":{"specifier":"npm:child@1.2.0","version":"child@1.2.0"},
                "new-child":{"specifier":"npm:child@1.5.0","version":"child@1.5.0"}
            }}},
            "packages":{"parent@1.0.0":{"resolution":{"integrity":integrity}},
                "child@1.2.0":{"resolution":{"integrity":integrity}},"child@1.5.0":{"resolution":{"integrity":integrity}}},
            "snapshots":{"parent@1.0.0":{"dependencies":{"child":child}},"child@1.2.0":{},"child@1.5.0":{}}
        }).to_string()).unwrap()
    };
    for (range, legacy_pin, native_pin) in [
        ("> =1.0.0", "1.5.0", "1.2.0"),
        ("1.2.0", "1.5.0", "1.5.0"),
        ("2.0.0", "1.2.0", "1.2.0"),
    ] {
        let overrides = json!({format!("parent>child@{range}"):"1.5.0"});
        let config = |runner| {
            WorkspaceConfig::from_pnpm_context(
                &json!({"overrides":overrides,"packageManager":runner}),
                None,
                None,
            )
            .unwrap()
        };
        let legacy = config("pnpm@9.15.9");
        let native = config("pnpm@12.21.0");
        for (source, target, from, to) in [
            (&legacy, &native, legacy_pin, native_pin),
            (&native, &legacy, native_pin, legacy_pin),
        ] {
            let original = make(&overrides, from);
            let installed = make(&overrides, to);
            let merge_with = |third, third_config, registry| {
                merge(
                    &original,
                    &original,
                    third,
                    Some(&MergeContext {
                        target: MergeTarget::Ours,
                        manifests: &manifests,
                        configurations: [source, source, third_config],
                        configuration: target,
                        patches: &BTreeMap::new(),
                        registry,
                    }),
                )
                .map(|lock| {
                    lock.project().unwrap()["snapshots"]["parent@1.0.0"]["dependencies"]["child"]
                        .clone()
                })
            };
            assert_eq!(merge_with(&installed, target, None).unwrap(), to, "{range}");
            assert_eq!(
                merge_with(&original, source, Some(&publications)).unwrap(),
                to,
                "{range}"
            );
            let offline = merge_with(&original, source, None);
            // A canonical exact selector can match a differently spelled
            // authored declaration in one runner but not the other. Every
            // ranged rule therefore needs source declaration or final witness.
            assert!(
                matches!(offline, Err(LockfileError::ResolutionRequired {path,..})
                if path == ["snapshots","parent@1.0.0","child"]),
                "{range}"
            );
        }
    }
}

#[test]
fn runner_evidence_restores_or_drops_an_unresolved_optional_edge() {
    use locksmith::{RegistryMetadata, RegistryRequest, WorkspaceConfig};
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let overrides = json!({"consumer>leaf@^1":"2.0.0"});
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"consumer":"1.0.0"}}))]);
    let mut publications = RegistryMetadata::default();
    let insert = |registry: &mut RegistryMetadata, request, mut manifest: Value| {
        manifest["dist"] =
            json!({"integrity":integrity,"tarball":"https://example.org/package.tgz"});
        registry
            .insert(&request, manifest, "https://example.org/", false)
            .unwrap();
    };
    // This is a valid npm version outside the native resolver's component range.
    // Real pnpm 10 applies the override. pnpm 12 omits the unresolved optional.
    insert(
        &mut publications,
        RegistryRequest::Manifest {
            name: "consumer".into(),
            version: "1.0.0".into(),
        },
        json!({"name":"consumer","version":"1.0.0","optionalDependencies":{"leaf":"1.0.900719925474100"}}),
    );
    let parent_publication = publications.clone();
    insert(
        &mut publications,
        RegistryRequest::Version {
            name: "leaf".into(),
            selector: "2.0.0".into(),
        },
        json!({"name":"leaf","version":"2.0.0"}),
    );
    let make = |version, present, ignored, extra: Option<&str>| {
        let mut overrides = overrides.clone();
        if let Some(selector) = extra {
            overrides[selector] = json!("1.0.0");
        }
        let config = WorkspaceConfig::from_pnpm_context(
            &json!({"packageManager":version,"overrides":overrides,"ignoredOptionalDependencies":if ignored { vec!["leaf"] } else { vec![] }}),
            None,
            None,
        )
        .unwrap();
        let mut doc = json!({"lockfileVersion":"9.0","overrides":overrides,
            "importers":{".":{"dependencies":{"consumer":{"specifier":"1.0.0","version":"1.0.0"}}}},
            "packages":{"consumer@1.0.0":{"resolution":{"integrity":integrity}}},"snapshots":{"consumer@1.0.0":{}}});
        if ignored {
            doc["ignoredOptionalDependencies"] = json!(["leaf"]);
        }
        if present {
            doc["packages"]["leaf@2.0.0"] = json!({"resolution":{"integrity":integrity}});
            doc["snapshots"]["leaf@2.0.0"] = json!({});
            doc["snapshots"]["consumer@1.0.0"] = json!({"optionalDependencies":{"leaf":"2.0.0"}});
        }
        (config, Lockfile::parse(&doc.to_string()).unwrap())
    };
    let merge_with = |original: &(WorkspaceConfig, Lockfile),
                      target: &WorkspaceConfig,
                      third: &(WorkspaceConfig, Lockfile),
                      registry| {
        merge(
            &original.1,
            &original.1,
            &third.1,
            Some(&MergeContext {
                target: MergeTarget::Ours,
                manifests: &manifests,
                configuration: target,
                configurations: [&original.0, &original.0, &third.0],
                patches: &BTreeMap::new(),
                registry,
            }),
        )
        .map(|lock| {
            let consumer = &lock.project().unwrap()["snapshots"]["consumer@1.0.0"];
            assert!(consumer["dependencies"].get("leaf").is_none());
            consumer["optionalDependencies"]["leaf"]
                .as_str()
                .map(str::to_owned)
        })
    };
    let legacy = make("pnpm@10.34.9", true, false, None);
    let native = make("pnpm@12.26.0", false, false, None);
    for (original, target, expected) in
        [(&legacy, &native, None), (&native, &legacy, Some("2.0.0"))]
    {
        let run = |third, registry| merge_with(original, &target.0, third, registry);
        assert!(
            matches!(run(original,None),Err(LockfileError::ResolutionRequired{path,request:Some(request),..})
            if path==["snapshots","consumer@1.0.0","leaf"] && matches!(request.as_ref(),RegistryRequest::Manifest{name,..} if name=="consumer"))
        );
        assert_eq!(run(target, None).unwrap().as_deref(), expected);
        assert_eq!(
            run(original, Some(&publications)).unwrap().as_deref(),
            expected
        );
        if expected.is_some() {
            assert!(
                matches!(run(original,Some(&parent_publication)), Err(LockfileError::ResolutionRequired{request:Some(request),..})
                if matches!(request.as_ref(),RegistryRequest::Version{name,selector} if name=="leaf" && selector=="2.0.0"))
            );
        }
    }

    // pnpm 10 also omits the optional when the replacement is unpublished.
    // Moving that empty snapshot to pnpm 12 must not create an invalid edge.
    // The same published manifest also proves that an unused override has
    // no declaration to restore.
    let unused = Some("consumer>undeclared@^1");
    let unpublished = make("pnpm@10.34.9", false, false, unused);
    let native_unused = make("pnpm@12.26.0", false, false, unused);
    assert_eq!(
        merge_with(
            &unpublished,
            &native_unused.0,
            &unpublished,
            Some(&parent_publication)
        )
        .unwrap(),
        None
    );

    // An explicit workspace exclusion settles the edge without fetching the parent.
    let excluded = make("pnpm@12.26.0", false, true, None);
    let target = make("pnpm@10.34.9", false, true, None);
    assert_eq!(
        merge_with(&excluded, &target.0, &excluded, None).unwrap(),
        None
    );

    // A runner with the same bundled semver grammar can witness the
    // missing edge even if another override differs from the final one.
    let witness = make("pnpm@11.7.0", false, false, Some("unrelated"));
    let target = make("pnpm@11.28.12", false, false, None);
    assert_eq!(
        merge_with(&native, &target.0, &witness, None).unwrap(),
        None
    );

    // A pnpm 10.34.9 witness uses semver 7.7.4, while pnpm 11.28.12
    // uses 7.8.6. An absent declaration might start matching the very
    // same override under the newer grammar. Require the publication.
    let older_grammar = make("pnpm@10.34.9", false, false, Some("unrelated"));
    assert!(matches!(merge_with(&native,&target.0,&older_grammar,None),
            Err(LockfileError::ResolutionRequired{path,request:Some(request),..})
            if path==["snapshots","consumer@1.0.0","leaf"] && matches!(request.as_ref(),RegistryRequest::Manifest{name,..} if name=="consumer")));
    let mut syntax_publications = RegistryMetadata::default();
    insert(
        &mut syntax_publications,
        RegistryRequest::Manifest {
            name: "consumer".into(),
            version: "1.0.0".into(),
        },
        json!({"name":"consumer","version":"1.0.0","optionalDependencies":{"leaf":"^ +build 1.2.3"}}),
    );
    insert(
        &mut syntax_publications,
        RegistryRequest::Version {
            name: "leaf".into(),
            selector: "2.0.0".into(),
        },
        json!({"name":"leaf","version":"2.0.0"}),
    );
    assert_eq!(
        merge_with(
            &older_grammar,
            &target.0,
            &older_grammar,
            Some(&syntax_publications)
        )
        .unwrap()
        .as_deref(),
        Some("2.0.0")
    );
}

#[test]
fn omitted_optional_edges_follow_parent_applicability_and_removal_transitions() {
    use locksmith::{RegistryMetadata, RegistryRequest, WorkspaceConfig};
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"consumer":"1.2.0","existing-leaf":"npm:leaf@1.2.0","replacement":"npm:leaf@2.0.0"}}),
    )]);
    let publish = |optional_dependencies| {
        let mut publications = RegistryMetadata::default();
        publications.insert(&RegistryRequest::Manifest{name:"consumer".into(),version:"1.2.0".into()},json!({"name":"consumer","version":"1.2.0","optionalDependencies":optional_dependencies,"dist":{"integrity":integrity,"tarball":"https://example.org/consumer.tgz"}}),"https://example.org/",false).unwrap();
        publications
    };
    // The first case restores an unresolved optional when the parent selector
    // starts matching; the other two restore a previously removed declaration
    // when either the child or parent selector stops matching.
    for (selector, value, declaration, from, to, expected) in [
        (
            "consumer@> =1.0.0>leaf",
            "2.0.0",
            "1.0.900719925474100",
            "12.21.0",
            "10.34.9",
            "2.0.0",
        ),
        (
            "consumer>leaf@> =1.0.0",
            "-",
            "1.2.0",
            "9.15.9",
            "12.21.0",
            "1.2.0",
        ),
        (
            "consumer@> =1.0.0>leaf",
            "-",
            "1.2.0",
            "10.34.9",
            "12.21.0",
            "1.2.0",
        ),
        (
            "consumer>leaf",
            "npm:leaf@^1.2+build",
            "1.2.0",
            "10.28.2",
            "10.29.1",
            "1.2.0",
        ),
    ] {
        let rules = json!({selector:value});
        let config = |runner: &str| {
            WorkspaceConfig::from_pnpm_version(
                &json!({"overrides":rules}),
                &runner.parse().unwrap(),
            )
            .unwrap()
        };
        let baseline_cfg = config(from);
        let final_cfg = config(to);
        let doc = json!({
            "lockfileVersion":"9.0", "overrides":rules,
            "importers":{".":{"dependencies":{
                "consumer":{"specifier":"1.2.0","version":"1.2.0"},
                "existing-leaf":{"specifier":"npm:leaf@1.2.0","version":"leaf@1.2.0"},
                "replacement":{"specifier":"npm:leaf@2.0.0","version":"leaf@2.0.0"}
            }}},
            "packages":{"consumer@1.2.0":{"resolution":{"integrity":integrity}},"leaf@1.2.0":{"resolution":{"integrity":integrity}},"leaf@2.0.0":{"resolution":{"integrity":integrity}}},
            "snapshots":{"consumer@1.2.0":{},"leaf@1.2.0":{},"leaf@2.0.0":{}}
        });
        let original = Lockfile::parse(&doc.to_string()).unwrap();
        let mut target_doc = doc;
        target_doc["snapshots"]["consumer@1.2.0"]["optionalDependencies"] =
            json!({"leaf":expected});
        let target = Lockfile::parse(&target_doc.to_string()).unwrap();
        let metadata = publish(json!({"leaf":declaration}));
        // Distribution metadata may identify the release without validating
        // its dependency selectors. Refuse malformed evidence explicitly,
        // identifying the edge instead of silently treating it as absent.
        for invalid in [
            json!({"leaf":null}),
            json!({"leaf":1}),
            json!({"leaf":{"range":"1.2.0"}}),
            json!(null),
            json!(["leaf"]),
            json!(false),
            json!("leaf"),
        ] {
            let registry = publish(invalid.clone());
            let error = merge(
                &original,
                &original,
                &original,
                Some(&MergeContext {
                    target: MergeTarget::Ours,
                    manifests: &manifests,
                    configurations: [&baseline_cfg; 3],
                    configuration: &final_cfg,
                    patches: &BTreeMap::new(),
                    registry: Some(&registry),
                }),
            )
            .unwrap_err();
            assert!(
                matches!(error, LockfileError::ResolutionRequired { path, message, request: None, .. }
                    if path == ["snapshots", "consumer@1.2.0", "leaf"]
                        && message == "invalid published dependency declaration"),
                "{selector}, malformed declaration: {invalid}"
            );
        }
        // Even when the override stops removing a published optional,
        // bundled dependencies remain part of the release's tarball.
        if value == "-" {
            for (field, bundle, restored) in [
                ("bundledDependencies", json!(["leaf"]), false),
                ("bundleDependencies", json!(["leaf"]), false),
                ("bundledDependencies", json!(true), false),
                ("bundleDependencies", json!(true), false),
                ("bundledDependencies", json!(["unrelated"]), true),
                ("bundledDependencies", json!(false), true),
            ] {
                let mut registry = RegistryMetadata::default();
                registry.insert(
                    &RegistryRequest::Manifest{name:"consumer".into(),version:"1.2.0".into()},
                    json!({"name":"consumer","version":"1.2.0","optionalDependencies":{"leaf":declaration},field:bundle,"dist":{"integrity":integrity,"tarball":"https://example.org/consumer.tgz"}}),
                    "https://example.org/",false
                ).unwrap();
                let output = merge(
                    &original,
                    &original,
                    &original,
                    Some(&MergeContext {
                        target: MergeTarget::Ours,
                        manifests: &manifests,
                        configurations: [&baseline_cfg; 3],
                        configuration: &final_cfg,
                        patches: &BTreeMap::new(),
                        registry: Some(&registry),
                    }),
                )
                .unwrap();
                assert_eq!(
                    output.project().unwrap()["snapshots"]["consumer@1.2.0"]["optionalDependencies"]["leaf"].as_str(),
                    restored.then_some(expected),
                    "{selector} {field}:{bundle}"
                );
            }
        }
        for (third, third_cfg, registry) in [
            (&original, &baseline_cfg, Some(&metadata)),
            (&target, &final_cfg, None),
        ] {
            let out = merge(
                &original,
                &original,
                third,
                Some(&MergeContext {
                    target: MergeTarget::Ours,
                    manifests: &manifests,
                    configurations: [&baseline_cfg, &baseline_cfg, third_cfg],
                    configuration: &final_cfg,
                    patches: &BTreeMap::new(),
                    registry,
                }),
            )
            .unwrap_or_else(|e| panic!("{selector} {from}->{to}: {e}"));
            let body = &out.project().unwrap()["snapshots"]["consumer@1.2.0"];
            assert_eq!(body["optionalDependencies"]["leaf"], expected, "{selector}");
            assert!(body["dependencies"].get("leaf").is_none());
        }
        let error = merge(
            &original,
            &original,
            &original,
            Some(&MergeContext {
                target: MergeTarget::Ours,
                manifests: &manifests,
                configurations: [&baseline_cfg; 3],
                configuration: &final_cfg,
                patches: &BTreeMap::new(),
                registry: None,
            }),
        )
        .unwrap_err();
        assert!(
            matches!(error, LockfileError::ResolutionRequired{request:Some(req),..} if matches!(req.as_ref(),RegistryRequest::Manifest{name,..} if name=="consumer")),
            "{selector}"
        );
    }
}

#[test]
fn runner_transition_restores_optional_and_peer_roles_from_publication() {
    use locksmith::{RegistryMetadata, RegistryRequest, WorkspaceConfig};
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let rules = json!({"consumer>leaf@> =1.0.0":"-"});
    for (selector, bundled, materialized, optional_peer) in [
        ("1.2.0", false, true, true),
        ("1.2.0", true, false, true),
        ("1.0.900719925474100", false, false, true),
        ("1.2.0", false, true, false),
    ] {
        let mut publication = json!({"name":"consumer","version":"1.0.0",
        "optionalDependencies":{"leaf":selector},
        "peerDependencies":{"leaf":"^0.5"},"peerDependenciesMeta":{"leaf":{"optional":true}},
        "dist":{"integrity":integrity,"tarball":"https://example.org/consumer/-/consumer-1.0.0.tgz"}});
        if bundled {
            publication["bundledDependencies"] = json!(["leaf"]);
        }
        if !optional_peer {
            publication
                .as_object_mut()
                .unwrap()
                .remove("peerDependenciesMeta");
        }
        let mut manifest_registry = RegistryMetadata::default();
        manifest_registry
            .insert(
                &RegistryRequest::Manifest {
                    name: "consumer".into(),
                    version: "1.0.0".into(),
                },
                publication.clone(),
                "https://example.org/",
                false,
            )
            .unwrap();
        let mut registry = manifest_registry.clone();
        registry
            .insert(
                &RegistryRequest::Version {
                    name: "consumer".into(),
                    selector: "1.0.0".into(),
                },
                publication.clone(),
                "https://example.org/",
                false,
            )
            .unwrap();
        let config = |runner: &str| {
            WorkspaceConfig::from_pnpm_version(
                &json!({"overrides":rules}),
                &runner.parse().unwrap(),
            )
            .unwrap()
        };
        let native = config("12.21.0");
        for bound in [false, true] {
            if !bound && !optional_peer {
                continue;
            }
            let mut manifest = json!({"dependencies":{"consumer":"1.0.0","holder":"1.0.0"}});
            let mut doc = json!({
                "lockfileVersion":"9.0",
                "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
                "overrides":rules,
                "importers":{".":{"dependencies":{
                    "consumer":{"specifier":"1.0.0","version":"1.0.0"},
                    "holder":{"specifier":"1.0.0","version":"1.0.0"}
                }}},
                "packages":{"consumer@1.0.0":{"resolution":{"integrity":integrity}},
                    "holder@1.0.0":{"resolution":{"integrity":integrity}},
                    "leaf@1.2.0":{"resolution":{"integrity":integrity}}},
                "snapshots":{"consumer@1.0.0":{"optionalDependencies":{"leaf":"1.2.0"}},
                    "holder@1.0.0":{"dependencies":{"leaf":"1.2.0"}},"leaf@1.2.0":{}}
            });
            if !materialized {
                doc["snapshots"]["consumer@1.0.0"] = json!({});
            }
            if bundled {
                doc["packages"]["consumer@1.0.0"]["bundledDependencies"] = json!(["leaf"]);
            }
            if bound {
                manifest["dependencies"]["leaf"] = "0.5.0".into();
                doc["importers"]["."]["dependencies"]["leaf"] =
                    json!({"specifier":"0.5.0","version":"0.5.0"});
                doc["packages"]["leaf@0.5.0"] = json!({"resolution":{"integrity":integrity}});
                doc["snapshots"]["leaf@0.5.0"] = json!({});
            }
            let manifests = BTreeMap::from([(".".into(), manifest)]);
            let modern = Lockfile::parse(&doc.to_string()).unwrap();
            let mut legacy_doc = doc.clone();
            legacy_doc["packages"]["consumer@1.0.0"]["peerDependencies"] = json!({"leaf":"^0.5"});
            if optional_peer {
                legacy_doc["packages"]["consumer@1.0.0"]["peerDependenciesMeta"] =
                    json!({"leaf":{"optional":true}});
            }
            legacy_doc["snapshots"]
                .as_object_mut()
                .unwrap()
                .remove("consumer@1.0.0");
            let legacy_ref = if bound { "1.0.0(leaf@0.5.0)" } else { "1.0.0" };
            legacy_doc["importers"]["."]["dependencies"]["consumer"]["version"] = legacy_ref.into();
            legacy_doc["snapshots"][format!("consumer@{legacy_ref}")] = if bound {
                let group = if optional_peer {
                    "optionalDependencies"
                } else {
                    "dependencies"
                };
                json!({(group):{"leaf":"0.5.0"}})
            } else {
                json!({})
            };
            let legacy = Lockfile::parse(&legacy_doc.to_string()).unwrap();
            let mut fresh = doc;
            fresh["importers"]["."]["dependencies"]
                .as_object_mut()
                .unwrap()
                .remove("consumer");
            fresh["packages"]
                .as_object_mut()
                .unwrap()
                .remove("consumer@1.0.0");
            fresh["snapshots"]
                .as_object_mut()
                .unwrap()
                .remove("consumer@1.0.0");
            let fresh = Lockfile::parse(&fresh.to_string()).unwrap();
            for runner in ["9.15.9", "10.34.9", "11.28.12"] {
                let old = config(runner);
                for (source, target, from, to) in [
                    (&legacy, &modern, &old, &native),
                    (&modern, &legacy, &native, &old),
                ] {
                    let run = |third, third_cfg, metadata| {
                        merge(
                            source,
                            source,
                            third,
                            Some(&MergeContext {
                                target: MergeTarget::Ours,
                                manifests: &manifests,
                                configurations: [from, from, third_cfg],
                                configuration: to,
                                patches: &BTreeMap::new(),
                                registry: metadata,
                            }),
                        )
                    };
                    assert!(
                        matches!(run(source,from,None),Err(LockfileError::ResolutionRequired {request:Some(request),..})
                    if matches!(request.as_ref(),RegistryRequest::Manifest{name,..} if name=="consumer"))
                    );
                    for output in [
                        run(source, from, Some(&manifest_registry)).unwrap(),
                        run(target, to, None).unwrap(),
                    ] {
                        for field in ["importers", "packages", "snapshots"] {
                            assert_eq!(
                                output.project().unwrap()[field],
                                target.project().unwrap()[field],
                                "{runner}, bound={bound}, {field}"
                            );
                        }
                    }
                }
                // The same release introduced from registry evidence follows the
                // same declaration precedence as a reconstructed locked release.
                for (target, cfg) in [(&modern, &native), (&legacy, &old)] {
                    let expanded = merge(
                        &fresh,
                        &fresh,
                        &fresh,
                        Some(&MergeContext {
                            target: MergeTarget::Ours,
                            manifests: &manifests,
                            configurations: [cfg; 3],
                            configuration: cfg,
                            patches: &BTreeMap::new(),
                            registry: Some(&registry),
                        }),
                    )
                    .unwrap();
                    for field in ["importers", "packages", "snapshots"] {
                        assert_eq!(
                            expanded.project().unwrap()[field],
                            target.project().unwrap()[field],
                            "registry expansion {runner}, bound={bound}, {field}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn removing_optional_exposes_promoted_peer_as_ordinary_dependency() {
    use locksmith::{RegistryMetadata, RegistryRequest, WorkspaceConfig};
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let rules = json!({"consumer>leaf@> =1.0.0":"-","consumer>leaf@^0.5":"npm:replacement@0.5.0"});
    for ignored in [false, true] {
        let config = |runner: &str| {
            WorkspaceConfig::from_pnpm_version(
                &json!({"overrides":rules,"autoInstallPeers":false,
                "ignoredOptionalDependencies":if ignored {vec!["leaf"]} else {vec![]}}),
                &runner.parse().unwrap(),
            )
            .unwrap()
        };
        let modern = config("12.21.0");
        let legacy = config("11.28.12");
        let manifests = BTreeMap::from([(
            ".".into(),
            json!({"dependencies":{
                "consumer":"1.0.0", "holder":"1.0.0","replacement":"0.5.0"
            }}),
        )]);
        let mut registry = RegistryMetadata::default();
        let published = json!({"name":"consumer","version":"1.0.0","optionalDependencies":{"leaf":"1.2.0"},
        "peerDependencies":{"leaf":"^0.5"},
        "dist":{"integrity":integrity,"tarball":"https://example.org/consumer/-/consumer-1.0.0.tgz"}});
        registry
            .insert(
                &RegistryRequest::Manifest {
                    name: "consumer".into(),
                    version: "1.0.0".into(),
                },
                published.clone(),
                "https://example.org/",
                false,
            )
            .unwrap();
        let mut fresh_registry = registry.clone();
        fresh_registry
            .insert(
                &RegistryRequest::Version {
                    name: "consumer".into(),
                    selector: "1.0.0".into(),
                },
                published,
                "https://example.org/",
                false,
            )
            .unwrap();
        for materialized in [false, true] {
            if ignored && materialized {
                continue;
            }
            let mut doc = json!({"lockfileVersion":"9.0",
                "settings":{"autoInstallPeers":false,"excludeLinksFromLockfile":false},
                "overrides":rules,
                "importers":{".":{"dependencies":{
                    "consumer":{"specifier":"1.0.0","version":"1.0.0"},
                    "holder":{"specifier":"1.0.0","version":"1.0.0"},
                    "replacement":{"specifier":"0.5.0","version":"0.5.0"}
                }}},
                "packages":{"consumer@1.0.0":{"resolution":{"integrity":integrity}},
                    "holder@1.0.0":{"resolution":{"integrity":integrity}},
                    "leaf@1.2.0":{"resolution":{"integrity":integrity}},
                    "replacement@0.5.0":{"resolution":{"integrity":integrity}}
                },
                "snapshots":{"consumer@1.0.0":if materialized {json!({"optionalDependencies":{"leaf":"1.2.0"}})} else {json!({})},
                    "holder@1.0.0":{"dependencies":{"leaf":"1.2.0"}},
                    "leaf@1.2.0":{}, "replacement@0.5.0":{}
                }
            });
            if ignored {
                doc["ignoredOptionalDependencies"] = json!(["leaf"]);
                doc["packages"]["consumer@1.0.0"]["peerDependencies"] = json!({"leaf":"^0.5"});
            }
            let source = Lockfile::parse(&doc.to_string()).unwrap();
            let mut target_doc = doc;
            target_doc["snapshots"]["consumer@1.0.0"] =
                json!({"dependencies":{"leaf":"replacement@0.5.0"}});
            target_doc["packages"]["consumer@1.0.0"]["peerDependencies"] = json!({"leaf":"^0.5"});
            let target = Lockfile::parse(&target_doc.to_string()).unwrap();
            let mut fresh_doc = target_doc.clone();
            fresh_doc["importers"]["."]["dependencies"]
                .as_object_mut()
                .unwrap()
                .remove("consumer");
            fresh_doc["packages"]
                .as_object_mut()
                .unwrap()
                .remove("consumer@1.0.0");
            fresh_doc["snapshots"]
                .as_object_mut()
                .unwrap()
                .remove("consumer@1.0.0");
            let fresh = Lockfile::parse(&fresh_doc.to_string()).unwrap();
            let expanded = merge(
                &fresh,
                &fresh,
                &fresh,
                Some(&MergeContext {
                    target: MergeTarget::Ours,
                    manifests: &manifests,
                    configurations: [&legacy; 3],
                    configuration: &legacy,
                    patches: &BTreeMap::new(),
                    registry: Some(&fresh_registry),
                }),
            )
            .unwrap();
            for field in ["importers", "packages", "snapshots"] {
                assert_eq!(
                    expanded.project().unwrap()[field],
                    target.project().unwrap()[field],
                    "fresh expansion {field}"
                );
            }
            let run = |third, third_cfg, registry| {
                merge(
                    &source,
                    &source,
                    third,
                    Some(&MergeContext {
                        target: MergeTarget::Ours,
                        manifests: &manifests,
                        configurations: [&modern, &modern, third_cfg],
                        configuration: &legacy,
                        patches: &BTreeMap::new(),
                        registry,
                    }),
                )
            };
            for output in [
                run(&source, &modern, Some(&registry)).unwrap(),
                run(&target, &legacy, None).unwrap(),
            ] {
                for field in ["importers", "packages", "snapshots"] {
                    assert_eq!(
                        output.project().unwrap()[field],
                        target.project().unwrap()[field],
                        "{materialized} {field}"
                    );
                }
                if ignored {
                    assert_eq!(
                        output.project().unwrap()["ignoredOptionalDependencies"],
                        target.project().unwrap()["ignoredOptionalDependencies"]
                    );
                }
            }
        }
    }
}

#[test]
fn restored_optional_role_uses_same_publication_projection_as_new_release() {
    use locksmith::{RegistryMetadata, RegistryRequest, WorkspaceConfig};
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let rules = json!({"consumer>leaf@> =1.0.0":"-","consumer>leaf@^0.5":"npm:replacement@0.5.0"});
    let config = |runner: &str| {
        WorkspaceConfig::from_pnpm_version(
            &json!({"overrides":rules,"autoInstallPeers":false}),
            &runner.parse().unwrap(),
        )
        .unwrap()
    };
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"consumer":"1.0.0","holder":"1.0.0","replacement":"0.5.0"}}),
    )]);
    for (selector, resolvable) in [("1.2.0", true), ("1.0.900719925474100", false)] {
        let publication = json!({"name":"consumer","version":"1.0.0",
            "optionalDependencies":{"leaf":selector},"peerDependencies":{"leaf":"^0.5"},
            "dist":{"integrity":integrity,"tarball":"https://example.org/consumer/-/consumer-1.0.0.tgz"}});
        let mut registry = RegistryMetadata::default();
        for req in [
            RegistryRequest::Manifest {
                name: "consumer".into(),
                version: "1.0.0".into(),
            },
            RegistryRequest::Version {
                name: "consumer".into(),
                selector: "1.0.0".into(),
            },
        ] {
            registry
                .insert(&req, publication.clone(), "https://example.org/", false)
                .unwrap();
        }
        for (old_runner, retained) in [("11.28.6", false), ("11.28.12", true)] {
            let mut source_doc = json!({"lockfileVersion":"9.0",
                "settings":{"autoInstallPeers":false,"excludeLinksFromLockfile":false},
                "overrides":rules,"importers":{".":{"dependencies":{
                    "consumer":{"specifier":"1.0.0","version":"1.0.0"},
                    "holder":{"specifier":"1.0.0","version":"1.0.0"},
                    "replacement":{"specifier":"0.5.0","version":"0.5.0"}
                }}},
                "packages":{"consumer@1.0.0":{"resolution":{"integrity":integrity}},
                    "holder@1.0.0":{"resolution":{"integrity":integrity}},
                    "leaf@1.2.0":{"resolution":{"integrity":integrity}},
                    "replacement@0.5.0":{"resolution":{"integrity":integrity}}},
                "snapshots":{"consumer@1.0.0":{"dependencies":{"leaf":"replacement@0.5.0"}},
                    "holder@1.0.0":{"dependencies":{"leaf":"1.2.0"}},
                    "leaf@1.2.0":{},"replacement@0.5.0":{}}
            });
            if retained {
                source_doc["packages"]["consumer@1.0.0"]["peerDependencies"] =
                    json!({"leaf":"^0.5"});
            }
            let mut target_doc = source_doc.clone();
            target_doc["packages"]["consumer@1.0.0"]
                .as_object_mut()
                .unwrap()
                .remove("peerDependencies");
            target_doc["snapshots"]["consumer@1.0.0"] = if resolvable {
                json!({"optionalDependencies":{"leaf":"1.2.0"}})
            } else {
                json!({})
            };
            let mut fresh_doc = target_doc.clone();
            fresh_doc["importers"]["."]["dependencies"]
                .as_object_mut()
                .unwrap()
                .remove("consumer");
            fresh_doc["packages"]
                .as_object_mut()
                .unwrap()
                .remove("consumer@1.0.0");
            fresh_doc["snapshots"]
                .as_object_mut()
                .unwrap()
                .remove("consumer@1.0.0");
            let source = Lockfile::parse(&source_doc.to_string()).unwrap();
            let target = Lockfile::parse(&target_doc.to_string()).unwrap();
            let fresh = Lockfile::parse(&fresh_doc.to_string()).unwrap();
            let old = config(old_runner);
            for runner in ["12.18.0", "12.21.0"] {
                let final_cfg = config(runner);
                let run = |base: &Lockfile, third: &Lockfile, configs, metadata| {
                    merge(
                        base,
                        base,
                        third,
                        Some(&MergeContext {
                            target: MergeTarget::Ours,
                            manifests: &manifests,
                            configurations: configs,
                            configuration: &final_cfg,
                            patches: &BTreeMap::new(),
                            registry: metadata,
                        }),
                    )
                };
                for output in [
                    run(&source, &source, [&old; 3], Some(&registry)).unwrap(),
                    run(&source, &target, [&old, &old, &final_cfg], None).unwrap(),
                    run(&fresh, &fresh, [&final_cfg; 3], Some(&registry)).unwrap(),
                ] {
                    for field in ["importers", "packages", "snapshots"] {
                        assert_eq!(
                            output.project().unwrap()[field],
                            target.project().unwrap()[field],
                            "{selector} {old_runner}->{runner} {field}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn fixed_override_omits_an_unresolvable_optional_without_publication() {
    use locksmith::WorkspaceConfig;
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"consumer":"1.2.0","holder":"1.0.0"}}),
    )]);
    for (generic, expected) in [("1.0.900719925474100", None), ("3.0.0", Some("3.0.0"))] {
        let rules = json!({"consumer@> =1.0.0>leaf":"2.0.0","leaf":generic});
        let config = |runner: &str| {
            WorkspaceConfig::from_pnpm_version(
                &json!({"overrides":rules}),
                &runner.parse().unwrap(),
            )
            .unwrap()
        };
        let before = config("11.28.12");
        let after = config("12.21.0");
        let source=Lockfile::parse(&json!({"lockfileVersion":"9.0","overrides":rules,
            "importers":{".":{"dependencies":{"consumer":{"specifier":"1.2.0","version":"1.2.0"},
                "holder":{"specifier":"1.0.0","version":"1.0.0"}}}},
            "packages":{"consumer@1.2.0":{"resolution":{"integrity":"consumer"}},
                "holder@1.0.0":{"resolution":{"integrity":"holder"}},
                "leaf@2.0.0":{"resolution":{"integrity":"2"}},
                "leaf@3.0.0":{"resolution":{"integrity":"3"}}},
            "snapshots":{"consumer@1.2.0":{"optionalDependencies":{"leaf":"2.0.0"}},
                "holder@1.0.0":{"dependencies":{"other":"leaf@3.0.0"}},
                "leaf@2.0.0":{},"leaf@3.0.0":{}}
        }).to_string()).unwrap();
        let result = merge(
            &source,
            &source,
            &source,
            Some(&MergeContext {
                target: MergeTarget::Ours,
                manifests: &manifests,
                configurations: [&before; 3],
                configuration: &after,
                patches: &BTreeMap::new(),
                registry: None,
            }),
        )
        .unwrap();
        assert_eq!(result.project().unwrap()["snapshots"]["consumer@1.2.0"]["optionalDependencies"]["leaf"].as_str(),expected);
    }
}

#[test]
fn removing_a_direct_peer_preserves_the_same_enclosing_binding_for_ordinary_children() {
    use locksmith::{RegistryMetadata, RegistryRequest, WorkspaceConfig};
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let rules = json!({"consumer>leaf@> =1.0.0":"-"});
    let old =
        WorkspaceConfig::from_pnpm_version(&json!({"overrides":rules}), &"9.15.9".parse().unwrap())
            .unwrap();
    let modern = WorkspaceConfig::from_pnpm_version(
        &json!({"overrides":rules}),
        &"12.21.0".parse().unwrap(),
    )
    .unwrap();
    let consumer = "consumer@1.0.0(leaf@0.5.0)";
    let child = "child@1.0.0(leaf@0.5.0)";
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"consumer":"1.0.0","leaf":"0.5.0","holder":"1.0.0"}}),
    )]);
    for (selector, bundled) in [("1.2.0", true), ("1.0.900719925474100", false)] {
        let mut publication = json!({"name":"consumer","version":"1.0.0",
            "dependencies":{"child":"1.0.0"},"optionalDependencies":{"leaf":selector},
            "peerDependencies":{"leaf":"^0.5"},"peerDependenciesMeta":{"leaf":{"optional":true}},
            "dist":{"integrity":integrity,"tarball":"https://example.org/consumer/-/consumer-1.0.0.tgz"}});
        let mut metadata = json!({"resolution":{"integrity":integrity},"peerDependencies":{"leaf":"^0.5"},"peerDependenciesMeta":{"leaf":{"optional":true}}});
        if bundled {
            publication["bundledDependencies"] = json!(["leaf"]);
            metadata["bundledDependencies"] = json!(["leaf"]);
        }
        let mut registry = RegistryMetadata::default();
        registry
            .insert(
                &RegistryRequest::Manifest {
                    name: "consumer".into(),
                    version: "1.0.0".into(),
                },
                publication,
                "https://example.org/",
                false,
            )
            .unwrap();
        let source = json!({
            "lockfileVersion":"9.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},"overrides":rules,
            "importers":{".":{"dependencies":{
                "consumer":{"specifier":"1.0.0","version":"1.0.0(leaf@0.5.0)"},
                "leaf":{"specifier":"0.5.0","version":"0.5.0"},
                "holder":{"specifier":"1.0.0","version":"1.0.0"}
            }}},
            "packages":{"consumer@1.0.0":metadata,
                "child@1.0.0":{"resolution":{"integrity":integrity},"peerDependencies":{"leaf":"^0.5"},"peerDependenciesMeta":{"leaf":{"optional":true}}},
                "holder@1.0.0":{"resolution":{"integrity":integrity}},
                "leaf@0.5.0":{"resolution":{"integrity":integrity}},
                "leaf@1.2.0":{"resolution":{"integrity":integrity}}
            },
            "snapshots":{
                (consumer):{"dependencies":{"child":"1.0.0(leaf@0.5.0)"},"optionalDependencies":{"leaf":"0.5.0"}},
                (child):{"optionalDependencies":{"leaf":"0.5.0"}},
                "holder@1.0.0":{"dependencies":{"leaf":"1.2.0"}},
                "leaf@0.5.0":{},"leaf@1.2.0":{}
            }
        });
        let mut expected = source.clone();
        expected["packages"]["consumer@1.0.0"]
            .as_object_mut()
            .unwrap()
            .remove("peerDependencies");
        expected["packages"]["consumer@1.0.0"]
            .as_object_mut()
            .unwrap()
            .remove("peerDependenciesMeta");
        expected["snapshots"][consumer] = json!({"dependencies":{"child":"1.0.0(leaf@0.5.0)"},"transitivePeerDependencies":["leaf"]});
        let lock = Lockfile::parse(&source.to_string()).unwrap();
        let result = merge(
            &lock,
            &lock,
            &lock,
            Some(&MergeContext {
                target: MergeTarget::Ours,
                manifests: &manifests,
                configurations: [&old; 3],
                configuration: &modern,
                patches: &BTreeMap::new(),
                registry: Some(&registry),
            }),
        )
        .unwrap();
        for section in ["importers", "packages", "snapshots"] {
            assert_eq!(
                result.project().unwrap()[section],
                expected[section],
                "{selector}, {section}"
            );
        }
        result.validate(Default::default()).unwrap();
    }
}

#[test]
fn removing_a_local_provider_without_an_enclosing_binding_requires_evidence() {
    use locksmith::WorkspaceConfig;
    let before = WorkspaceConfig::default();
    let rules = json!({"consumer>leaf":"-"});
    let after = WorkspaceConfig::from_pnpm(&json!({"overrides":rules})).unwrap();
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let source = json!({
        "lockfileVersion":"9.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
        "importers":{".":{"dependencies":{"consumer":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "packages":{
            "consumer@1.0.0":{"resolution":{"integrity":integrity}},
            "child@1.0.0":{"resolution":{"integrity":integrity},"peerDependencies":{"leaf":"^0.5"},"peerDependenciesMeta":{"leaf":{"optional":true}}},
            "leaf@0.5.0":{"resolution":{"integrity":integrity}}
        },
        "snapshots":{
            "consumer@1.0.0":{"dependencies":{"child":"1.0.0(leaf@0.5.0)","leaf":"0.5.0"}},
            "child@1.0.0(leaf@0.5.0)":{"optionalDependencies":{"leaf":"0.5.0"}},
            "leaf@0.5.0":{}
        }
    });
    let lock = Lockfile::parse(&source.to_string()).unwrap();
    lock.validate(Default::default()).unwrap();
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"consumer":"1.0.0"}}))]);
    let result = merge(
        &lock,
        &lock,
        &lock,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&before; 3],
            configuration: &after,
            patches: &BTreeMap::new(),
            registry: None,
        }),
    );
    assert!(
        matches!(&result,Err(LockfileError::ResolutionRequired{path,..})
        if path==&["snapshots","consumer@1.0.0","child"]),
        "{result:?}"
    );
}

#[test]
fn unchanged_promoted_peer_retains_its_compatible_release() {
    use locksmith::{RegistryMetadata, RegistryRequest, WorkspaceConfig};
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let rules = json!({"consumer>leaf@^0.5":"npm:replacement@^0.5"});
    let config = |runner: &str| {
        WorkspaceConfig::from_pnpm_version(
            &json!({"overrides":rules,"autoInstallPeers":false}),
            &runner.parse().unwrap(),
        )
        .unwrap()
    };
    let before = config("11.28.12");
    let after = config("12.15.0");
    let doc = json!({"lockfileVersion":"9.0","settings":{"autoInstallPeers":false,"excludeLinksFromLockfile":false},
        "overrides":rules,
        "importers":{".":{"dependencies":{"consumer":{"specifier":"1.0.0","version":"1.0.0"},
            "replacement":{"specifier":"0.5.1","version":"0.5.1"}}}},
        "packages":{"consumer@1.0.0":{"resolution":{"integrity":integrity},"peerDependencies":{"leaf":"^0.5"}},
            "replacement@0.5.1":{"resolution":{"integrity":integrity}},"replacement@0.5.2":{"resolution":{"integrity":integrity}}},
        "snapshots":{"consumer@1.0.0":{"dependencies":{"leaf":"replacement@0.5.2"}},
            "replacement@0.5.1":{},"replacement@0.5.2":{}}});
    let source = Lockfile::parse(&doc.to_string()).unwrap();
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"consumer":"1.0.0","replacement":"0.5.1"}}),
    )]);
    let validate = |lock: &Lockfile, cfg: &WorkspaceConfig| {
        lock.validate_workspace(
            &manifests,
            &Default::default(),
            cfg,
            &BTreeMap::new(),
            Default::default(),
            |_| Ok(None),
        )
    };
    validate(&source, &before).unwrap();
    let mut registry = RegistryMetadata::default();
    registry.insert(&RegistryRequest::Manifest{name:"consumer".into(), version:"1.0.0".into()},
        json!({"name":"consumer","version":"1.0.0","peerDependencies":{"leaf":"^0.5"},
            "dist":{"integrity":integrity,"tarball":"https://example.org/consumer/-/consumer-1.0.0.tgz"}}),
        "https://example.org/", false).unwrap();
    let merged = merge(
        &source,
        &source,
        &source,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&before; 3],
            configuration: &after,
            patches: &BTreeMap::new(),
            registry: Some(&registry),
        }),
    )
    .unwrap();
    validate(&merged, &after).unwrap();
    // Both releases satisfy the promoted alias, and the earlier 0.5.1
    // candidate is independently retained as a root dependency. Recovery
    // of the consumer's unchanged role must keep its own newer release.
    let merged = merged.project().unwrap();
    for field in ["importers", "packages", "snapshots"] {
        assert_eq!(merged[field], doc[field], "{field}");
    }
}

#[test]
fn promoted_peer_only_role_reconciles_fallback_metadata_in_both_directions() {
    use locksmith::{RegistryMetadata, RegistryRequest, WorkspaceConfig};
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let rules = json!({"consumer>leaf@^0.5":"npm:replacement@0.5.0"});
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"consumer":"1.0.0","replacement":"0.5.0"}}),
    )]);
    let publication = json!({"name":"consumer","version":"1.0.0","peerDependencies":{"leaf":"^0.5"},
        "dist":{"integrity":integrity,"tarball":"https://example.org/consumer/-/consumer-1.0.0.tgz"}});
    let mut registry = RegistryMetadata::default();
    registry
        .insert(
            &RegistryRequest::Manifest {
                name: "consumer".into(),
                version: "1.0.0".into(),
            },
            publication.clone(),
            "https://example.org/",
            false,
        )
        .unwrap();
    registry
        .insert(
            &RegistryRequest::Version {
                name: "consumer".into(),
                selector: "1.0.0".into(),
            },
            publication,
            "https://example.org/",
            false,
        )
        .unwrap();
    let config = |version: &str| {
        WorkspaceConfig::from_pnpm_version(
            &json!({"overrides":rules,"autoInstallPeers":false}),
            &version.parse().unwrap(),
        )
        .unwrap()
    };
    let configs = ["11.28.6", "11.28.12", "12.21.0", "12.15.0"].map(config);
    let base = json!({"lockfileVersion":"9.0","settings":{"autoInstallPeers":false,"excludeLinksFromLockfile":false},
        "overrides":rules,
        "importers":{".":{"dependencies":{"consumer":{"specifier":"1.0.0","version":"1.0.0"},
            "replacement":{"specifier":"0.5.0","version":"0.5.0"}}}},
        "packages":{"consumer@1.0.0":{"resolution":{"integrity":integrity}},"replacement@0.5.0":{"resolution":{"integrity":integrity}}},
        "snapshots":{"consumer@1.0.0":{"dependencies":{"leaf":"replacement@0.5.0"}},"replacement@0.5.0":{}}});
    let docs = [0, 1, 2, 3].map(|policy| {
        let mut doc = base.clone();
        if policy != 0 {
            doc["packages"]["consumer@1.0.0"]["peerDependencies"] = json!({"leaf":"^0.5"});
        }
        if policy == 2 {
            doc["snapshots"]["consumer@1.0.0"] = json!({});
        }
        Lockfile::parse(&doc.to_string()).unwrap()
    });
    let mut fresh = base.clone();
    fresh["packages"]
        .as_object_mut()
        .unwrap()
        .remove("consumer@1.0.0");
    fresh["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("consumer@1.0.0");
    fresh["importers"]["."]["dependencies"]
        .as_object_mut()
        .unwrap()
        .remove("consumer");
    let fresh = Lockfile::parse(&fresh.to_string()).unwrap();
    for (from, to) in [
        (0, 1),
        (1, 0),
        (1, 2),
        (0, 2),
        (2, 0),
        (1, 3),
        (3, 1),
        (3, 2),
        (2, 3),
        (2, 1),
    ] {
        let run = |base: &Lockfile,
                   witness: &Lockfile,
                   from_cfg: &WorkspaceConfig,
                   witness_cfg: &WorkspaceConfig,
                   evidence| {
            merge(
                base,
                base,
                witness,
                Some(&MergeContext {
                    target: MergeTarget::Ours,
                    manifests: &manifests,
                    configurations: [from_cfg, from_cfg, witness_cfg],
                    configuration: &configs[to],
                    patches: &BTreeMap::new(),
                    registry: evidence,
                }),
            )
        };
        for output in [
            run(
                &docs[from],
                &docs[from],
                &configs[from],
                &configs[from],
                Some(&registry),
            )
            .unwrap(),
            run(&docs[from], &docs[to], &configs[from], &configs[to], None).unwrap(),
            run(&fresh, &fresh, &configs[to], &configs[to], Some(&registry)).unwrap(),
        ] {
            for field in ["importers", "packages", "snapshots"] {
                assert_eq!(
                    output.project().unwrap()[field],
                    docs[to].project().unwrap()[field],
                    "{from}->{to} {field}"
                );
            }
        }
    }
}

#[test]
fn tie_break_only_changes_recover_all_omitted_optional_roles() {
    use locksmith::{OverrideTieBreak, RegistryMetadata, RegistryRequest, WorkspaceConfig};
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let key = "consumer@1.0.0";
    let rules = json!({"consumer>leaf@^1":"-","consumer>leaf@1.x":"2.0.0",
        "consumer>branch@^1":"-","consumer>branch@1.x":"3.0.0"});
    let mut before = WorkspaceConfig::from_pnpm_version(
        &json!({"overrides":rules}),
        &"12.21.0".parse().unwrap(),
    )
    .unwrap();
    before.override_tie_break = OverrideTieBreak::First;
    let mut after = before.clone();
    after.override_tie_break = OverrideTieBreak::Last;
    let source = json!({"lockfileVersion":"9.0","overrides":rules,
        "importers":{".":{"dependencies":{"consumer":{"specifier":"1.0.0","version":"1.0.0"},
          "leaf":{"specifier":"2.0.0","version":"2.0.0"},"branch":{"specifier":"3.0.0","version":"3.0.0"}}}},
        "packages":{key:{"resolution":{"integrity":integrity}},"leaf@2.0.0":{"resolution":{"integrity":integrity}},"branch@3.0.0":{"resolution":{"integrity":integrity}}},
        "snapshots":{key:{},"leaf@2.0.0":{},"branch@3.0.0":{}}});
    let mut target = source.clone();
    target["snapshots"][key] = json!({"optionalDependencies":{"leaf":"2.0.0","branch":"3.0.0"}});
    let [source, target] = [source, target].map(|doc| Lockfile::parse(&doc.to_string()).unwrap());
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"consumer":"1.0.0","leaf":"2.0.0","branch":"3.0.0"}}),
    )]);
    let mut registry = RegistryMetadata::default();
    registry.insert(&RegistryRequest::Manifest{name:"consumer".into(),version:"1.0.0".into()},json!({
        "name":"consumer","version":"1.0.0","optionalDependencies":{"leaf":"1.2.0","branch":"1.2.0"},
        "dist":{"integrity":integrity,"tarball":"https://example.org/consumer/-/consumer-1.0.0.tgz"}}),"https://example.org/",false).unwrap();
    let run = |witness: &Lockfile, witness_cfg: &WorkspaceConfig, registry| {
        merge(
            &source,
            &source,
            witness,
            Some(&MergeContext {
                target: MergeTarget::Ours,
                manifests: &manifests,
                configurations: [&before, &before, witness_cfg],
                configuration: &after,
                patches: &BTreeMap::new(),
                registry,
            }),
        )
    };
    assert!(matches!(
        run(&source,&before,None),Err(LockfileError::ResolutionRequired{request:Some(request),..})
        if matches!(request.as_ref(),RegistryRequest::Manifest{name,version} if name=="consumer" && version=="1.0.0")
    ));
    for output in [
        run(&source, &before, Some(&registry)).unwrap(),
        run(&target, &after, None).unwrap(),
    ] {
        for field in ["importers", "packages", "snapshots"] {
            assert_eq!(
                output.project().unwrap()[field],
                target.project().unwrap()[field],
                "{field}"
            );
        }
    }
}

#[test]
fn metadata_only_optional_peer_removal_respects_runner_and_authored_wildcard() {
    use locksmith::{RegistryMetadata, RegistryRequest, WorkspaceConfig};
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"consumer":"1.0.0","leaf":"1.0.0","other":"2.0.0"}}),
    )]);
    let key = "consumer@1.0.0";
    let bound = "consumer@1.0.0(leaf@1.0.0)";
    for authored in [false, true] {
        for rules in [
            json!({"consumer>leaf":"-"}),
            json!({"consumer>leaf@^1":"-"}),
            json!({"consumer>leaf":"^1"}),
        ] {
            let mut publication = json!({"name":"consumer","version":"1.0.0",
            "peerDependenciesMeta":{"leaf":{"optional":true}},
            "dist":{"integrity":integrity,"tarball":"https://example.org/consumer/-/consumer-1.0.0.tgz"}});
            if authored {
                publication["peerDependencies"] = json!({"leaf":"*"});
            }
            let mut registry = RegistryMetadata::default();
            registry
                .insert(
                    &RegistryRequest::Manifest {
                        name: "consumer".into(),
                        version: "1.0.0".into(),
                    },
                    publication.clone(),
                    "https://example.org/",
                    false,
                )
                .unwrap();
            let manifest_registry = registry.clone();
            registry
                .insert(
                    &RegistryRequest::Version {
                        name: "consumer".into(),
                        selector: "1.0.0".into(),
                    },
                    publication,
                    "https://example.org/",
                    false,
                )
                .unwrap();
            let config = |runner: &str, rules: &Value| {
                WorkspaceConfig::from_pnpm_version(
                    &json!({"overrides":rules,"autoInstallPeers":false}),
                    &runner.parse().unwrap(),
                )
                .unwrap()
            };
            let make = |runner: &str, rules: &Value, range: Option<&str>| {
                let mut raw = json!({"lockfileVersion":"9.0","settings":{"autoInstallPeers":false,"excludeLinksFromLockfile":false},
                "overrides":rules,
                "importers":{".":{"dependencies":{"consumer":{"specifier":"1.0.0","version":"1.0.0"},
                    "leaf":{"specifier":"1.0.0","version":"1.0.0"},"other":{"specifier":"2.0.0","version":"2.0.0"}}}},
                "packages":{key:{"resolution":{"integrity":integrity}},
                    "leaf@1.0.0":{"resolution":{"integrity":integrity}},
                    "other@2.0.0":{"resolution":{"integrity":integrity}}},
                "snapshots":{key:{},"leaf@1.0.0":{},"other@2.0.0":{}}});
                if let Some(range) = range {
                    raw["packages"][key]["peerDependencies"] = json!({"leaf":range});
                    raw["packages"][key]["peerDependenciesMeta"] =
                        json!({"leaf":{"optional":true}});
                    if range == "*" || range == "^1" {
                        raw["snapshots"].as_object_mut().unwrap().remove(key);
                        raw["snapshots"][bound] = json!({"optionalDependencies":{"leaf":"1.0.0"}});
                        raw["importers"]["."]["dependencies"]["consumer"]["version"] =
                            "1.0.0(leaf@1.0.0)".into();
                    }
                }
                (
                    config(runner, rules),
                    Lockfile::parse(&raw.to_string()).unwrap(),
                )
            };
            let old_rules = json!({});
            let remove = rules.as_object().unwrap().values().next().unwrap() == "-";
            let expected = |runner: &str| {
                if remove
                    && (authored
                        || runner == "11.28.6"
                        || runner == "12.11.0"
                        || runner == "12.21.0")
                {
                    None
                } else if authored && !remove {
                    Some("^1")
                } else {
                    Some("*")
                }
            };
            for runner in ["10.34.9", "11.28.6", "12.11.0", "12.21.0"] {
                let (before, source) = make(runner, &old_rules, Some("*"));
                let (after, target) = make(runner, &rules, expected(runner));
                let run = |source: &Lockfile, from: &WorkspaceConfig, registry| {
                    merge(
                        source,
                        source,
                        source,
                        Some(&MergeContext {
                            target: MergeTarget::Ours,
                            manifests: &manifests,
                            configurations: [from; 3],
                            configuration: &after,
                            patches: &BTreeMap::new(),
                            registry,
                        }),
                    )
                };
                let repaired = run(&source, &before, Some(&manifest_registry)).unwrap();
                if rules["consumer>leaf"] == "-" {
                    if matches!(runner, "11.28.6" | "12.11.0" | "12.21.0") {
                        let offline = run(&source, &before, None).unwrap();
                        assert_eq!(offline.project().unwrap(), repaired.project().unwrap());
                    } else {
                        assert!(matches!(run(&source, &before, None),
                            Err(LockfileError::ResolutionRequired { request: Some(request), .. })
                                if matches!(request.as_ref(),RegistryRequest::Manifest {name,version} if name=="consumer" && version=="1.0.0")
                        ));
                    }
                }
                for field in ["importers", "packages", "snapshots"] {
                    assert_eq!(
                        repaired.project().unwrap()[field],
                        target.project().unwrap()[field],
                        "{runner}, authored={authored}, {rules} {field}"
                    );
                }
                let mut fresh = source.project().unwrap().clone();
                fresh["importers"]["."]["dependencies"]
                    .as_object_mut()
                    .unwrap()
                    .remove("consumer");
                fresh["packages"].as_object_mut().unwrap().remove(key);
                fresh["snapshots"].as_object_mut().unwrap().remove(bound);
                let fresh = Lockfile::parse(&fresh.to_string()).unwrap();
                let expanded = run(&fresh, &after, Some(&registry)).unwrap();
                for field in ["importers", "packages", "snapshots"] {
                    assert_eq!(
                        expanded.project().unwrap()[field],
                        target.project().unwrap()[field],
                        "{runner}, expanded {authored}, {rules} {field}"
                    );
                }
            }
            // Same rule map, different runner: the metadata-only removal
            // policy is itself a semantic change, not just a selector change.
            for (from, to) in [
                ("10.34.9", "11.28.6"),
                ("11.28.6", "10.34.9"),
                ("12.10.0", "12.11.0"),
                ("12.11.0", "12.10.0"),
            ] {
                let (before, source) = make(from, &rules, expected(from));
                let (after, target) = make(to, &rules, expected(to));
                // A selected publication can coexist with the original
                // manifest evidence. Its provisional plain snapshot is not
                // a native witness of locally supplied peer roles.
                for (evidence, publications) in [
                    ("manifest", &manifest_registry),
                    ("selected release and manifest", &registry),
                ] {
                    let repaired = merge(
                        &source,
                        &source,
                        &source,
                        Some(&MergeContext {
                            target: MergeTarget::Ours,
                            manifests: &manifests,
                            configurations: [&before; 3],
                            configuration: &after,
                            patches: &BTreeMap::new(),
                            registry: Some(publications),
                        }),
                    )
                    .unwrap();
                    for field in ["importers", "packages", "snapshots"] {
                        assert_eq!(
                            repaired.project().unwrap()[field],
                            target.project().unwrap()[field],
                            "{from}->{to}, authored={authored}, {rules} {evidence} {field}: {}",
                            repaired.project().unwrap()
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn unchanged_promoted_alias_survives_removal_policy_boundary() {
    use locksmith::{RegistryMetadata, RegistryRequest, WorkspaceConfig};
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let key = "consumer@1.0.0";
    let rules = json!({"consumer>leaf@1.2.0":"-","consumer>leaf@^0.5":"npm:replacement@0.5.0"});
    let settings = json!({"overrides":rules,"autoInstallPeers":false});
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"consumer":"1.0.0","replacement":"0.5.0"}}),
    )]);
    let data = json!({"lockfileVersion":"9.0","settings":{"autoInstallPeers":false,"excludeLinksFromLockfile":false},
        "overrides":rules,
        "importers":{".":{"dependencies":{"consumer":{"specifier":"1.0.0","version":"1.0.0"},
            "replacement":{"specifier":"0.5.0","version":"0.5.0"}}}},
        "packages":{key:{"resolution":{"integrity":integrity}},
            "replacement@0.5.0":{"resolution":{"integrity":integrity}}},
        "snapshots":{key:{"dependencies":{"leaf":"replacement@0.5.0"}},"replacement@0.5.0":{}}});
    let lock = Lockfile::parse(&data.to_string()).unwrap();
    let raw = json!({"name":"consumer","version":"1.0.0","optionalDependencies":{"leaf":"1.2.0"},
        "peerDependencies":{"leaf":"^0.5"},
        "dist":{"integrity":integrity,"tarball":"https://example.org/consumer/-/consumer-1.0.0.tgz"}});
    let mut registry = RegistryMetadata::default();
    registry
        .insert(
            &RegistryRequest::Manifest {
                name: "consumer".into(),
                version: "1.0.0".into(),
            },
            raw.clone(),
            "https://example.org/",
            false,
        )
        .unwrap();
    let mut expansion = registry.clone();
    expansion
        .insert(
            &RegistryRequest::Version {
                name: "consumer".into(),
                selector: "1.0.0".into(),
            },
            raw,
            "https://example.org/",
            false,
        )
        .unwrap();
    let [old, new] = ["10.34.9", "11.28.6"].map(|runner| {
        WorkspaceConfig::from_pnpm_version(&settings, &runner.parse().unwrap()).unwrap()
    });
    let mut fresh = data.clone();
    fresh["packages"].as_object_mut().unwrap().remove(key);
    fresh["snapshots"].as_object_mut().unwrap().remove(key);
    fresh["importers"]["."]["dependencies"]
        .as_object_mut()
        .unwrap()
        .remove("consumer");
    let fresh = Lockfile::parse(&fresh.to_string()).unwrap();
    for (before, after) in [(&old, &new), (&new, &old)] {
        let run = |source: &Lockfile, from: &WorkspaceConfig, evidence| {
            merge(
                source,
                source,
                source,
                Some(&MergeContext {
                    target: MergeTarget::Ours,
                    manifests: &manifests,
                    configurations: [from; 3],
                    configuration: after,
                    patches: &BTreeMap::new(),
                    registry: evidence,
                }),
            )
        };
        assert!(
            matches!(run(&lock,before,None),Err(LockfileError::ResolutionRequired{request:Some(request),..})
            if matches!(request.as_ref(),RegistryRequest::Manifest{name,version} if name=="consumer" && version=="1.0.0"))
        );
        for output in [
            run(&lock, before, Some(&registry)).unwrap(),
            run(&fresh, after, Some(&expansion)).unwrap(),
        ] {
            for field in ["importers", "packages", "snapshots"] {
                assert_eq!(output.project().unwrap()[field], data[field], "{field}");
            }
        }
    }
}

#[test]
fn unchanged_authored_optional_retains_its_compatible_pin_despite_competing_candidates() {
    use locksmith::{RegistryMetadata, RegistryRequest, WorkspaceConfig};
    let key = "consumer@1.0.0";
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    // The first case is the ordinary late-native migration. The second
    // changes optional precedence while neither authored range matches the
    // peer override, forcing role proof for the unchanged optional edge.
    for (selector, runners) in [
        ("consumer>leaf@^0.5", ["11.28.12", "12.21.0"]),
        ("consumer>leaf@^2", ["11.28.12", "12.15.0"]),
    ] {
        let rules = json!({selector:"npm:replacement@0.5.0"});
        let settings = json!({"overrides":rules,"autoInstallPeers":false});
        let manifests = BTreeMap::from([(
            ".".into(),
            json!({"dependencies":{
                "consumer":"1.0.0","older":"npm:leaf@1.0.0"
            }}),
        )]);
        // Both versions satisfy the parent's authored range. The older release
        // precedes the installed 1.2.0 in the source candidate index, so a
        // gratuitous reconstruction changes the lockfile.
        let document = json!({"lockfileVersion":"9.0",
        "settings":{"autoInstallPeers":false,"excludeLinksFromLockfile":false},"overrides":rules,
        "importers":{".":{"dependencies":{
            "consumer":{"specifier":"1.0.0","version":"1.0.0"},
            "older":{"specifier":"npm:leaf@1.0.0","version":"leaf@1.0.0"}
        }}},
        "packages":{key:{"resolution":{"integrity":integrity}},
            "leaf@1.0.0":{"resolution":{"integrity":integrity}},
            "leaf@1.2.0":{"resolution":{"integrity":integrity}}},
        "snapshots":{"leaf@1.0.0":{},key:{"optionalDependencies":{"leaf":"1.2.0"}},"leaf@1.2.0":{}}});
        let lock = Lockfile::parse(&document.to_string()).unwrap();
        let mut registry = RegistryMetadata::default();
        registry.insert(&RegistryRequest::Manifest{name:"consumer".into(),version:"1.0.0".into()},json!({
        "name":"consumer","version":"1.0.0","optionalDependencies":{"leaf":"^1"},"peerDependencies":{"leaf":"^0.5"},
        "dist":{"integrity":integrity,"tarball":"https://example.org/consumer/-/consumer-1.0.0.tgz"}
    }),"https://example.org/",false).unwrap();
        let [npm, native] = runners.map(|runner| {
            WorkspaceConfig::from_pnpm_version(&settings, &runner.parse().unwrap()).unwrap()
        });
        for (from, to) in [(&npm, &native), (&native, &npm)] {
            let output = merge(
                &lock,
                &lock,
                &lock,
                Some(&MergeContext {
                    target: MergeTarget::Ours,
                    manifests: &manifests,
                    configurations: [from; 3],
                    configuration: to,
                    patches: &BTreeMap::new(),
                    registry: Some(&registry),
                }),
            )
            .unwrap();
            for field in ["importers", "packages", "snapshots"] {
                assert_eq!(output.project().unwrap()[field], document[field], "{field}");
            }
        }
    }
}

#[test]
fn optional_url_override_reuses_the_locked_tarball_under_another_alias() {
    use locksmith::{RegistryMetadata, RegistryRequest, WorkspaceConfig};
    let host = "host@6.0.0";
    let url = "https://registry.example/assets/real@1.0.0.tgz";
    let other = "https://registry.example/assets/other@1.0.0.tgz";
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let configuration = |rule: &str, value: &str| {
        WorkspaceConfig::from_pnpm_version(
            &json!({"overrides":{rule:value}}),
            &"12.29.0".parse().unwrap(),
        )
        .unwrap()
    };

    let query = "https://registry.example/assets/real@1.0.0.tgz?build=";
    let number = format!("{query}(1)");
    let another = format!("{query}(2)");
    let literal = format!("{query}(peer@1)");
    let escaped = format!("{query}%28peer@1%29");
    let mut registry = RegistryMetadata::default();
    registry.insert(
        &RegistryRequest::Manifest { name: "host".into(), version: "6.0.0".into() },
        json!({"name":"host","version":"6.0.0","optionalDependencies":{"leaf":"3.0.0"},
            "dist":{"integrity":integrity,"tarball":"https://registry.example/host/-/host-6.0.0.tgz"}}),
        "https://registry.example/", false,
    ).unwrap();
    for (desired, locator, tarball, available, bound_peer, expected) in [
        (url, url, url, true, false, true),
        (url, other, url, true, false, false),
        (url, url, "file:real.tgz", true, false, false),
        (url, url, url, false, false, false),
        (&number, &number, &number, true, false, true),
        (&number, &another, &number, true, false, false),
        (&literal, &literal, &literal, true, false, true),
        (&literal, &literal, &literal, true, true, false),
        (&escaped, &escaped, &escaped, true, true, true),
    ] {
        for (rule, previous) in [("host>leaf:optional", "-"), ("host>leaf", "3.0.0")] {
            let old = configuration(rule, previous);
            let final_config = configuration(rule, desired);
            let package_locator = if locator == number || locator == another || locator == literal {
                query
            } else {
                locator
            };
            let package = format!("real-package@{package_locator}");
            let mut key = format!("real-package@{locator}");
            if bound_peer {
                key.push_str("(pnpm@12.29.0)");
            }
            let mut document = json!({"lockfileVersion":"9.0",
            "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "overrides":{rule:previous},
            "importers":{".":{"dependencies":{"host":{"specifier":"6.0.0","version":"6.0.0"}}}},
            "packages":{host:{"resolution":{"integrity":integrity}}, &package:{
                "version":"1.0.0","resolution":{"integrity":integrity,"tarball":tarball}}},
            "snapshots":{host:{}}});
            let mut manifest = json!({"dependencies":{"host":"6.0.0"}});
            if previous == "3.0.0" {
                document["packages"]["leaf@3.0.0"] = json!({"resolution":{"integrity":integrity}});
                document["snapshots"]["leaf@3.0.0"] = json!({});
                document["snapshots"][host]["optionalDependencies"] = json!({"leaf":"3.0.0"});
            }
            if available {
                document["snapshots"][&key] = json!({});
                manifest["dependencies"]["available"] = json!(locator);
                document["importers"]["."]["dependencies"]["available"] =
                    json!({"specifier":locator,"version":key});
            }
            if bound_peer {
                manifest["dependencies"]["pnpm"] = json!("12.29.0");
                document["importers"]["."]["dependencies"]["pnpm"] =
                    json!({"specifier":"12.29.0","version":"12.29.0"});
                document["packages"]["pnpm@12.29.0"] =
                    json!({"resolution":{"integrity":integrity}});
                document["snapshots"]["pnpm@12.29.0"] = json!({});
                document["packages"][&package]["peerDependencies"] = json!({"pnpm":"12.*"});
                document["snapshots"][&key]["dependencies"] = json!({"pnpm":"12.29.0"});
            }
            let lock = Lockfile::parse(&document.to_string()).unwrap();
            let manifests = BTreeMap::from([(".".into(), manifest)]);
            let result = merge(
                &lock,
                &lock,
                &lock,
                Some(&MergeContext {
                    target: MergeTarget::Ours,
                    manifests: &manifests,
                    configurations: [&old; 3],
                    configuration: &final_config,
                    patches: &BTreeMap::new(),
                    registry: Some(&registry),
                }),
            );
            if expected {
                let output = result.unwrap();
                let snapshots = &output.project().unwrap()["snapshots"];
                let host = if bound_peer {
                    "host@6.0.0(pnpm@12.29.0)"
                } else {
                    host
                };
                assert_eq!(snapshots[host]["optionalDependencies"]["leaf"], key);
                assert_eq!(
                    snapshots
                        .as_object()
                        .unwrap()
                        .keys()
                        .filter(|k| k.starts_with("real-package@"))
                        .count(),
                    1
                );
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
fn ancestral_artifact_witness_keeps_its_own_package_and_exact_snapshot() {
    use locksmith::WorkspaceConfig;
    let host = "host@6.0.0";
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    for (selector, actual) in [
        ("file:vendor/real@1.tgz", "real-package"),
        ("file:vendor/real@1.tgz", "leaf"),
        ("https://registry.example/assets/real@1.tgz", "@scope/real"),
        ("https://registry.example/assets/real@1.tgz", "leaf"),
        (
            "https://registry.example/assets/real@1.tgz?build=(1)",
            "real-package",
        ),
    ] {
        let key = format!("{actual}@{selector}");
        // The native packages key drops a literal final group. The snapshot keeps it.
        let package_locator = selector.strip_suffix("(1)").unwrap_or(selector);
        let package = format!("{actual}@{package_locator}");
        let other_package = format!("another@{package_locator}");
        let reference = if actual == "leaf" { selector } else { &key };
        let other = format!("another@{selector}");
        let rules = |selector| json!({"host>leaf:optional":selector});
        let mut final_rules = rules(selector);
        final_rules["unused>child:prod"] = json!("1.0.0");
        let config = |rules| {
            WorkspaceConfig::from_pnpm_version(
                &json!({"overrides":rules}),
                &"12.29.0".parse().unwrap(),
            )
            .unwrap()
        };
        let old = config(rules("-"));
        let witnessed_rules = config(rules(selector));
        let final_config = config(final_rules);
        let manifest = json!({"dependencies":{"host":"6.0.0","available":selector}});
        let manifests = BTreeMap::from([(".".into(), manifest)]);
        let resolution =
            json!({"version":"1.0.0","resolution":{"integrity":integrity,"tarball":selector}});
        let data = json!({"lockfileVersion":"9.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "overrides":rules("-"),"importers":{".":{"dependencies":{
                "host":{"specifier":"6.0.0","version":"6.0.0"},
                "available":{"specifier":selector, "version":&key}}}},
            "packages":{host:{"resolution":{"integrity":integrity}}, &package:resolution, &other_package:resolution},
            "snapshots":{host:{}, &key:{}, &other:{}}});
        let branches = Lockfile::parse(&data.to_string()).unwrap();
        for available in [true, false] {
            let mut ancestor = data.clone();
            ancestor["overrides"] = rules(selector);
            ancestor["snapshots"][host] = json!({"optionalDependencies":{"leaf":reference}});
            if !available {
                ancestor["snapshots"].as_object_mut().unwrap().remove(&key);
            }
            let base = Lockfile::parse(&ancestor.to_string()).unwrap();
            let result = merge(
                &base,
                &branches,
                &branches,
                Some(&MergeContext {
                    target: MergeTarget::Ours,
                    manifests: &manifests,
                    configurations: [&witnessed_rules, &old, &old],
                    configuration: &final_config,
                    patches: &BTreeMap::new(),
                    registry: None,
                }),
            );
            if available {
                assert_eq!(
                    result.unwrap().project().unwrap()["snapshots"][host]["optionalDependencies"]["leaf"],
                    reference
                );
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
fn final_link_witness_preserves_parentheses_in_the_directory_name() {
    use locksmith::WorkspaceConfig;
    let host = "host@6.0.0";
    for target in ["link:vendor/real(1)", "link:vendor/real(peer@1)"] {
        let rules = |value| json!({"host>leaf:optional":value});
        let mut final_rules = rules(target);
        final_rules["unused>child:prod"] = json!("1.0.0");
        let config = |overrides| {
            WorkspaceConfig::from_pnpm_version(
                &json!({"overrides":overrides}),
                &"12.29.0".parse().unwrap(),
            )
            .unwrap()
        };
        let old = config(rules("-"));
        let witness = config(rules(target));
        let final_config = config(final_rules);
        let manifests = BTreeMap::from([(
            ".".into(),
            json!({"dependencies":{"host":"6.0.0","available":target}}),
        )]);
        let mut doc = json!({"lockfileVersion":"9.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "overrides":rules("-"),"importers":{".":{"dependencies":{
                "host":{"specifier":"6.0.0","version":"6.0.0"},"available":{"specifier":target,"version":target}}}},
            "packages":{host:{"resolution":{"integrity":"sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU="}}},
            "snapshots":{host:{}}});
        let branches = Lockfile::parse(&doc.to_string()).unwrap();
        doc["overrides"] = rules(target);
        doc["snapshots"][host] = json!({"optionalDependencies":{"leaf":target}});
        let base = Lockfile::parse(&doc.to_string()).unwrap();
        let merged = merge(
            &base,
            &branches,
            &branches,
            Some(&MergeContext {
                target: MergeTarget::Ours,
                manifests: &manifests,
                configurations: [&witness, &old, &old],
                configuration: &final_config,
                patches: &BTreeMap::new(),
                registry: None,
            }),
        )
        .unwrap();
        assert_eq!(
            merged.project().unwrap()["snapshots"][host]["optionalDependencies"]["leaf"],
            target
        );
    }
}

#[test]
fn ordinary_link_replacements_keep_the_exact_directory_and_require_a_selected_target() {
    use locksmith::WorkspaceConfig;
    let host = "host@6.0.0";
    let with_donors = |from: &str, final_rules: Value, donors: [Option<&str>; 2]| {
        let original = json!({"host>leaf":from});
        let settings = |rules| {
            WorkspaceConfig::from_pnpm_version(
                &json!({"overrides":rules}),
                &"12.29.0".parse().unwrap(),
            )
            .unwrap()
        };
        let lock = |rules: &Value, pin: &str| {
            Lockfile::parse(&json!({
            "lockfileVersion":"9.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "overrides":rules, "importers":{".":{"dependencies":{"host":{"specifier":"6.0.0","version":"6.0.0"}}}},
            "packages":{host:{"resolution":{"integrity":"sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU="}}, "leaf@3.0.0":{"resolution":{}}},
            "snapshots":{host:{"optionalDependencies":{"leaf":pin}}, "leaf@3.0.0":{}}
        }).to_string()).unwrap()
        };
        let old = settings(original.clone());
        let start = lock(&original, from);
        let [(base, base_rules), (other, other_rules)] = donors.map(|donor| {
            let rules = if donor.is_some() {
                &final_rules
            } else {
                &original
            };
            (lock(rules, donor.unwrap_or(from)), settings(rules.clone()))
        });
        let mut combined = final_rules;
        combined["unused>child:prod"] = json!("1.0.0");
        let config = settings(combined);
        let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"host":"6.0.0"}}))]);
        merge(
            &base,
            &start,
            &other,
            Some(&MergeContext {
                target: MergeTarget::Ours,
                manifests: &manifests,
                configurations: [&base_rules, &old, &other_rules],
                configuration: &config,
                patches: &BTreeMap::new(),
                registry: None,
            }),
        )
        .map(|merged| {
            merged.project().unwrap()["snapshots"][host]["optionalDependencies"]["leaf"].clone()
        })
    };
    let merge_link = |from, rules, donor| with_donors(from, rules, [donor, None]);
    let plain = "link:vendor/real";
    for literal in [
        "link:vendor/real(1)",
        "link:vendor/real(peer@1)",
        "link:vendor/real@next",
    ] {
        for (from, to) in [
            (literal, plain),
            (plain, literal),
            (literal, literal),
            ("3.0.0", literal),
        ] {
            for donor in [None, Some(to), Some(from), Some("link:vendor/unrelated")] {
                assert_eq!(
                    merge_link(from, json!({"host>leaf":to}), donor).unwrap(),
                    to
                );
            }
        }
        let conditional = json!({"host>leaf@3.0.0":literal});
        assert_eq!(
            merge_link(plain, conditional.clone(), Some(literal)).unwrap(),
            literal
        );
        let unrelated = Some("link:vendor/unrelated");
        for donors in [[Some(literal), unrelated], [unrelated, Some(literal)]] {
            assert_eq!(
                with_donors(plain, conditional.clone(), donors).unwrap(),
                literal
            );
        }
        assert!(matches!(
            with_donors(plain, conditional.clone(), [unrelated, Some(plain)]),
            Err(LockfileError::ResolutionRequired { .. })
        ));
        for (rules, donor) in [
            (conditional.clone(), None),
            (conditional, Some("link:vendor/unrelated")),
            (
                json!({"host>leaf@2.0.0":plain,"host>leaf@3.0.0":literal}),
                Some(literal),
            ),
        ] {
            assert!(matches!(
                merge_link(plain, rules, donor),
                Err(LockfileError::ResolutionRequired { .. })
            ));
        }
    }
}

#[test]
fn published_ordinary_role_can_select_a_group_qualified_link_or_tag() {
    use locksmith::{RegistryMetadata, RegistryRequest, WorkspaceConfig};
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let target = "link:vendor/real(1)";
    let config = |value| {
        WorkspaceConfig::from_pnpm_version(
            &json!({"overrides":{"host>leaf:prod":value}}),
            &"12.29.0".parse().unwrap(),
        )
        .unwrap()
    };
    let old = config("3.0.0");
    let lock=Lockfile::parse(&json!({
        "lockfileVersion":"9.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
        "overrides":{"host>leaf:prod":"3.0.0"},"importers":{".":{"dependencies":{"host":{"specifier":"4.0.0","version":"4.0.0"}}}},
        "packages":{"host@4.0.0":{"resolution":{"integrity":integrity}},"leaf@3.0.0":{"resolution":{}}},
        "snapshots":{"host@4.0.0":{"dependencies":{"leaf":"3.0.0"}},"leaf@3.0.0":{}}
    }).to_string()).unwrap();
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"host":"4.0.0"}}))]);
    let mut registry = RegistryMetadata::default();
    registry.insert(&RegistryRequest::Manifest{name:"host".into(),version:"4.0.0".into()},json!({
        "name":"host","version":"4.0.0","dependencies":{"leaf":"3.0.0"},"dist":{"integrity":integrity,"tarball":"https://registry.example/host/-/host-4.0.0.tgz"}
    }),"https://registry.example/",false).unwrap();
    let run = |replacement, evidence: Option<&RegistryMetadata>| {
        merge(
            &lock,
            &lock,
            &lock,
            Some(&MergeContext {
                target: MergeTarget::Ours,
                manifests: &manifests,
                configurations: [&old; 3],
                configuration: &config(replacement),
                patches: &BTreeMap::new(),
                registry: evidence,
            }),
        )
    };
    assert!(matches!(
        run(target, None),
        Err(LockfileError::ResolutionRequired { .. })
    ));
    assert_eq!(
        run(target, Some(&registry)).unwrap().project().unwrap()["snapshots"]["host@4.0.0"]["dependencies"]
            ["leaf"],
        target
    );
    let request = RegistryRequest::Version {
        name: "leaf".into(),
        selector: "latest".into(),
    };
    assert!(matches!(run("latest", Some(&registry)),
        Err(LockfileError::ResolutionRequired { request: Some(actual), .. }) if *actual == request));
    registry.insert(&request, json!({
        "name":"leaf","version":"2.0.0",
        "dist":{"integrity":integrity,"tarball":"https://registry.example/leaf/-/leaf-2.0.0.tgz"}
    }), "https://registry.example/", false).unwrap();
    let merged = run("latest", Some(&registry)).unwrap();
    assert_eq!(
        merged.project().unwrap()["snapshots"]["host@4.0.0"]["dependencies"]["leaf"],
        "2.0.0"
    );
}

#[test]
fn an_override_for_another_group_does_not_require_a_manifest_for_an_unchanged_link() {
    use locksmith::WorkspaceConfig;
    let link = "link:vendor/old";
    let before = json!({"host>leaf:optional":"link:vendor/new"});
    let mut after = before.clone();
    after["unused>child:prod"] = json!("1.0.0");
    let source = Lockfile::parse(
        &json!({
            "lockfileVersion":"9.0",
            "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "overrides":before,
            "importers":{".":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"}}}},
            "packages":{"host@1.0.0":{"resolution":{"integrity":"sha512-test"}}},
            "snapshots":{"host@1.0.0":{"dependencies":{"leaf":link}}}
        })
        .to_string(),
    )
    .unwrap();
    let config = |rules| {
        WorkspaceConfig::from_pnpm_version(&json!({"overrides":rules}), &"12.29.0".parse().unwrap())
            .unwrap()
    };
    let before = config(before);
    let after = config(after);
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"host":"1.0.0"}}))]);
    let result = merge(
        &source,
        &source,
        &source,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&before; 3],
            configuration: &after,
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap();
    assert_eq!(
        result.project().unwrap()["snapshots"]["host@1.0.0"]["dependencies"]["leaf"],
        link
    );
}
