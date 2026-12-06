use super::{cfg, lock};
use locksmith::{Lockfile, LockfileError, MergeContext, MergeTarget, Value, merge};
use serde_json::json;
use std::collections::BTreeMap;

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
