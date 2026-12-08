use locksmith::{
    ConvergeOptions, Lockfile, LockfileError, MergeContext, MergeTarget, RepairContext,
    WorkspaceConfig, converge, merge, repair,
};
use serde_json::json;
use std::collections::BTreeMap;

fn check_manager_pin(
    manifest: serde_json::Value,
    version: &str,
    settings: serde_json::Value,
    recorded: &[(&str, &str, &str)],
    valid: bool,
) {
    assert_eq!(
        accepts_manager_pins(manifest.clone(), version, settings, recorded),
        valid,
        "{manifest} {recorded:?}"
    );
}

fn accepts_manager_pins(
    manifest: serde_json::Value,
    version: &str,
    settings: serde_json::Value,
    recorded: &[(&str, &str, &str)],
) -> bool {
    let config = WorkspaceConfig::from_pnpm_version(&settings, &version.parse().unwrap()).unwrap();
    let manifests = BTreeMap::from([(".".into(), manifest)]);
    let patches = BTreeMap::new();
    let ctx = MergeContext {
        target: MergeTarget::Ours,
        manifests: &manifests,
        configurations: [&config; 3],
        configuration: &config,
        patches: &patches,
        registry: None,
    };
    let repair = locksmith::RepairContext {
        manifests: &manifests,
        configuration: &config,
        patches: &patches,
        parents: &[],
        registry: None,
        no_orphans: false,
    };
    let root = &manifests["."];
    let changes = [locksmith::ManifestChange {
        importer: ".",
        before: Some(root),
        after: Some(root),
    }];
    let options = locksmith::ConvergeOptions {
        baseline_configuration: Some(&config),
        configuration: Some(&config),
        ..Default::default()
    };
    let project = "lockfileVersion: '9.0'\nimporters: {.: {}}\n";
    let yaml = if recorded.is_empty() {
        project.to_owned()
    } else {
        let mut env = json!({"lockfileVersion":"9.0","importers":{".":{"configDependencies":{}}}});
        for &(name, specifier, version) in recorded {
            let key = format!("{name}@{version}");
            env["importers"]["."]["packageManagerDependencies"][name] =
                json!({"specifier":specifier, "version":version});
            env["packages"][&key] = json!({"resolution":{}});
            env["snapshots"][&key] = json!({});
        }
        format!("---\n{env}\n---\n{project}")
    };
    let lock = Lockfile::parse(&yaml).unwrap();
    let valid = lock
        .validate_workspace(
            &manifests,
            &Default::default(),
            &config,
            &patches,
            locksmith::ValidateOptions::default(),
            |_| Ok(None),
        )
        .is_ok();
    assert_eq!(
        locksmith::repair(&yaml, &repair).is_ok(),
        valid,
        "repair {root} {settings}"
    );
    assert_eq!(
        merge(&lock, &lock, &lock, Some(&ctx)).is_ok(),
        valid,
        "merge {root} {settings}"
    );
    assert_eq!(
        locksmith::converge(&lock, &lock, &changes, options).is_ok(),
        valid,
        "converge {root} {settings}"
    );
    valid
}

#[test]
fn final_manager_selects_its_bootstrap_graph_and_runtime_pin() {
    let make = |manager: &str| {
        let env = json!({"lockfileVersion":"9.0","importers":{".":{"configDependencies":{},"packageManagerDependencies":{"pnpm":{"specifier":manager,"version":manager}}}},
            "packages":{format!("pnpm@{manager}"):{"resolution":{"integrity":"sha512-manager"}}},"snapshots":{format!("pnpm@{manager}"): {}}});
        let project = json!({"lockfileVersion":"9.0","importers":{".":{"devDependencies":{"node":{"specifier":"runtime:24.0.0","version":"runtime:24.0.0"}}}},
          "packages":{"node@runtime:24.0.0":{"resolution":{"type":"variations"}}},"snapshots":{"node@runtime:24.0.0":{}}});
        Lockfile::parse(&format!("---\n{env}\n---\n{project}\n")).unwrap()
    };
    let old = make("12.4.0");
    let new = make("12.6.0");
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"packageManager":"pnpm@12.6.0+sha512.abcdef","devEngines":{"runtime":[{"name":"node","version":"24.0.0","onFail":"download"}]}}),
    )]);
    let config = WorkspaceConfig::default();
    let result = merge(
        &old,
        &old,
        &new,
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
    assert_eq!(result.environment(), new.environment());
    assert_eq!(
        result.project().unwrap()["importers"]["."]["devDependencies"]["node"]["version"],
        "runtime:24.0.0"
    );
}

#[test]
fn bootstrap_follows_the_final_config_dependency_declarations() {
    let project = json!({"lockfileVersion":"9.0","importers":{".":{}}});
    let make = |version: &str| {
        let env = json!({"lockfileVersion":"9.0","importers":{".":{"configDependencies":{"config":{"specifier":version,"version":version}}}},
            "packages":{format!("config@{version}"):{"resolution":{"integrity":"sha512-example"}}},"snapshots":{format!("config@{version}"): {}}});
        Lockfile::parse(&format!("---\n{env}\n---\n{project}\n")).unwrap()
    };
    let old = make("1.0.0");
    let new = make("2.0.0");
    let manifests = BTreeMap::from([(".".into(), json!({}))]);
    let config =
        |v: &str| WorkspaceConfig::from_pnpm(&json!({"configDependencies":{"config":v}})).unwrap();
    let before = config("1.0.0");
    let after = config("2.0.0");
    let ctx = MergeContext {
        target: MergeTarget::Ours,
        manifests: &manifests,
        configurations: [&before, &before, &after],
        configuration: &after,
        patches: &BTreeMap::new(),
        registry: None,
    };
    let merged = merge(&old, &old, &new, Some(&ctx)).unwrap();
    assert_eq!(merged.environment(), new.environment());
    let converged = converge(
        &old,
        &new,
        &[],
        ConvergeOptions {
            configuration: Some(&after),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(converged.environment(), new.environment());
    converged
        .validate_workspace(
            &manifests,
            &Default::default(),
            &after,
            ctx.patches,
            locksmith::ValidateOptions::default(),
            |_| Ok(None),
        )
        .unwrap();
    assert!(
        old.validate_workspace(
            &manifests,
            &Default::default(),
            &after,
            ctx.patches,
            locksmith::ValidateOptions::default(),
            |_| Ok(None)
        )
        .is_err()
    );
    assert!(merge(&old, &old, &old, Some(&ctx)).is_err());
    let mut incorrect = new.environment().unwrap().clone();
    incorrect["importers"]["."]["configDependencies"]["config"]["specifier"] = json!("1.0.0");
    let incorrect = Lockfile::parse(&format!("---\n{incorrect}\n---\n{project}\n")).unwrap();
    assert!(
        incorrect
            .validate_workspace(
                &manifests,
                &Default::default(),
                &before,
                ctx.patches,
                locksmith::ValidateOptions::default(),
                |_| Ok(None)
            )
            .is_err()
    );
    let tagged = config("latest");
    for (pin, valid) in [("2.0.0", true), ("link:./local", false)] {
        let mut env = new.environment().unwrap().clone();
        env["importers"]["."]["configDependencies"]["config"] =
            json!({"specifier":"latest","version":pin});
        let lock = Lockfile::parse(&format!("---\n{env}\n---\n{project}\n")).unwrap();
        assert_eq!(
            lock.validate_workspace(
                &manifests,
                &Default::default(),
                &tagged,
                ctx.patches,
                locksmith::ValidateOptions::default(),
                |_| Ok(None)
            )
            .is_ok(),
            valid,
            "{pin}"
        );
    }
    for (pin, valid) in [("2.0.0", true), ("link:./local", false)] {
        assert_eq!(
            make(pin)
                .validate_workspace(
                    &manifests,
                    &Default::default(),
                    &config(&format!("{pin}+sha512-example")),
                    ctx.patches,
                    locksmith::ValidateOptions::default(),
                    |_| Ok(None),
                )
                .is_ok(),
            valid,
            "{pin}"
        );
    }
    for (url, valid) in [
        ("https://registry.test/config/-/config-2.0.0.tgz", true),
        ("https://registry.test/artifacts/custom.tgz", false),
        ("https://mirror.test/config/-/config-2.0.0.tgz", false),
        (
            "https://registry.test/custom?file=/config/-/config-2.0.0.tgz",
            false,
        ),
    ] {
        let cfg = WorkspaceConfig::from_pnpm(
            &json!({"registry":"https://registry.test","configDependencies":{"config":{
                "integrity":"2.0.0+sha512-example","tarball":url
            }}}),
        )
        .unwrap();
        assert_eq!(
            new.validate_workspace(
                &manifests,
                &Default::default(),
                &cfg,
                ctx.patches,
                locksmith::ValidateOptions::default(),
                |_| Ok(None)
            )
            .is_ok(),
            valid
        );
    }
    let malformed = WorkspaceConfig::from_pnpm(&json!({"configDependencies":{"config":{
        "integrity":"2.0.0","tarball":"https://mirror.test/config-2.0.0.tgz"
    }}}))
    .unwrap();
    assert!(
        new.validate_workspace(
            &manifests,
            &Default::default(),
            &malformed,
            ctx.patches,
            locksmith::ValidateOptions::default(),
            |_| Ok(None)
        )
        .is_err()
    );
    let mut broken = new.environment().unwrap().clone();
    broken["snapshots"] = json!({});
    let broken = Lockfile::parse(&format!("---\n{broken}\n---\n{project}\n")).unwrap();
    assert_eq!(
        merge(&old, &broken, &new, Some(&ctx))
            .unwrap()
            .environment(),
        new.environment()
    );
}

#[test]
fn merge_and_repair_validate_bootstrap_settings_for_the_runner() {
    for (runner, quoted_supported) in [("11.28.12", false), ("12.21.0", true)] {
        let make = |setting| {
            let key = format!("pnpm@{runner}");
            let environment = json!({"lockfileVersion":"9.0","settings":{"autoInstallPeers":setting},
                "importers":{".":{"packageManagerDependencies":{"pnpm":{"specifier":runner,"version":runner}}}},
                "packages":{&key:{"resolution":{}}},"snapshots":{&key:{}}});
            format!("---\n{environment}\n---\nlockfileVersion: '9.0'\nimporters: {{.: {{}}}}\n")
        };
        let plain = make(json!(true));
        let quoted = make(json!("true"));
        let config =
            WorkspaceConfig::from_pnpm_version(&json!({}), &runner.parse().unwrap()).unwrap();
        let manifests = BTreeMap::from([(".".into(), json!({}))]);
        let patches = BTreeMap::new();
        let merged = merge(
            plain.as_str(),
            quoted.as_str(),
            plain.as_str(),
            Some(&MergeContext {
                target: MergeTarget::Ours,
                manifests: &manifests,
                configurations: [&config; 3],
                configuration: &config,
                patches: &patches,
                registry: None,
            }),
        )
        .unwrap();
        let expected = if quoted_supported {
            json!("true")
        } else {
            json!(true)
        };
        assert_eq!(
            merged.environment().unwrap()["settings"]["autoInstallPeers"],
            expected
        );

        let context = RepairContext {
            registry: None,
            manifests: &manifests,
            configuration: &config,
            patches: &patches,
            parents: &[],
            no_orphans: false,
        };
        assert_eq!(
            repair(&plain, &context)
                .unwrap()
                .to_yaml(locksmith::FormatOptions::default())
                .unwrap(),
            plain
        );
        if quoted_supported {
            assert_eq!(
                repair(&quoted, &context)
                    .unwrap()
                    .to_yaml(locksmith::FormatOptions::default())
                    .unwrap(),
                quoted
            );
        } else {
            assert!(
                matches!(repair(&quoted, &context), Err(LockfileError::InvalidGraph(issues))
                if issues.iter().any(|issue| issue.path == ["settings"]))
            );
        }
    }
}

#[test]
fn branch_configurations_use_the_source_pnpm_version_before_the_final_manifest() {
    let project = "lockfileVersion: '9.0'\nimporters: {.: {}}\n";
    let old = r#"{"lockfileVersion":"9.0","importers":{".":{"packageManagerDependencies":{"pnpm":{"specifier":"12.18.0","version":"12.18.0"}}}}}"#;
    let yaml = format!("---\n{old}\n---\n{project}");
    let source = locksmith::MergeInput::from(yaml.as_str());
    let no_pin = locksmith::MergeInput::from(project);
    let manifest = json!({"packageManager":"pnpm@12.21.0"});
    let raw = json!({"projectScopedOptionalPeers":true});
    let overridden = json!({"projectScopedOptionalPeers":true,"packageManager":"pnpm@12.19.0"});
    let final_version = json!({"pmOnFail":"ignore"});
    let (branches, _, _) = MergeTarget::Ours
        .workspace_configurations(
            Some(&manifest),
            [source, source, no_pin],
            [&raw, &overridden, &raw],
            &final_version,
        )
        .unwrap();
    let expected = ["12.18.0", "12.19.0", "12.21.0"].map(|version| Some(version.parse().unwrap()));
    assert_eq!(branches.map(|config| config.pnpm_version), expected);
}

#[test]
fn the_selected_bootstrap_manager_controls_the_final_project_settings() {
    let make = |pnpm: &str, tool: &str, scoped: bool| {
        let env = json!({"lockfileVersion":"9.0","importers":{".":{
            "configDependencies":{"tool":{"specifier":tool,"version":tool}},
            "packageManagerDependencies":{"pnpm":{"specifier":"^12.18.0","version":pnpm}}}},
            "packages":{format!("tool@{tool}"):{"resolution":{}},format!("pnpm@{pnpm}"):{"resolution":{}}},
            "snapshots":{format!("tool@{tool}"): {},format!("pnpm@{pnpm}"): {}}});
        let mut project = json!({"lockfileVersion":"9.0","importers":{".":{}}});
        if scoped {
            project["settings"] = json!({"projectScopedOptionalPeers":true});
        }
        format!("---\n{env}\n---\n{project}\n")
    };
    let old_yaml = make("12.18.0", "1.0.0", false);
    let new_yaml = make("12.21.0", "2.0.0", true);
    let old = Lockfile::parse(&old_yaml).unwrap();
    let new = Lockfile::parse(&new_yaml).unwrap();
    let before = json!({"configDependencies":{"tool":"1.0.0"}});
    let after = json!({"configDependencies":{"tool":"2.0.0"},"projectScopedOptionalPeers":true});
    // Duplicate snapshot values agree, so the bootstrap and its version remain usable.
    let snapshot = r#""pnpm@12.21.0":{}"#;
    let duplicate = new_yaml.replace(snapshot, &format!("{snapshot},{snapshot}"));
    let inputs = [
        locksmith::MergeInput::from(old_yaml.as_str()),
        (&old).into(),
        duplicate.as_str().into(),
    ];
    for root in [
        json!({}),
        json!({"devEngines":{"packageManager":{"name":"pnpm","version":"^12.18.0"}}}),
    ] {
        let manifests = BTreeMap::from([(".".into(), root.clone())]);
        for (wanted, expected) in [(&after, &new), (&before, &old)] {
            let (branches, final_config, prepared) = MergeTarget::Ours
                .workspace_configurations(Some(&root), inputs, [&before, &before, &after], wanted)
                .unwrap();
            let context = MergeContext {
                target: MergeTarget::Ours,
                manifests: &manifests,
                configurations: branches.each_ref(),
                configuration: &final_config,
                patches: &BTreeMap::new(),
                registry: None,
            };
            let result = prepared.merge(&context).unwrap();
            assert_eq!(result.environment(), expected.environment());
            if expected.recorded_pnpm_version() != old.recorded_pnpm_version() {
                let wrong_runner = WorkspaceConfig::from_pnpm_version(
                    wanted,
                    &old.recorded_pnpm_version().unwrap(),
                )
                .unwrap();
                let incompatible = MergeContext {
                    configuration: &wrong_runner,
                    ..context
                };
                assert!(merge(&old, &old, &new, Some(&incompatible)).is_err());
            }
            let version = result.recorded_pnpm_version().unwrap();
            let native = WorkspaceConfig::from_pnpm_version(wanted, &version).unwrap();
            result
                .validate_workspace(
                    &manifests,
                    &Default::default(),
                    &native,
                    &BTreeMap::new(),
                    locksmith::ValidateOptions::default(),
                    |_| Ok(None),
                )
                .unwrap();
        }
    }
}

#[test]
fn workspace_operations_check_the_recorded_package_manager_pin() {
    let version = "12.21.0";
    let manifest = json!({"packageManager":format!("pnpm@{version}+sha512.abc")});
    for (specifier, resolved, valid) in [
        (version, version, true),
        ("12.20.0", "12.20.0", false),
        (version, "12.20.0", false),
        ("12.20.0", version, false),
    ] {
        check_manager_pin(
            manifest.clone(),
            version,
            json!({}),
            &[("pnpm", specifier, resolved)],
            valid,
        );
    }
}

#[test]
fn pnpm_12_bootstrap_can_include_a_matching_executable() {
    let version = "12.21.0";
    for (name, specifier, resolved, valid) in [
        ("@pnpm/exe", version, version, true),
        ("@pnpm/exe", "^12", "12.20.0", false),
        ("@pnpm/exe", "^11", version, false),
        ("other", version, version, false),
    ] {
        check_manager_pin(
            json!({"packageManager":"pnpm@12.21.0"}),
            version,
            json!({}),
            &[("pnpm", version, version), (name, specifier, resolved)],
            valid,
        );
    }
}

#[test]
#[ignore = "requires Z3; run just verify"]
fn bounded_contract_for_bootstrap_pins() {
    let mut rows = Vec::new();
    for (major, version, other) in [(11, "11.28.12", "11.28.11"), (12, "12.21.0", "12.20.0")] {
        let manifest = json!({"devEngines":{"packageManager":{"name":"pnpm","version":version,"onFail":"download"}}});
        for runner in [version, other] {
            let mut variants = vec![None];
            for name in ["@pnpm/exe", "other"] {
                for spec in ["*", "^0"] {
                    for resolved in [runner, "1.0.0"] {
                        variants.push(Some((name, spec, resolved)));
                    }
                }
            }
            for extra in variants {
                let mut pins = vec![("pnpm", runner, runner)];
                pins.extend(extra);
                let accepted = accepts_manager_pins(manifest.clone(), version, json!({}), &pins);
                rows.push([
                    major,
                    i32::from(runner == version),
                    i32::from(extra.is_some()),
                    i32::from(extra.is_some_and(|(name, _, _)| name == "@pnpm/exe")),
                    i32::from(extra.is_some_and(|(_, spec, _)| spec == "*")),
                    i32::from(extra.is_some_and(|(_, _, resolved)| resolved == runner)),
                    i32::from(accepted),
                ]);
            }
        }
    }
    super::bounded::prove(
        [
            "major",
            "runner_matches",
            "has_extra",
            "is_exe",
            "range_matches",
            "same_release",
            "accepted",
        ],
        6,
        "(and (or (= major 11) (= major 12)) (bit runner_matches)
              (bit has_extra) (bit is_exe) (bit range_matches) (bit same_release)
              (=> (= has_extra 0) (and (= is_exe 0) (= range_matches 0) (= same_release 0))))",
        &rows,
        "(= (= accepted 1) (and (= runner_matches 1)
            (or (and (= major 12) (= has_extra 0)) (and (= is_exe 1) (= range_matches 1) (= same_release 1)))))",
    );
}

#[test]
fn the_package_manager_policy_determines_whether_a_bootstrap_pin_is_required() {
    for (version, required) in [("10.34.9", false), ("11.28.12", false), ("12.21.0", true)] {
        let manifest = json!({"packageManager":format!("pnpm@{version}")});
        check_manager_pin(manifest.clone(), version, json!({}), &[], !required);
        check_manager_pin(manifest, version, json!({"pmOnFail":"ignore"}), &[], true);
    }
}

#[test]
fn dev_engines_selects_the_bootstrap_package_manager_and_its_policy() {
    let spec = "^12.20.0";
    let engine = json!({"name":"pnpm","version":spec,"onFail":"download"});
    let manifest = json!({"packageManager":"pnpm@11.28.12","devEngines":{"packageManager":engine}});
    for (recorded, valid) in [
        (&[][..], false),
        (&[("pnpm", spec, "12.21.0")], true),
        (&[("pnpm", "12.21.0", "12.21.0")], true),
        (&[("pnpm", "11.28.12", "11.28.12")], false),
    ] {
        check_manager_pin(manifest.clone(), "12.21.0", json!({}), recorded, valid);
    }
    let ignored = json!({"devEngines":{"packageManager":{"name":"pnpm","version":"11.28.12","onFail":"ignore"}}});
    let managed = json!({"devEngines":{"packageManager":{"name":"pnpm","version":"11.28.12"}}});
    // A pnpm 11 bootstrap pin also installs @pnpm/exe.
    check_manager_pin(
        managed,
        "11.28.12",
        json!({}),
        &[("pnpm", "11.28.12", "11.28.12")],
        false,
    );
    check_manager_pin(ignored.clone(), "11.28.12", json!({}), &[], true);
    check_manager_pin(
        ignored.clone(),
        "11.28.12",
        json!({}),
        &[("pnpm", "11.27.0", "11.27.0")],
        true,
    );
    check_manager_pin(
        ignored,
        "11.28.12",
        json!({"pmOnFail":"download"}),
        &[],
        false,
    );
    let pnpm = json!({"name":"pnpm","version":"12.21.0"});
    let npm = json!({"name":"npm","version":"11.0.0"});
    for (engines, valid) in [(json!([pnpm, npm]), true), (json!([npm, pnpm]), false)] {
        check_manager_pin(
            json!({"devEngines":{"packageManager":engines}}),
            "12.21.0",
            json!({}),
            &[],
            valid,
        );
    }
}

#[test]
fn failing_all_bootstraps_returns_target_branch_error() {
    let make = |version: &str| {
        format!(
            "lockfileVersion: '9.0'\nimporters:\n  .:\n    packageManagerDependencies:\n      pnpm:\n        specifier: {version}\n        version: {version}\n---\nlockfileVersion: '9.0'\nimporters:\n  .: {{}}\n"
        )
    };
    let base = make("10.0.0");
    let ours = make("11.0.0");
    let theirs = make("12.0.0");
    let inputs = [
        locksmith::MergeInput::from(base.as_str()),
        ours.as_str().into(),
        theirs.as_str().into(),
    ];
    for (target, expected) in [
        (MergeTarget::Ours, "ours-err: 11.0.0"),
        (MergeTarget::Theirs, "theirs-err: 12.0.0"),
    ] {
        let mut attempted = Vec::new();
        let err = target
            .workspace_for_candidate(
                None,
                inputs,
                |lock| -> Result<((), WorkspaceConfig), LockfileError> {
                    let ver = lock
                        .and_then(Lockfile::recorded_pnpm_version)
                        .map(|v| v.to_string())
                        .unwrap_or_default();
                    let label = match ver.as_str() {
                        "10.0.0" => "base-err",
                        "11.0.0" => "ours-err",
                        "12.0.0" => "theirs-err",
                        _ => "unknown",
                    };
                    let error = LockfileError::WorkspaceInput(format!("{label}: {ver}"));
                    attempted.push(ver);
                    Err(error)
                },
            )
            .err()
            .unwrap();
        attempted.sort_unstable();
        assert_eq!(attempted, ["10.0.0", "11.0.0", "12.0.0"]);
        assert!(
            matches!(&err, LockfileError::WorkspaceInput(msg) if msg == expected),
            "expected {expected}, got {err}"
        );
    }
}

#[test]
fn many_unresolved_bootstrap_snapshots_do_not_hide_an_independent_invalid_reference() {
    use locksmith::MergeInput;
    let good = "lockfileVersion: '9.0'\nimporters:\n  .:\n    packageManagerDependencies:\n      pnpm: {specifier: 12.21.0, version: 12.21.0}\npackages:\n  pnpm@12.21.0: {resolution: {}}\nsnapshots:\n  pnpm@12.21.0: {}\n";
    let mut packages = String::new();
    let mut snapshots = String::new();
    let mut preferred_snapshots = json!({"pnpm@12.21.0":{}});
    for i in 0..10 {
        packages.push_str(&format!("  spare-{i}@1.0.0: {{resolution: {{}}}}\n"));
        snapshots.push_str(&format!(
            "  spare-{i}@1.0.0: {{}}\n  spare-{i}@1.0.0: {{optional: true}}\n"
        ));
        preferred_snapshots[format!("spare-{i}@1.0.0")] = json!({});
    }
    let mut preferred = good.replace("snapshots:\n", &format!("{packages}snapshots:\n"));
    preferred.push_str(&snapshots);
    let project = "---\nlockfileVersion: '9.0'\nimporters: {'.': {}}\n";
    let good = format!("{good}{project}");
    let root = json!({"packageManager":"pnpm@12.21.0"});
    for broken in [false, true] {
        let preferred = if broken {
            preferred.replace(
                "  pnpm@12.21.0: {}\n",
                "  pnpm@12.21.0: {dependencies: {broken: 1.0.0}}\n",
            )
        } else {
            preferred.clone()
        };
        let input = format!("{preferred}{project}");
        let (selected, _, _) = MergeTarget::Ours
            .workspace_for_candidate(
                Some(&root),
                [good.as_str(), input.as_str(), good.as_str()].map(MergeInput::from),
                |lock| -> Result<_, LockfileError> {
                    let lock = lock.unwrap();
                    let configuration = WorkspaceConfig::from_pnpm_version(
                        &json!({}),
                        &lock.recorded_pnpm_version().unwrap(),
                    )?;
                    Ok((
                        lock.environment().unwrap()["snapshots"].clone(),
                        configuration,
                    ))
                },
            )
            .unwrap();
        let expected = if broken {
            json!({"pnpm@12.21.0":{}})
        } else {
            preferred_snapshots.clone()
        };
        assert_eq!(selected, expected, "broken = {broken}");
    }
}
