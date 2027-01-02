use super::{cfg, install};
use locksmith::{Lockfile, WorkspaceConfig};
use serde_json::json;
use std::fs;
use std::path::Path;

#[test]
#[ignore = "requires PNPM_BIN and registry access"]
fn mixed_optional_rules_follow_native_resolution_and_frozen_validation() {
    use locksmith::{MergeContext, MergeTarget, RepairContext, merge, repair};
    use std::collections::BTreeMap;

    let root = tempfile::tempdir().unwrap();
    let store = root.path().join("store");
    let raw = json!({"packages":[],"ignoredOptionalDependencies":["*","!is-number"]});
    let config = cfg(&raw);
    let manifest = json!({"name":"test-root","private":true,"pnpm":raw,
        "dependencies":{"yocto-queue":"0.1.0"},"devDependencies":{"is-buffer":"2.0.5"},
        "optionalDependencies":{"is-number":"7.0.0","is-buffer":"1.1.6"}});
    let prepare = |name: &str| {
        let dir = root.path().join(name);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
        fs::write(dir.join("pnpm-workspace.yaml"), raw.to_string()).unwrap();
        dir
    };
    let fresh = prepare("fresh");
    let frozen = prepare("frozen");
    install(&fresh, &store, false);
    let text = fs::read_to_string(fresh.join("pnpm-lock.yaml")).unwrap();
    fs::write(frozen.join("pnpm-lock.yaml"), &text).unwrap();
    let native = super::run_install(&frozen, &store, true);
    if !native.status.success() {
        let diagnostic = format!(
            "{}{}",
            String::from_utf8_lossy(&native.stdout),
            String::from_utf8_lossy(&native.stderr)
        );
        assert!(diagnostic.contains("OUTDATED_LOCKFILE"), "{diagnostic}");
    }
    let lock = Lockfile::parse(&text).unwrap();
    let manifests = BTreeMap::from([(".".into(), manifest)]);
    let patches = BTreeMap::new();
    let validation = lock.validate_workspace(
        &manifests,
        &Default::default(),
        &config,
        &patches,
        locksmith::ValidateOptions::default(),
        |_| Ok(None),
    );
    assert_eq!(
        validation.is_ok(),
        native.status.success(),
        "{validation:?}"
    );
    let context = MergeContext {
        target: MergeTarget::Ours,
        manifests: &manifests,
        configurations: [&config; 3],
        configuration: &config,
        patches: &patches,
        registry: None,
    };
    let merged = merge(&lock, &lock, &lock, Some(&context)).unwrap();
    let repaired = repair(
        &text,
        &RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &patches,
            parents: &[],
            registry: None,
            no_orphans: false,
        },
    )
    .unwrap();
    for result in [merged, repaired] {
        for section in ["ignoredOptionalDependencies", "importers", "snapshots"] {
            assert_eq!(
                result.project().unwrap()[section],
                lock.project().unwrap()[section],
                "{section}"
            );
        }
    }
}

#[test]
#[ignore = "requires PNPM_BIN and registry access"]
fn removed_transitive_patch_reuses_the_original_package_artifact() {
    use locksmith::{MergeContext, MergeTarget, merge};
    use std::collections::BTreeMap;
    let root = tempfile::tempdir().unwrap();
    let store = root.path().join("store");
    let before = json!({"patchedDependencies":{"is-number@6.0.0":"number.patch"}});
    let prepare = |name: &str, patched: bool| {
        let dir = root.path().join(name);
        fs::create_dir_all(&dir).unwrap();
        let mut manifest =
            json!({"name":"patch-removal-test","private":true,"dependencies":{"is-odd":"3.0.1"}});
        if patched {
            manifest["pnpm"] = before.clone();
            fs::write(dir.join("number.patch"), "diff --git a/locksmith-marker.txt b/locksmith-marker.txt\nnew file mode 100644\nindex 0000000..e69de29\n--- /dev/null\n+++ b/locksmith-marker.txt\n@@ -0,0 +1 @@\n+patched\n").unwrap();
        }
        fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
        fs::write(
            dir.join("pnpm-workspace.yaml"),
            if patched {
                "packages: []\npatchedDependencies:\n  is-number@6.0.0: number.patch\n"
            } else {
                "packages: []\n"
            },
        )
        .unwrap();
        (dir, manifest)
    };
    let marker = |dir: &Path| {
        fs::canonicalize(dir.join("node_modules/is-odd"))
            .unwrap()
            .parent()
            .unwrap()
            .join("is-number/locksmith-marker.txt")
    };
    let (source, _) = prepare("source", true);
    install(&source, &store, false);
    assert!(marker(&source).exists());
    let input =
        Lockfile::parse(&fs::read_to_string(source.join("pnpm-lock.yaml")).unwrap()).unwrap();
    let (merged, manifest) = prepare("merged", false);
    let old = WorkspaceConfig::from_pnpm(&before).unwrap();
    let final_config = WorkspaceConfig::default();
    let output = merge(
        &input,
        &input,
        &input,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &BTreeMap::from([(".".into(), manifest)]),
            configurations: [&old; 3],
            configuration: &final_config,
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap();
    fs::write(
        merged.join("pnpm-lock.yaml"),
        output.to_yaml(locksmith::FormatOptions::default()).unwrap(),
    )
    .unwrap();
    install(&merged, &store, true);
    assert!(!marker(&merged).exists());
    let (native, _) = prepare("native", false);
    install(&native, &store, false);
    let expected =
        Lockfile::parse(&fs::read_to_string(native.join("pnpm-lock.yaml")).unwrap()).unwrap();
    for section in ["importers", "packages", "snapshots"] {
        assert_eq!(
            output.project().unwrap()[section],
            expected.project().unwrap()[section],
            "{section}"
        );
    }
}

#[test]
#[ignore = "requires PNPM_BIN and registry access"]
fn new_and_changed_patches_match_fresh_resolution_and_installed_contents() {
    use locksmith::{MergeContext, MergeTarget, merge};
    use std::collections::BTreeMap;
    let root = tempfile::tempdir().unwrap();
    let store = root.path().join("store");
    let prepare = |name: &str, revision: Option<u8>| {
        let dir = root.path().join(name);
        fs::create_dir_all(&dir).unwrap();
        let mut configuration = json!({"packages":[]});
        let mut patches = BTreeMap::new();
        if let Some(revision) = revision {
            configuration["patchedDependencies"] = json!({
                "react@18.2.0":"react.patch",
                "react-dom@18.2.0":"dom.patch",
                "is-number@6.0.0":"number.patch"
            });
            for path in ["react.patch", "dom.patch", "number.patch"] {
                let contents = format!(
                    "diff --git a/locksmith-marker.txt b/locksmith-marker.txt\nnew file mode 100644\nindex 0000000..e69de29\n--- /dev/null\n+++ b/locksmith-marker.txt\n@@ -0,0 +1 @@\n+revision {revision}\n"
                );
                fs::write(dir.join(path), &contents).unwrap();
                patches.insert(path.into(), contents);
            }
        }
        let manifest = json!({"name":"patch-transition-test","private":true,
            "dependencies":{"react":"18.2.0","react-dom":"18.2.0","is-odd":"3.0.1"},
            "pnpm":configuration});
        fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
        fs::write(
            dir.join("pnpm-workspace.yaml"),
            serde_saphyr::to_string(&configuration).unwrap(),
        )
        .unwrap();
        (dir, manifest, cfg(&configuration), patches)
    };
    let (source, _, mut before, _) = prepare("source", None);
    install(&source, &store, false);
    let mut input =
        Lockfile::parse(&fs::read_to_string(source.join("pnpm-lock.yaml")).unwrap()).unwrap();
    for (index, revision) in [Some(1), Some(2), None].into_iter().enumerate() {
        let (dir, manifest, configuration, patches) = prepare(&format!("merged-{index}"), revision);
        let output = merge(
            &input,
            &input,
            &input,
            Some(&MergeContext {
                target: MergeTarget::Ours,
                manifests: &BTreeMap::from([(".".into(), manifest)]),
                configurations: [&before; 3],
                configuration: &configuration,
                patches: &patches,
                registry: None,
            }),
        )
        .unwrap();
        fs::write(
            dir.join("pnpm-lock.yaml"),
            output.to_yaml(locksmith::FormatOptions::default()).unwrap(),
        )
        .unwrap();
        install(&dir, &store, true);
        for package in ["react", "react-dom", "is-number"] {
            let installed = if package == "is-number" {
                fs::canonicalize(dir.join("node_modules/is-odd"))
                    .unwrap()
                    .parent()
                    .unwrap()
                    .join("is-number")
            } else {
                fs::canonicalize(dir.join("node_modules").join(package)).unwrap()
            };
            let marker = installed.join("locksmith-marker.txt");
            if let Some(revision) = revision {
                assert_eq!(
                    fs::read_to_string(marker).unwrap(),
                    format!("revision {revision}\n")
                );
            } else {
                assert!(!marker.exists());
            }
        }
        let (native, _, _, _) = prepare(&format!("native-{index}"), revision);
        install(&native, &store, false);
        let expected =
            Lockfile::parse(&fs::read_to_string(native.join("pnpm-lock.yaml")).unwrap()).unwrap();
        for section in ["patchedDependencies", "importers", "packages", "snapshots"] {
            assert_eq!(
                output.project().unwrap()[section],
                expected.project().unwrap()[section],
                "{section}, revision {revision:?}"
            );
        }
        input = output;
        before = configuration;
    }
}

#[test]
#[ignore = "requires PNPM_BIN and registry access"]
fn merged_bootstrap_config_dependencies_pass_a_clean_frozen_install() {
    use locksmith::{MergeContext, MergeTarget, merge};
    use std::collections::BTreeMap;

    if super::pnpm_version().major() < 11 {
        return; // Earlier formats do not store config packages in a bootstrap document.
    }
    let root = tempfile::tempdir().unwrap();
    let store = root.path().join("store");
    let prepare = |id: &str, version: &str, local: bool| {
        let dir = root.path().join(id);
        fs::create_dir_all(dir.join("local")).unwrap();
        fs::write(
            dir.join("local/package.json"),
            r#"{"name":"local","version":"1.0.0"}"#,
        )
        .unwrap();
        let raw = json!({"packages":[],"configDependencies":{"is-number":version}});
        let manifest = if local {
            json!({"dependencies":{"local":"link:./local"}})
        } else {
            json!({})
        };
        fs::write(dir.join("pnpm-workspace.yaml"), raw.to_string()).unwrap();
        fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
        (dir, cfg(&raw), manifest)
    };
    let load = |id, version, local| {
        let (dir, config, _) = prepare(id, version, local);
        install(&dir, &store, false);
        let lock =
            Lockfile::parse(&fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap()).unwrap();
        (lock, config)
    };
    let (base, before) = load("base", "6.0.0", false);
    let (ours, _) = load("ours", "6.0.0", true);
    let (theirs, after) = load("theirs", "7.0.0", false);
    let (final_dir, _, manifest) = prepare("merged", "7.0.0", true);
    let manifests = BTreeMap::from([(".".into(), manifest)]);
    let patches = BTreeMap::new();
    let ctx = MergeContext {
        target: MergeTarget::Ours,
        manifests: &manifests,
        configurations: [&before, &before, &after],
        configuration: &after,
        patches: &patches,
        registry: None,
    };
    let merged = merge(&base, &ours, &theirs, Some(&ctx)).unwrap();
    merged
        .validate_workspace(
            &manifests,
            &Default::default(),
            &after,
            &patches,
            locksmith::ValidateOptions::default(),
            |_| Ok(None),
        )
        .unwrap();
    fs::write(
        final_dir.join("pnpm-lock.yaml"),
        merged.to_yaml(locksmith::FormatOptions::default()).unwrap(),
    )
    .unwrap();
    install(&final_dir, &store, true);
}

#[test]
#[ignore = "requires PNPM_BIN, local workspace only"]
fn recorded_catalog_links_survive_a_new_workspace_candidate_and_repair() {
    use locksmith::{MergeContext, MergeTarget, RepairContext, merge, repair};
    use std::collections::BTreeMap;

    if super::pnpm_version() < &(12, 26, 0).into() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let store = dir.join("store");
    let path = dir.join("pnpm-lock.yaml");
    let raw = json!({"packages":["packages/*"],"catalog":{"choice":"workspace:lib@^1"}});
    let config = cfg(&raw);
    let manifest = json!({"name":"app","private":true,"dependencies":{"choice":"catalog:"}});
    fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
    fs::write(dir.join("pnpm-workspace.yaml"), raw.to_string()).unwrap();
    let mut manifests = BTreeMap::from([(".".into(), manifest)]);
    for (id, version) in [("packages/a", "1.0.0"), ("packages/b", "1.2.0")] {
        let member = json!({"name":"lib","version":version});
        fs::create_dir_all(dir.join(id)).unwrap();
        fs::write(dir.join(id).join("package.json"), member.to_string()).unwrap();
        manifests.insert(id.into(), member);
        install(dir, &store, false);
    }
    let original = fs::read_to_string(&path).unwrap();
    let input = Lockfile::parse(&original).unwrap();
    let doc = input.project().unwrap();
    assert_eq!(
        doc["importers"]["."]["dependencies"]["choice"]["version"],
        "link:packages/a"
    );
    // A plausible member version is not the header a frozen install checks.
    let text = original.replace("version: workspace:lib@^1", "version: 1.0.0");
    assert_ne!(text, original);
    fs::write(&path, &text).unwrap();
    let bad = super::run_install(dir, &store, true);
    assert!(
        !bad.status.success(),
        "pnpm accepted a member version in the catalog"
    );
    let lock = Lockfile::parse(&text).unwrap();
    let patches = BTreeMap::new();
    assert!(
        lock.validate_workspace(
            &manifests,
            &Default::default(),
            &config,
            &patches,
            Default::default(),
            |_| Ok(None)
        )
        .is_err()
    );
    for output in [
        repair(
            &text,
            &RepairContext {
                manifests: &manifests,
                configuration: &config,
                patches: &patches,
                parents: &[],
                registry: None,
                no_orphans: false,
            },
        ),
        merge(
            &lock,
            &lock,
            &lock,
            Some(&MergeContext {
                target: MergeTarget::Ours,
                manifests: &manifests,
                configurations: [&config; 3],
                configuration: &config,
                patches: &patches,
                registry: None,
            }),
        ),
    ] {
        let output = output.unwrap();
        assert_eq!(
            output.project().unwrap()["importers"],
            input.project().unwrap()["importers"]
        );
        let rendered = output.to_yaml(Default::default()).unwrap();
        assert_eq!(rendered, original);
        fs::write(&path, rendered).unwrap();
        install(dir, &store, true);
    }
}

#[test]
#[ignore = "requires PNPM_BIN, local workspace only"]
fn workspace_range_grammar_matches_native_runner() {
    use std::{collections::BTreeMap, env, process::Command};
    let runner = super::pnpm_version();
    let strict = runner >= &(12, 22, 0).into();
    let legacy = runner.major() < 12 || strict;
    let shorthand = (runner.major() == 11 && runner >= &(11, 1, 0).into()) || strict;
    let nonsemver_fresh = match runner.major() {
        11 => runner >= &(11, 28, 0).into(),
        12 => runner >= &(12, 7, 0).into(),
        _ => false,
    };
    let nonsemver_frozen = match runner.major() {
        11 => runner >= &(11, 28, 12).into(),
        12 => runner >= &(12, 19, 0).into(),
        _ => false,
    };
    let mut cases = vec![
        ("1.2.0", "workspace:> =1.0.0", legacy, legacy),
        ("1.2.0", "> =1.0.0", legacy, legacy),
        ("1.2.0", "npm:> =1.0.0", shorthand, shorthand),
        ("1.2.0", "workspace:^1", true, true),
        ("1.2.0", "workspace:next", true, true),
        ("1", "workspace:1", nonsemver_fresh, nonsemver_frozen),
        ("1", "workspace:*", nonsemver_fresh, nonsemver_frozen),
        (
            "1",
            "workspace:2",
            nonsemver_fresh && runner.major() == 11,
            false,
        ),
        ("1", "workspace:next", nonsemver_fresh, nonsemver_frozen),
    ];
    if runner.major() == 12 && runner >= &(12, 30, 0).into() {
        cases.extend([
            ("1.2.0-beta.1", "workspace:x", true, false),
            ("1.2.0-beta.1", "workspace:*", true, true),
            ("daily", "workspace:x", true, false),
            ("x", "workspace:x", true, true),
            ("1.2.0-beta.1", "x", true, false),
            ("1.2.0-beta.1", "*", true, true),
            ("daily", "x", true, false),
            ("x", "x", true, true),
        ]);
    }
    for (leaf_version, specifier, expected, frozen_expected) in cases {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let leaf = json!({"name":"leaf","version":leaf_version});
        let manifest = json!({"name":"fixture","version":"1.0.0","private":true,
            "dependencies":{"leaf":specifier}});
        let raw = json!({"packages":["packages/*"],"linkWorkspacePackages":true});
        fs::create_dir_all(dir.join("packages/leaf")).unwrap();
        fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
        fs::write(dir.join("packages/leaf/package.json"), leaf.to_string()).unwrap();
        fs::write(dir.join("pnpm-workspace.yaml"), raw.to_string()).unwrap();
        if runner.major() == 9 {
            // pnpm 9 reads this setting from .npmrc rather than workspace YAML.
            fs::write(dir.join(".npmrc"), "link-workspace-packages=true\n").unwrap();
        }
        let run = |frozen| {
            let mut command = Command::new(env::var_os("PNPM_BIN").unwrap());
            command
                .current_dir(dir)
                .env("CI", "true")
                .env("NO_UPDATE_NOTIFIER", "1")
                .env("XDG_RUNTIME_DIR", dir)
                .env("TMPDIR", dir)
                .env("XDG_CACHE_HOME", dir.join("cache"))
                .args([
                    "install",
                    "--offline",
                    "--lockfile-only",
                    "--ignore-scripts",
                    "--config.manage-package-manager-versions=false",
                    "--store-dir",
                ])
                .arg(dir.join("store"));
            if frozen {
                command.arg("--frozen-lockfile");
            }
            command.output().unwrap()
        };
        let fresh = run(false);
        assert_eq!(
            fresh.status.success(),
            expected,
            "{runner}, {specifier}: {}\n{}",
            String::from_utf8_lossy(&fresh.stdout),
            String::from_utf8_lossy(&fresh.stderr)
        );
        if !expected {
            continue;
        }
        let frozen = run(true);
        assert_eq!(
            frozen.status.success(),
            frozen_expected,
            "{runner}, {specifier}: {}\n{}",
            String::from_utf8_lossy(&frozen.stdout),
            String::from_utf8_lossy(&frozen.stderr)
        );
        let text = fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap();
        let lock = Lockfile::parse(&text).unwrap();
        assert_eq!(
            lock.project().unwrap()["importers"]["."]["dependencies"]["leaf"]["version"],
            "link:packages/leaf"
        );
        let validation = lock.validate_workspace(
            &BTreeMap::from([(".".into(), manifest), ("packages/leaf".into(), leaf)]),
            &Default::default(),
            &cfg(&raw),
            &Default::default(),
            locksmith::ValidateOptions::default(),
            |_| Ok(None),
        );
        assert_eq!(
            validation.is_ok(),
            frozen_expected,
            "{runner}, {specifier}: {validation:?}"
        );
    }
}
