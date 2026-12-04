use super::{INTEGRITY, publication};
use locksmith::{Lockfile, LockfileError, RepairContext, WorkspaceConfig, repair};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn repair_accepts_equivalent_pnpm_settings_and_rejects_changed_rules() {
    let lock = "lockfileVersion: '9.0'\n\nimporters:\n\n  .: {}\n";
    let ignored = lock.replace(
        "importers:",
        "ignoredOptionalDependencies:\n  - a\n  - z\n\nimporters:",
    );
    let mixed = ignored.replace("- a\n  - z", "- '!foo'\n  - '*'");
    let manifests = BTreeMap::from([(".".into(), json!({}))]);
    let explicit = lock.replace(
        "importers:",
        "overrides: {}\npatchedDependencies: {}\n\nimporters:",
    );
    for (source, raw, compatible) in [
        (&explicit[..], json!({}), true),
        (lock, json!({"overrides": {}}), true),
        (lock, json!({"patchedDependencies": {}}), true),
        (lock, json!({"ignoredOptionalDependencies": []}), true),
        (
            &ignored,
            json!({"ignoredOptionalDependencies": ["z", "a"]}),
            true,
        ),
        (&ignored, json!({"ignoredOptionalDependencies": []}), false),
        (
            &mixed,
            json!({"ignoredOptionalDependencies":["*","!foo"]}),
            false,
        ),
        (
            &mixed,
            json!({"ignoredOptionalDependencies":["!foo","*"]}),
            true,
        ),
        (lock, json!({"overrides": {"a": "1.0.0"}}), false),
    ] {
        let configuration = WorkspaceConfig::from_pnpm(&raw).unwrap();
        let result = repair(
            source,
            &RepairContext {
                manifests: &manifests,
                configuration: &configuration,
                patches: &BTreeMap::new(),
                parents: &[],
                registry: None,
                no_orphans: false,
            },
        );
        if compatible {
            assert_eq!(
                result
                    .unwrap()
                    .to_yaml(locksmith::FormatOptions::default())
                    .unwrap(),
                source,
                "{raw}"
            );
        } else {
            assert!(
                matches!(result, Err(LockfileError::ResolutionRequired { .. })),
                "{raw}"
            );
        }
    }
}

#[test]
fn repair_recognizes_pnpm12_hook_checksums_in_path_order() {
    let doc = json!({"lockfileVersion":"9.0",
        "pnpmfileChecksum":"sha256-9MLJWe9FUrG3CTTmxsnTx3igVKlNnaMgopkOVRnc8Qc=",
        "importers":{".":{}}
    });
    let config = WorkspaceConfig::from_pnpm(&json!({"pnpmfileChecksum":{
        "a-.cjs":"module.exports = { hooks: {} };\n",
        "a/z.cjs":"module.exports = {};\n"
    }}))
    .unwrap();
    let repaired = repair(
        &doc.to_string(),
        &RepairContext {
            manifests: &BTreeMap::from([(".".into(), json!({}))]),
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: false,
        },
    )
    .unwrap();
    assert_eq!(repaired.project().unwrap(), &doc);
}

#[test]
fn frozen_settings_follow_the_package_manager_version_and_defaults() {
    let manifests = BTreeMap::from([(".".into(), json!({}))]);
    for (manager, setting, value, checked) in [
        ("9.15.9", "peersSuffixMaxLength", json!(32), true),
        ("9.15.9", "injectWorkspacePackages", json!(true), false),
        ("10.34.9", "injectWorkspacePackages", json!(true), true),
        ("11.28.12", "addMissingPeerTypes", json!(true), false),
        ("12.21.0", "addMissingPeerTypes", json!(true), true),
    ] {
        for (recorded, configured) in [(false, true), (true, false), (true, true)] {
            let settings = if configured {
                json!({setting: value})
            } else {
                json!({})
            };
            let configuration =
                WorkspaceConfig::from_pnpm_version(&settings, &manager.parse().unwrap()).unwrap();
            let mut lock = json!({"lockfileVersion":"9.0","importers":{".":{}}});
            if recorded {
                lock["settings"] = json!({setting: value});
            }
            let source = lock.to_string();
            let result = repair(
                &source,
                &RepairContext {
                    manifests: &manifests,
                    configuration: &configuration,
                    patches: &BTreeMap::new(),
                    parents: &[],
                    registry: None,
                    no_orphans: false,
                },
            );
            if checked && recorded != configured {
                assert!(
                    matches!(result, Err(LockfileError::ResolutionRequired { .. })),
                    "{manager} {setting}"
                );
            } else {
                assert_eq!(
                    result
                        .unwrap()
                        .to_yaml(locksmith::FormatOptions::default())
                        .unwrap(),
                    source
                );
            }
        }
    }
}

#[test]
fn repair_apply_effective_rewrites_importer_when_pnpmfile_is_active() {
    use locksmith::RepairInput;

    let hook_checksum = "sha256-hcrgxuD4yzd6wArCpuECMwsXbpMreZHhRY4a0MX/XXA=";
    let lock = json!({
        "lockfileVersion": "9.0",
        "pnpmfileChecksum": hook_checksum,
        "importers": {
            ".": {
                "dependencies": {
                    "dep": {"specifier": "^1.0.0", "version": "1.0.0"}
                }
            }
        },
        "packages": {
            "dep@1.0.0": {"resolution": {"integrity": "sha512-dep1"}},
            "dep@2.0.0": {"resolution": {"integrity": "sha512-dep2"}}
        },
        "snapshots": {
            "dep@1.0.0": {},
            "dep@2.0.0": {}
        }
    })
    .to_string();
    let cfg = WorkspaceConfig::from_pnpm(&json!({"pnpmfileChecksum": hook_checksum})).unwrap();
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies": {"dep": "2.0.0"}}))]);
    let ctx = RepairContext {
        manifests: &manifests,
        configuration: &cfg,
        patches: &BTreeMap::new(),
        parents: &[],
        registry: None,
        no_orphans: false,
    };
    let input = RepairInput::parse(&lock).unwrap();

    // Default apply rejects rewriting an importer when a pnpmfile is active.
    assert!(matches!(
        input.apply(&ctx),
        Err(LockfileError::ResolutionRequired { path, .. }) if path == ["importers", "."]
    ));

    // apply_effective accepts caller-supplied post-hook declarations and updates the importer.
    let repaired = input.apply_effective(&ctx).unwrap();
    assert_eq!(
        repaired.project().unwrap()["importers"]["."]["dependencies"]["dep"],
        json!({"specifier": "2.0.0", "version": "2.0.0"})
    );
}

#[test]
fn parent_snapshots_require_the_recorded_hook_and_its_extension_order() {
    use md5::{Digest, Md5};
    let rule = |name: &str| json!({"dependencies":{(name):"1"}});
    let first = json!({"tool":rule("a"), "tool@1":rule("b")});
    let reversed = json!({"tool@1":rule("b"), "tool":rule("a")});
    let config = |rules| {
        WorkspaceConfig::from_pnpm(&json!({
            "pnpmfile":"policy.cjs", "pnpmfileChecksum":"active", "packageExtensions":rules
        }))
        .unwrap()
    };
    let target = config(&first);
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"tool":"1"}}))]);
    let mut doc = json!({"lockfileVersion":"9.0","pnpmfileChecksum":"active",
        "packageExtensionsChecksum":format!("{:x}", Md5::digest(first.to_string())),
        "importers":{".":{"dependencies":{"tool":{"specifier":"1","version":"1.0.0"}}}},
        "packages":{"tool@1.0.0":{"resolution":{}}},"snapshots":{"tool@1.0.0":{}}});
    let mut parent_doc = doc.clone();
    doc.as_object_mut().unwrap().remove("snapshots");
    for (rules, recorded, reusable) in [
        (&first, "active", true),
        (&reversed, "active", false),
        (&first, "stale", false),
    ] {
        parent_doc["pnpmfileChecksum"] = json!(recorded);
        let parent = Lockfile::parse(&parent_doc.to_string()).unwrap();
        let result = repair(
            &doc.to_string(),
            &RepairContext {
                manifests: &manifests,
                configuration: &target,
                parents: &[(&parent, &config(rules))],
                patches: &BTreeMap::new(),
                registry: None,
                no_orphans: false,
            },
        );
        assert_eq!(result.is_ok(), reusable, "{result:?}");
    }
}

#[test]
fn repair_does_not_reuse_parent_snapshots_when_pnpmfile_path_moved() {
    let script = "module.exports = {};\n";
    let hook_checksum = "sha256-giK4Fp7obyXNzNhNNANABgrj8M/1Xi6p00TXwzJzO3E=";
    let old_cfg = WorkspaceConfig::from_pnpm_version(
        &json!({"pnpmfileChecksum": {"hooks/old/pnpmfile.cjs": script}}),
        &"10.34.9".parse().unwrap(),
    )
    .unwrap();
    let new_script_cfg = WorkspaceConfig::from_pnpm_version(
        &json!({"pnpmfileChecksum": {"hooks/new/pnpmfile.cjs": script}}),
        &"10.34.9".parse().unwrap(),
    )
    .unwrap();
    // Caller context provides the new hook path alongside a checksum string.
    let new_checksum_cfg = WorkspaceConfig::from_pnpm_version(
        &json!({
            "pnpmfile": "hooks/new/pnpmfile.cjs",
            "pnpmfileChecksum": hook_checksum
        }),
        &"10.34.9".parse().unwrap(),
    )
    .unwrap();
    let parent_lock = Lockfile::parse(
        &json!({
            "lockfileVersion": "9.0",
            "pnpmfileChecksum": hook_checksum,
            "importers": {
                ".": {
                    "dependencies": {
                        "widget": {"specifier": "1.0.0", "version": "1.0.0"}
                    }
                }
            },
            "packages": {
                "widget@1.0.0": {"resolution": {"integrity": "sha512-widget"}},
                "child@1.0.0": {"resolution": {"integrity": "sha512-child"}}
            },
            "snapshots": {
                "widget@1.0.0": {"dependencies": {"child": "1.0.0"}},
                "child@1.0.0": {}
            }
        })
        .to_string(),
    )
    .unwrap();
    let current = json!({
        "lockfileVersion": "9.0",
        "pnpmfileChecksum": hook_checksum,
        "importers": {
            ".": {
                "dependencies": {
                    "widget": {"specifier": "1.0.0", "version": "1.0.0"}
                }
            }
        },
        "packages": {
            "widget@1.0.0": {"resolution": {"integrity": "sha512-widget"}}
        },
        "snapshots": {}
    })
    .to_string();
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies": {"widget": "1.0.0"}}))]);
    let checksum_config = |paths: serde_json::Value| {
        WorkspaceConfig::from_pnpm_version(
            &json!({"pnpmfile": paths, "pnpmfileChecksum": hook_checksum}),
            &"10.34.9".parse().unwrap(),
        )
        .unwrap()
    };
    let old_checksum_cfg = checksum_config(json!("hooks/old/pnpmfile.cjs"));
    let ordered = checksum_config(json!(["first.cjs", "second.cjs"]));
    let unspecified = WorkspaceConfig::from_pnpm_version(
        &json!({"pnpmfileChecksum":hook_checksum}),
        &"10.34.9".parse().unwrap(),
    )
    .unwrap();
    let reversed = checksum_config(json!(["second.cjs", "first.cjs"]));
    let disabled = |path| {
        WorkspaceConfig::from_pnpm_version(
            &json!({"ignorePnpmfile":true,"pnpmfile":path,"pnpmfileChecksum":hook_checksum}),
            &"10.34.9".parse().unwrap(),
        )
        .unwrap()
    };
    let disabled_old = disabled("hooks/old/pnpmfile.cjs");
    let disabled_new = disabled("hooks/new/pnpmfile.cjs");
    let mut disabled_doc: serde_json::Value = serde_json::from_str(&current).unwrap();
    disabled_doc
        .as_object_mut()
        .unwrap()
        .remove("pnpmfileChecksum");
    let mut disabled_parent = parent_lock.project().unwrap().clone();
    disabled_parent
        .as_object_mut()
        .unwrap()
        .remove("pnpmfileChecksum");
    let disabled_lock = Lockfile::parse(&disabled_parent.to_string()).unwrap();
    let patches = BTreeMap::new();
    let disabled_context = RepairContext {
        manifests: &manifests,
        configuration: &disabled_new,
        patches: &patches,
        parents: &[(&disabled_lock, &disabled_old)],
        registry: None,
        no_orphans: false,
    };
    assert!(repair(&disabled_doc.to_string(), &disabled_context).is_ok());
    assert!(
        repair(
            &disabled_doc.to_string(),
            &RepairContext {
                parents: &[(&parent_lock, &old_checksum_cfg)],
                ..disabled_context
            }
        )
        .is_err()
    );
    for (parent, target, reusable) in [
        (&old_cfg, &new_script_cfg, false),
        (&old_cfg, &new_checksum_cfg, false),
        (&old_checksum_cfg, &new_checksum_cfg, false),
        (&ordered, &reversed, false),
        (&ordered, &unspecified, false),
        (&unspecified, &ordered, false),
        (&old_checksum_cfg, &unspecified, false),
        (&unspecified, &old_checksum_cfg, false),
        (&unspecified, &unspecified, false),
        (&old_checksum_cfg, &old_checksum_cfg, true),
        (&ordered, &ordered, true),
    ] {
        let result = repair(
            &current,
            &RepairContext {
                manifests: &manifests,
                configuration: target,
                patches: &BTreeMap::new(),
                parents: &[(&parent_lock, parent)],
                registry: None,
                no_orphans: false,
            },
        );
        if reusable {
            assert_eq!(
                result.unwrap().project().unwrap()["snapshots"]["widget@1.0.0"]["dependencies"]["child"],
                "1.0.0"
            );
        } else {
            assert!(matches!(
                result,
                Err(LockfileError::ResolutionRequired { .. })
            ));
        }
    }
}

#[test]
fn identity_proof_only_accepts_valid_hook_syntax() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use sha2::{Digest, Sha256};
    for (fields, valid) in [
        ("{}", true),
        ("{,}", false),
        ("{readPackage: pkg => pkg,}", true),
        ("{readPackage: class => class}", false),
        ("{readPackage: (pkg)\n=> pkg}", false),
        ("{readPackage: (arguments) => arguments}", false),
    ] {
        let source = format!("export const hooks = {fields};");
        let cfg =
            WorkspaceConfig::from_pnpm(&json!({"pnpmfileChecksum":{"hook.mjs":source}})).unwrap();
        let digest = format!("sha256-{}", STANDARD.encode(Sha256::digest(&source)));
        assert_eq!(
            cfg.has_identity_pnpmfile(Some(&json!(digest))),
            valid,
            "{source}"
        );
    }
}

#[test]
fn global_pnpmfile_requires_a_string_when_enabled() {
    for invalid in [json!(["policy.cjs"]), json!(17), json!(null)] {
        assert!(
            matches!(WorkspaceConfig::from_pnpm(&json!({"globalPnpmfile":invalid})),Err(LockfileError::InvalidDocument(s)) if s.contains("globalPnpmfile"))
        );
        assert!(
            !WorkspaceConfig::from_pnpm(&json!({"globalPnpmfile":invalid,"ignorePnpmfile":true}))
                .unwrap()
                .resolution
                .has_pnpmfile()
        );
    }
    assert!(
        !WorkspaceConfig::from_pnpm(&json!({"globalPnpmfile":""}))
            .unwrap()
            .resolution
            .has_pnpmfile()
    );
}

#[test]
fn a_global_hook_path_cannot_attest_a_parent_snapshot() {
    use locksmith::{RegistryMetadata, RepairInput};
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"globalPnpmfile":"policy.cjs"}),
        &"10.11.1".parse().unwrap(),
    )
    .unwrap();
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"tool":"1.0.0"}}))]);
    let package = json!({"resolution":{"integrity":INTEGRITY}});
    let mut doc = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"tool":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "packages":{"tool@1.0.0":package,"old@1.0.0":package,"new@1.0.0":package},
        "snapshots":{"tool@1.0.0":{"dependencies":{"old":"1.0.0"}},"old@1.0.0":{},"new@1.0.0":{}}});
    let parent = Lockfile::parse(&doc.to_string()).unwrap();
    let duplicates = format!(
        "lockfileVersion: '9.0'\nimporters: {}\npackages: {}\nsnapshots:\n  old@1.0.0: {{}}\n  new@1.0.0: {{}}\n  tool@1.0.0: {{dependencies: {{old: 1.0.0}}}}\n  tool@1.0.0: {{dependencies: {{new: 1.0.0}}}}\n",
        doc["importers"], doc["packages"]
    );
    for (cfg, reusable) in [(&WorkspaceConfig::default(), true), (&config, false)] {
        let merge = locksmith::MergeContext {
            target: locksmith::MergeTarget::Ours,
            manifests: &manifests,
            configurations: [cfg; 3],
            configuration: cfg,
            patches: &BTreeMap::new(),
            registry: None,
        };
        assert_eq!(
            RepairInput::parse_with_merge_witness(&duplicates, [&parent; 3], &merge).is_ok(),
            reusable
        );
    }
    doc["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("tool@1.0.0");
    let input = RepairInput::parse(&doc.to_string()).unwrap();
    let ctx = RepairContext {
        manifests: &manifests,
        configuration: &config,
        patches: &BTreeMap::new(),
        parents: &[(&parent, &config)],
        registry: None,
        no_orphans: false,
    };
    assert!(input.apply_effective(&ctx).is_err());
    let mut effective = RegistryMetadata::for_pnpmfile();
    publication(
        &mut effective,
        ("tool", "1.0.0"),
        json!({"dependencies":{"new":"1.0.0"}}),
    );
    for parents in [ctx.parents, &[]] {
        let result = input
            .apply_effective(&RepairContext {
                parents,
                registry: Some(&effective),
                ..ctx
            })
            .unwrap();
        assert_eq!(
            result.project().unwrap()["snapshots"]["tool@1.0.0"]["dependencies"],
            json!({"new":"1.0.0"})
        );
    }
}
