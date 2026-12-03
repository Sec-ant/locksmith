use super::*;

#[test]
fn final_only_hook_checks_the_merged_lock_without_publication_witnesses() {
    for reject in [false, true] {
        let repo = Repo::new();
        let hook = if reject {
            "exports.hooks={afterAllResolved(){throw Error('final policy rejected merge')}}"
        } else {
            "exports.hooks={afterAllResolved(lock){return lock}}"
        };
        let digest = sha256_hook(hook);
        repo.write(".pnpmfile.cjs", hook);
        record_hook_checksum(&repo, &digest);
        repo.commit("final lock policy");
        repo.git(&["branch", "-f", "topic", "HEAD"]);
        repo.branches(|r, _| record_hook_checksum(r, &digest));
        let merged = repo.cmd("git", &["merge", "--no-commit", "topic"]);
        assert_eq!(merged.status.success(), !reject, "{}", report(&merged));
        if reject {
            assert!(
                report(&merged).contains("final policy rejected merge"),
                "{}",
                report(&merged)
            );
        } else {
            assert_both(graph(repo.git(&["show", ":pnpm-lock.yaml"]).as_bytes()));
        }
    }
}

#[test]
fn git_driver_merges_independent_changes_with_a_verified_identity_hook() {
    let hook = "module.exports = { hooks: { readPackage(pkg) { return pkg } } };\n";
    // This is the checksum written by pnpm for the complete module above.
    let digest = "sha256-vo6s4hvCrng+nEeHd4VIGWjq13QkjXvZZ26v4bPPZv4=";
    for (recorded, local_hook, global_hook, success) in [
        (digest, true, false, true),
        ("stale", true, false, false),
        (digest, true, true, false),
        (digest, false, false, false),
    ] {
        let repo = Repo::new();
        if local_hook {
            repo.write(".pnpmfile.cjs", hook);
        }
        if global_hook {
            repo.write(".npmrc", "global-pnpmfile=global.cjs\n");
            repo.write(
                "global.cjs",
                "module.exports = require('./transforms.cjs');\n",
            );
            repo.write(
                "transforms.cjs",
                "module.exports = {hooks:{readPackage(p){return p}}};\n",
            );
        }
        record_hook_checksum(&repo, recorded);
        repo.commit("record repository hook");
        repo.git(&["branch", "-f", "topic", "HEAD"]);
        repo.branches(|r, side| {
            r.write(&format!("src/{side}.ts"), "export {};\n");
            record_hook_checksum(r, recorded);
        });
        let merged = repo.cmd("git", &["merge", "--no-commit", "topic"]);
        assert_eq!(merged.status.success(), success, "{}", report(&merged));
        if success {
            assert_both(graph(repo.git(&["show", ":pnpm-lock.yaml"]).as_bytes()));
        } else {
            assert!(
                report(&merged).contains("effective workspace declarations"),
                "{}",
                report(&merged)
            );
        }
    }
}

#[test]
fn git_driver_keeps_conflict_when_a_hook_can_observe_both_branches() {
    for input in [
        "apps/web/package.json",
        "package.json",
        "versions.json",
        "symlink",
    ] {
        if input == "symlink" && !cfg!(unix) {
            continue;
        }
        let repo = Repo::new();
        let original = repo.git(&["show", "HEAD:apps/web/package.json"]);
        let manifest = original.replace("\n}\n", ",\n  \"version\": \"1.0.0\"\n}\n");
        repo.write("apps/web/package.json", &manifest);
        let source = match input {
            "versions.json" => "require('./versions.json').version",
            "package.json" => "require('./package.json').version",
            _ => "p.version",
        };
        if input == "symlink" {
            #[cfg(unix)]
            {
                let path = repo.0.path().join("apps/web/package.json");
                repo.write("manifest-store/package.json", &manifest);
                fs::remove_file(&path).unwrap();
                std::os::unix::fs::symlink("../../manifest-store/package.json", path).unwrap();
            }
        }
        let hook = format!(
            "module.exports={{hooks:{{readPackage(p){{if(p.name==='web' && {source}==='2.0.0' && p.dependencies.left==='2.0.0') p.dependencies.extra='1.0.0';return p}}}}}};\n"
        );
        repo.write(".pnpmfile.cjs", &hook);
        let checksum = match source {
            "require('./versions.json').version" => {
                "sha256-J7CuT+Ji+Nt0u1/QvW5tahDkq9OCdM6/lZmKMaOukM8="
            }
            "require('./package.json').version" => {
                "sha256-qv8Zsk2dNkSbWhae5xaELIxGrvfltVLBhLMcsh+GcdU="
            }
            _ => "sha256-m98TZkZWzcmCOGgsWR5sV1zmjDeAX3uRLKACTAEQnv4=",
        };
        let changed = if input == "symlink" {
            "apps/web/package.json"
        } else {
            input
        };
        if changed != "apps/web/package.json" {
            repo.write(
                changed,
                r#"{"version":"1.0.0","packageManager":"pnpm@10.34.9"}"#,
            );
        }
        record_hook_checksum(&repo, checksum);
        repo.commit("workspace before either input changed");
        repo.git(&["branch", "-f", "topic", "HEAD"]);
        let contents = fs::read_to_string(repo.0.path().join(changed)).unwrap();
        repo.write(
            changed,
            &contents
                .replace(r#""version": "1.0.0""#, r#""version": "2.0.0""#)
                .replace(r#""version":"1.0.0""#, r#""version":"2.0.0""#),
        );
        pin_right(&repo, "1.1.0");
        repo.commit("change the other hook input");
        repo.git(&["switch", "topic"]);
        repo.side("ours");
        repo.write(
            "apps/web/package.json",
            &manifest.replace(r#""left": "1.0.0""#, r#""left": "2.0.0""#),
        );
        record_hook_checksum(&repo, checksum);
        repo.commit("upgrade the dependency");
        repo.git(&["switch", "main"]);
        let out = repo.cmd("git", &["merge", "--no-commit", "topic"]);
        assert_eq!(out.status.code(), Some(1), "{input}: {}", report(&out));
        assert!(
            report(&out).contains("dependencies / extra"),
            "{input}: {}",
            report(&out)
        );
        assert_eq!(
            repo.git(&["ls-files", "-u", "--", "pnpm-lock.yaml"])
                .lines()
                .count(),
            3
        );
    }
}

#[test]
fn git_driver_requires_checkout_independent_publication_transforms_across_edits() {
    use base64::Engine;
    use sha2::{Digest, Sha256};

    // These callbacks behave identically on the workspace projects. Only the
    // manifest-only policies can witness publications across checkouts.
    let mut many_rules = String::from("const pin = p => {");
    for id in 0..512 {
        many_rules.push_str(&format!(
            "if (p.name === 'package-{id}') {{ p.dependencies.child = '2.0.0' }}\n"
        ));
    }
    many_rules.push_str("return p.dependencies.child || '1.0.0' };");
    let hooks = [
        (many_rules.as_str(), "pin(p)", true),
        (
            "const pin = v => v.startsWith('2.') ? '2.0.0' : '1.0.0';",
            "pin(p.version)",
            true,
        ),
        (
            "const pin = () => require('./choice.json').v;",
            "pin()",
            false,
        ),
        (
            "let count = 0; const pin = () => String(++count);",
            "pin()",
            false,
        ),
    ];
    for (helper, value, reusable) in hooks {
        let repo = Repo::new();
        let hook = format!(
            "{helper}\nexports.hooks = {{ readPackage(p) {{ if (p.name === 'widget') p.dependencies.child = {value}; return p }} }}"
        );
        let digest = format!(
            "sha256-{}",
            base64::engine::general_purpose::STANDARD.encode(Sha256::digest(&hook))
        );
        repo.write(".pnpmfile.cjs", &hook);
        repo.write("choice.json", r#"{"v":"1.0.0"}"#);
        record_hook_checksum(&repo, &digest);
        repo.commit("record publication policy");
        repo.git(&["branch", "-f", "topic", "HEAD"]);
        repo.branches(|repo, side| {
            repo.write(&format!("src/{side}.ts"), "export {}");
            if side == "ours" {
                repo.write("choice.json", r#"{"v":"2.0.0"}"#);
            }
            record_hook_checksum(repo, &digest);
        });
        let merge = repo.cmd("git", &["merge", "--no-commit", "topic"]);
        assert_eq!(
            merge.status.success(),
            reusable,
            "{helper}: {}",
            report(&merge)
        );
        if reusable {
            assert_both(graph(repo.git(&["show", ":pnpm-lock.yaml"]).as_bytes()));
        } else {
            assert!(
                report(&merge).contains("verified package records"),
                "{}",
                report(&merge)
            );
        }
    }
}

#[test]
fn git_repair_uses_an_explicit_parent_with_a_verified_identity_hook() {
    let repo = Repo::new();
    let hook = "module.exports={hooks:{readPackage(pkg){return pkg}}}";
    let checksum = sha256_hook(hook);
    let manifest =
        json!({"name":"app","packageManager":"pnpm@10.33.2","dependencies":{"widget":"1.0.0"}});
    repo.write(".pnpmfile.cjs", hook);
    repo.write("pnpm-workspace.yaml", "packages: []\n");
    repo.write("package.json", &manifest.to_string());
    let mut lock = json!({"lockfileVersion":"9.0","pnpmfileChecksum":checksum,
        "importers":{".":{"dependencies":{"widget":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "packages":{"widget@1.0.0":{"resolution":{}},"child@1.0.0":{"resolution":{}}},
        "snapshots":{"widget@1.0.0":{"dependencies":{"child":"1.0.0"}},"child@1.0.0":{}}});
    let parent = lock.to_string();
    let snapshot = lock["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("widget@1.0.0")
        .unwrap();
    repo.write("pnpm-lock.yaml", &lock.to_string());
    repo.commit("record the incomplete graph");
    let external = repo.git(&["rev-parse", "HEAD"]);
    repo.write("pnpm-lock.yaml", &parent);
    repo.commit("record the complete graph");
    repo.write("pnpm-lock.yaml", &lock.to_string());
    repo.commit("drop the snapshot");

    let digest = json!({"pnpmfileChecksum":checksum});
    for (revision, parent_config, accepted) in [
        (
            external.trim(),
            json!({"pnpmfileChecksum":{".pnpmfile.cjs":hook}}),
            true,
        ),
        (external.trim(), digest.clone(), false),
        ("HEAD", digest.clone(), true),
    ] {
        repo.write(
            "context.json",
            &json!({"manifests":{".":manifest},"configuration":digest,
            "parents":[{"yaml":parent,"configuration":parent_config}]})
            .to_string(),
        );
        let out = repo.cmd(CLI, &["repair", revision, "--context", "context.json"]);
        assert_eq!(out.status.success(), accepted, "{}", report(&out));
        if accepted {
            assert_eq!(graph(&out.stdout)["snapshots"]["widget@1.0.0"], snapshot);
        } else {
            assert!(out.stdout.is_empty());
        }
    }

    // A merge can have distinct Git parents with identical hook and lock inputs.
    let empty = json!({"lockfileVersion":"9.0","pnpmfileChecksum":checksum,"importers":{".":{}}});
    let mut explicit = json!({"manifests":{".":manifest},"configuration":digest,
        "parents":[{"yaml":parent,"configuration":digest},
            {"yaml":empty.to_string(),"configuration":{"pnpmfileChecksum":{".pnpmfile.cjs":hook}}}]});
    for different in [false, true] {
        repo.write("pnpm-lock.yaml", &parent);
        if different {
            repo.write(
                "pnpm-workspace.yaml",
                "packages: []\ncatalog: {unused: ^1}\n",
            );
        }
        repo.git(&["add", "pnpm-lock.yaml", "pnpm-workspace.yaml"]);
        let tree = repo.git(&["write-tree"]);
        let sibling = repo.git(&[
            "commit-tree",
            tree.trim(),
            "-p",
            external.trim(),
            "-m",
            "second parent",
        ]);
        repo.git(&[
            "restore",
            "--source=HEAD",
            "--staged",
            "--worktree",
            "pnpm-workspace.yaml",
        ]);
        lock["importers"]["."] = json!({});
        repo.write("pnpm-lock.yaml", &lock.to_string());
        repo.git(&["add", "pnpm-lock.yaml"]);
        let damaged = repo.git(&["write-tree"]);
        let merge = repo.git(&[
            "commit-tree",
            damaged.trim(),
            "-p",
            "HEAD^",
            "-p",
            sibling.trim(),
            "-m",
            "lost importer pin",
        ]);
        repo.write("context.json", &explicit.to_string());
        let out = repo.cmd(CLI, &["repair", merge.trim(), "--context", "context.json"]);
        assert!(out.status.success(), "{}", report(&out));
        assert_eq!(graph(&out.stdout)["snapshots"]["widget@1.0.0"], snapshot);
        if !different {
            let mut unavailable = empty.clone();
            unavailable
                .as_object_mut()
                .unwrap()
                .remove("pnpmfileChecksum");
            let absent = json!({"yaml":unavailable.to_string()});
            for gaps in [1, 2] {
                let mut ctx = explicit.clone();
                let mut parents = vec![absent.clone(); gaps];
                parents.push(explicit["parents"][0].clone());
                ctx["parents"] = json!(parents);
                repo.write("context.json", &ctx.to_string());
                let out = repo.cmd(CLI, &["repair", merge.trim(), "--context", "context.json"]);
                if gaps == 1 {
                    assert!(out.status.success(), "{}", report(&out));
                    assert_eq!(graph(&out.stdout)["snapshots"]["widget@1.0.0"], snapshot);
                } else {
                    assert!(
                        !out.status.success()
                            && out.stdout.is_empty()
                            && report(&out).contains("two-parent merge"),
                        "{}",
                        report(&out)
                    );
                }
            }
        }
        if different {
            explicit["parents"][0]["configuration"]["catalog"] = json!({"third":"^1"});
            repo.write("context.json", &explicit.to_string());
            let out = repo.cmd(CLI, &["repair", merge.trim(), "--context", "context.json"]);
            assert!(
                !out.status.success()
                    && out.stdout.is_empty()
                    && report(&out).contains("different Git configurations"),
                "{}",
                report(&out)
            );
        }
    }
}

#[test]
fn repair_can_reuse_transformed_parent_records_across_unrelated_edits() {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    let repo = Repo::new();
    let hook = r#"
const path = require('node:path')
const choose = value => value.startsWith('2.') ? 'two' : 'one'
function preResolution(options) {
  const normalize = dir => path.resolve(dir).replace(/[/\\]+$/, '')
  if (normalize(options.lockfileDir) !== normalize(process.cwd())) throw new Error('wrong directory')
}
function readPackage(manifest) {
  if (manifest.name === 'widget') {
    delete manifest.dependencies.unused
    manifest.dependencies[ 'child' ] = choose(manifest.version) === 'one' ? '1.0.0' : '2.0.0'
  }
  return manifest
}
module.exports = {hooks: {readPackage, preResolution}}
"#;
    let checksum = format!(
        "sha256-{}",
        base64::engine::general_purpose::STANDARD.encode(Sha256::digest(hook))
    );
    let manifest =
        json!({"name":"app","packageManager":"pnpm@10.33.2","dependencies":{"widget":"1.0.0"}});
    repo.write("package.json", &manifest.to_string());
    repo.write(".pnpmfile.cjs", hook);
    repo.write("pnpm-workspace.yaml", "packages: []\n");
    let mut lock = json!({
        "lockfileVersion":"9.0","pnpmfileChecksum":checksum,
        "importers":{".":{"dependencies":{"widget":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "packages":{"widget@1.0.0":{"resolution":{}},"child@1.0.0":{"resolution":{}}},
        "snapshots":{"widget@1.0.0":{"dependencies":{"child":"1.0.0"}},"child@1.0.0":{}}
    });
    let parent_yaml = lock.to_string();
    repo.write("pnpm-lock.yaml", &parent_yaml);
    repo.commit("record transformed publication");
    lock["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("widget@1.0.0");
    repo.write("pnpm-lock.yaml", &lock.to_string());
    repo.write("app.ts", "export const ready = true");
    repo.commit("drop a snapshot while editing application code");
    repo.write(
        "context.json",
        &json!({"manifests":{".":manifest},"configuration":{"pnpmfileChecksum":checksum}})
            .to_string(),
    );
    for args in [
        vec!["repair", "HEAD"],
        vec!["repair", "HEAD", "--context", "context.json"],
    ] {
        let out = repo.cmd(CLI, &args);
        assert!(out.status.success(), "{}", report(&out));
        assert_eq!(
            graph(&out.stdout)["snapshots"]["widget@1.0.0"]["dependencies"],
            json!({"child":"1.0.0"})
        );
    }
    let matching = json!({"pnpmfileChecksum":checksum});
    repo.write(
        "context.json",
        &json!({"manifests":{".":manifest},"configuration":matching,
            "parents":[{"yaml":parent_yaml,"configuration":matching}]})
        .to_string(),
    );
    let repaired = repo.cmd(CLI, &["repair", "HEAD", "--context", "context.json"]);
    assert!(repaired.status.success(), "{}", report(&repaired));
    assert_eq!(
        graph(&repaired.stdout)["snapshots"]["widget@1.0.0"]["dependencies"],
        json!({"child":"1.0.0"})
    );

    // The parent used the default peer policy. An explicit context must not
    // relabel its snapshots with the target revision's different policy.
    repo.git(&["switch", "-c", "different-peer-policy", "HEAD^"]);
    repo.write("pnpm-lock.yaml", &lock.to_string());
    repo.write(
        "pnpm-workspace.yaml",
        "packages: []\ndedupePeerDependents: false\n",
    );
    repo.commit("change peer policy and drop the snapshot");
    let settings = json!({"pnpmfileChecksum":checksum,"dedupePeerDependents":false});
    let explicit = json!({"manifests":{".":manifest}, "configuration":settings,
        "parents":[{"yaml":parent_yaml, "configuration":settings}]});
    repo.write("context.json", &explicit.to_string());
    let rejected = repo.cmd(CLI, &["repair", "HEAD", "--context", "context.json"]);
    assert!(
        !rejected.status.success() && rejected.stdout.is_empty(),
        "{}",
        report(&rejected)
    );
}

#[test]
fn git_repair_context_matches_effective_extension_inputs() {
    // Recorded by pnpm 10 and 12 with these two extension rules.
    let extension_checksum = "sha256-0HiZYzM/BYV0DbAOGcsI9LFnGaL/lcWvahdwmrTUvF8=";
    let extensions = json!({
        "widget":{"dependencies":{"z":"^1","a":"^2"},"peerDependenciesMeta":{"host":{"optional":true}}},
        "widget@1":{"dependencies":{"z":"^3"}}
    });
    let reversed_rules = json!({"widget@1":extensions["widget@1"], "widget":extensions["widget"]});
    let mut reordered_deps = extensions.clone();
    reordered_deps["widget"]["dependencies"] = json!({"a":"^2","z":"^1"});
    let mut reordered_groups = extensions.clone();
    reordered_groups["widget"] = json!({"peerDependenciesMeta":extensions["widget"]["peerDependenciesMeta"],"dependencies":extensions["widget"]["dependencies"]});
    let repo = Repo::new();
    let hook = "module.exports={hooks:{readPackage(p){return p}}}";
    let checksum = sha256_hook(hook);
    repo.write("hook.cjs", hook);
    let check = |version: &str, stored: Option<&Value>, cases: &[(Option<&Value>, bool)]| {
        let manifest = json!({"private":true,"packageManager":format!("pnpm@{version}")});
        let mut settings = json!({"packages":[],"pnpmfile":"hook.cjs","pmOnFail":"ignore"});
        if let Some(rules) = stored {
            settings["packageExtensions"] = rules.clone();
        }
        let mut lock =
            json!({"lockfileVersion":"9.0","pnpmfileChecksum":checksum,"importers":{".":{}}});
        if stored.is_some_and(|rules| !rules.as_object().unwrap().is_empty()) {
            lock["packageExtensionsChecksum"] = json!(extension_checksum);
        }
        repo.write("package.json", &manifest.to_string());
        repo.write("pnpm-workspace.yaml", &settings.to_string());
        repo.write("pnpm-lock.yaml", &lock.to_string());
        repo.commit("workspace extension inputs");
        for &(supplied, matches) in cases {
            settings
                .as_object_mut()
                .unwrap()
                .remove("packageExtensions");
            if let Some(rules) = supplied {
                settings["packageExtensions"] = rules.clone();
            }
            settings["pnpmfileChecksum"] = json!(checksum);
            repo.write(
                "context.json",
                &json!({"configuration":settings,"manifests":{".":manifest}}).to_string(),
            );
            let result = repo.cmd(CLI, &["repair", "HEAD", "--context", "context.json"]);
            assert_eq!(
                result.status.success(),
                matches,
                "{version} {supplied:?}: {}",
                report(&result)
            );
            if !matches {
                assert!(
                    result.stdout.is_empty()
                        && String::from_utf8_lossy(&result.stderr)
                            .contains("pnpmfile configuration")
                );
            }
        }
    };
    check(
        "10.33.0",
        None,
        &[(Some(&json!({})), true), (Some(&extensions), false)],
    );
    check("10.33.0", Some(&json!({})), &[(None, true)]);
    check(
        "10.33.0",
        Some(&extensions),
        &[
            (None, false),
            (Some(&reordered_groups), true),
            (Some(&reordered_deps), false),
        ],
    );
    check(
        "12.15.0",
        Some(&extensions),
        &[
            (Some(&reordered_deps), true),
            (Some(&reversed_rules), false),
        ],
    );

    // A hook can copy a range from the extended manifest. Reordering these rules
    // changes both z and the hook-added child from ^1 to ^3 at widget@1.0.0.
    let hook = "module.exports={hooks:{readPackage(p){if(p.name==='widget')p.dependencies.child=p.dependencies.z;return p}}}";
    let checksum = sha256_hook(hook);
    repo.write("hook.cjs", hook);
    let manifest =
        json!({"name":"app","packageManager":"pnpm@10.33.0","dependencies":{"widget":"1.0.0"}});
    repo.write("package.json", &manifest.to_string());
    let mut settings = json!({"packages":[],"pnpmfile":"hook.cjs","packageExtensions":extensions});
    repo.write("pnpm-workspace.yaml", &settings.to_string());
    let mut lock = json!({"lockfileVersion":"9.0","pnpmfileChecksum":checksum,
        "packageExtensionsChecksum":extension_checksum,
        "importers":{".":{"dependencies":{"widget":{"specifier":"1.0.0","version":"1.0.0"}}}}});
    for key in ["widget@1.0.0", "z@1.0.0", "a@2.0.0", "child@1.0.0"] {
        lock["packages"][key] = json!({"resolution":{}});
        lock["snapshots"][key] = json!({});
    }
    lock["snapshots"]["widget@1.0.0"] =
        json!({"dependencies":{"a":"2.0.0","z":"1.0.0","child":"1.0.0"}});
    let parent = lock.to_string();
    repo.write("pnpm-lock.yaml", &parent);
    repo.commit("record the original extended publication");
    lock["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("widget@1.0.0");
    settings["packageExtensions"] = reversed_rules;
    repo.write("pnpm-workspace.yaml", &settings.to_string());
    repo.write("pnpm-lock.yaml", &lock.to_string());
    repo.commit("reorder overlapping extension rules and drop the snapshot");
    settings["pnpmfileChecksum"] = json!(checksum);
    repo.write(
        "context.json",
        &json!({"configuration":settings,"manifests":{".":manifest},
        "parents":[{"yaml":parent,"configuration":settings}]})
        .to_string(),
    );
    for args in [
        vec!["repair", "HEAD"],
        vec!["repair", "HEAD", "--context", "context.json"],
    ] {
        let result = repo.cmd(CLI, &args);
        assert!(
            !result.status.success() && result.stdout.is_empty(),
            "{}",
            report(&result)
        );
    }
}

#[test]
fn repair_only_recovers_a_hook_processed_snapshot_from_matching_git_inputs() {
    let repo = Repo::new();
    let hook = "module.exports={hooks:{readPackage(p){if(p.name==='widget')p.dependencies.child=require('./choice.json').v;return p}}};\n";
    let checksum = "sha256-cM+tJM8QGDCCpqZUY4stQxv9hClBcRUat6PSjgNA8s0=";
    // Changing the file read by the hook leaves the recorded checksum intact.
    let cfg = json!({"packages":[],"pnpmfile":"external.cjs"});
    let manifest =
        json!({"name":"root","packageManager":"pnpm@10.33.2","dependencies":{"widget":"1.0.0"}});
    repo.write("ws/external.cjs", hook);
    repo.write("ws/choice.json", r#"{"v":"1.0.0"}"#);
    repo.write("ws/package.json", &manifest.to_string());
    repo.write("ws/pnpm-workspace.yaml", &cfg.to_string());
    let mut lock = json!({
        "lockfileVersion":"9.0","pnpmfileChecksum":checksum,
        "importers":{".":{"dependencies":{"widget":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "packages":{"widget@1.0.0":{"resolution":{"integrity":"sha512-widget"}},"child@1.0.0":{"resolution":{"integrity":"sha512-child"}}},
        "snapshots":{"widget@1.0.0":{"dependencies":{"child":"1.0.0"}},"child@1.0.0":{}}
    });
    let parent_yaml = lock.to_string();
    repo.write("ws/pnpm-lock.yaml", &lock.to_string());
    repo.commit("complete parent snapshot");
    repo.git(&["branch", "-f", "topic", "HEAD"]);
    lock["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("widget@1.0.0");
    for (branch, changed) in [("main", false), ("topic", true)] {
        repo.git(&["switch", branch]);
        if changed {
            repo.write("ws/choice.json", r#"{"v":"2.0.0"}"#);
        }
        repo.write("ws/pnpm-lock.yaml", &lock.to_string());
        repo.commit("missing widget snapshot");
        let dir = tempfile::tempdir().unwrap();
        let ctx = dir.path().join("effective.json");
        fs::write(&ctx, json!({"manifests":{".":manifest},"configuration":{"packages":[],"pnpmfile":"external.cjs","pnpmfileChecksum":checksum}}).to_string()).unwrap();
        let explicit = dir.path().join("explicit.json");
        let mut with_parent: Value = serde_json::from_slice(&fs::read(&ctx).unwrap()).unwrap();
        with_parent["parents"] =
            json!([{"yaml":parent_yaml,"configuration":with_parent["configuration"]}]);
        fs::write(&explicit, with_parent.to_string()).unwrap();
        let digest_only = dir.path().join("digest.json");
        with_parent["configuration"]
            .as_object_mut()
            .unwrap()
            .remove("pnpmfile");
        with_parent["parents"][0]["configuration"]
            .as_object_mut()
            .unwrap()
            .remove("pnpmfile");
        fs::write(&digest_only, with_parent.to_string()).unwrap();
        for args in [
            vec!["-C", "ws", "repair", "HEAD"],
            vec![
                "-C",
                "ws",
                "repair",
                "HEAD",
                "--context",
                ctx.to_str().unwrap(),
            ],
            vec![
                "-C",
                "ws",
                "repair",
                "HEAD",
                "--context",
                explicit.to_str().unwrap(),
            ],
            vec![
                "-C",
                "ws",
                "repair",
                "HEAD",
                "--context",
                digest_only.to_str().unwrap(),
            ],
        ] {
            let result = repo.cmd(CLI, &args);
            if changed {
                assert_eq!(result.status.code(), Some(1), "{}", report(&result));
                assert!(result.stdout.is_empty());
            } else {
                assert!(result.status.success(), "{}", report(&result));
                assert_eq!(
                    graph(&result.stdout)["snapshots"]["widget@1.0.0"]["dependencies"]["child"],
                    "1.0.0"
                );
            }
        }
        let standalone = repo.cmd(
            CLI,
            &[
                "repair",
                "ws/pnpm-lock.yaml",
                "--context",
                explicit.to_str().unwrap(),
            ],
        );
        assert_eq!(standalone.status.code(), Some(1), "{}", report(&standalone));
        assert!(standalone.stdout.is_empty());
    }
}

#[test]
fn repair_with_context_reuses_merge_recovery_workspace_root_and_commit_npmrc() {
    for rootless in [false, true] {
        check_merge_snapshot_recovery(rootless);
    }
    // 2. --context honors --workspace-root when loading parent commit configs with ../ hooks.
    let sub_repo = Repo::new();
    sub_repo.write("shared.cjs", "module.exports = { hooks: {} };\n");
    sub_repo.write(
        "sub/package.json",
        r#"{"private":true,"packageManager":"pnpm@10.34.9"}"#,
    );
    sub_repo.write(
        "sub/pnpm-workspace.yaml",
        "packages: []\npnpmfile: '../shared.cjs'\n",
    );
    let good_lock = json!({
        "lockfileVersion": "9.0",
        "pnpmfileChecksum": "sha256-dS522kUCN9FHUHk8JODaJjlMeNKVaNv8hwk1JhcGjEY=",
        "importers": {
            ".": {
                "dependencies": {
                    "left": {"specifier": "1.0.0", "version": "1.0.0"}
                }
            }
        },
        "packages": {
            "left@1.0.0": {"resolution": {"integrity": "sha512-left"}}
        },
        "snapshots": {
            "left@1.0.0": {}
        }
    });
    sub_repo.write("sub/pnpm-lock.yaml", &good_lock.to_string());
    sub_repo.commit("parent with intact snapshot and parent-relative pnpmfile");

    let mut missing_snap = good_lock.clone();
    missing_snap["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("left@1.0.0");
    sub_repo.write("sub/pnpm-lock.yaml", &missing_snap.to_string());
    sub_repo.commit("drop snapshot in child commit");

    let sub_ctx = json!({
        "manifests": {".": {"private": true, "packageManager": "pnpm@10.34.9", "dependencies": {"left": "1.0.0"}}},
        "configuration": {"pnpmfileChecksum": "sha256-dS522kUCN9FHUHk8JODaJjlMeNKVaNv8hwk1JhcGjEY="}
    });
    sub_repo.write("sub/ctx.json", &sub_ctx.to_string());
    let recovered_parent = sub_repo.cmd(
        CLI,
        &[
            "--workspace-root",
            "..",
            "-C",
            "sub",
            "repair",
            "HEAD",
            "--context",
            "ctx.json",
        ],
    );
    assert!(
        recovered_parent.status.success(),
        "{}",
        report(&recovered_parent)
    );
    assert_eq!(
        graph(&recovered_parent.stdout)["snapshots"],
        good_lock["snapshots"]
    );

    // 3. Git repair --context reads .npmrc from the target commit rather than uncommitted worktree .npmrc.
    let rc_repo = Repo::new();
    rc_repo.write("package.json", "{}");
    rc_repo.write(
        "pnpm-workspace.yaml",
        "packages: []\nconfigDependencies:\n  tool:\n    integrity: 1.0.0+sha512-fixture\n    tarball: https://private.example/tool/-/tool-1.0.0.tgz\n",
    );
    rc_repo.write(".npmrc", "registry=https://private.example\n");
    let boot = json!({
        "lockfileVersion": "9.0",
        "importers": {".": {"configDependencies": {"tool": {"specifier": "1.0.0", "version": "1.0.0"}}}},
        "packages": {"tool@1.0.0": {"resolution": {"integrity": "sha512-fixture"}}},
        "snapshots": {"tool@1.0.0": {}}
    });
    let rc_lock = format!("---\n{boot}\n---\nlockfileVersion: '9.0'\nimporters: {{.: {{}}}}\n");
    rc_repo.write("pnpm-lock.yaml", &rc_lock);
    rc_repo.commit("commit with private registry .npmrc");
    // Dirty the working tree .npmrc to a different registry; commit repair must ignore it.
    rc_repo.write(".npmrc", "registry=https://other.example\n");
    let rc_ctx = json!({
        "manifests": {".": {}},
        "configuration": {
            "configDependencies": {
                "tool": {
                    "integrity": "1.0.0+sha512-fixture",
                    "tarball": "https://private.example/tool/-/tool-1.0.0.tgz"
                }
            }
        }
    });
    rc_repo.write("rc-ctx.json", &rc_ctx.to_string());
    let rc_out = registry_command(rc_repo.0.path())
        .args(["repair", "HEAD", "--context", "rc-ctx.json"])
        .output()
        .unwrap();
    assert!(rc_out.status.success(), "{}", report(&rc_out));
    assert_eq!(rc_out.stdout, rc_lock.as_bytes());
}

#[test]
fn a_lock_only_commit_cannot_witness_external_or_lock_dependent_hooks() {
    let repo = Repo::new();
    repo.write("pnpm-workspace.yaml", "packages: []\n");
    repo.write(
        "package.json",
        r#"{"name":"root","packageManager":"pnpm@10.33.2","dependencies":{"widget":"1.0.0"}}"#,
    );
    for condition in [
        "process.env.NODE_ENV === 'production'",
        "require('fs').readFileSync('pnpm-lock.yaml','utf8').includes('marker')",
        "'toString' in p",
    ] {
        let hook = format!(
            "exports.hooks={{readPackage(p){{if(p.name==='widget' && ({condition})) p.dependencies.child='1.0.0';return p}}}}"
        );
        repo.write(".pnpmfile.cjs", &hook);
        let mut lock = json!({"lockfileVersion":"9.0","pnpmfileChecksum":sha256_hook(&hook),"importers":{".":{"dependencies":{"widget":{"specifier":"1.0.0","version":"1.0.0"}}}},"packages":{"widget@1.0.0":{"resolution":{}},"child@1.0.0":{"resolution":{}}},"snapshots":{"widget@1.0.0":{"dependencies":{"child":"1.0.0"}},"child@1.0.0":{}}});
        repo.write("pnpm-lock.yaml", &format!("# marker\n{}", lock));
        repo.commit("parent with a transformed publication");
        lock["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove("widget@1.0.0");
        repo.write("pnpm-lock.yaml", &lock.to_string());
        repo.commit("remove snapshot and marker");
        let result = repo.cmd(CLI, &["repair", "HEAD"]);
        assert!(
            !result.status.success() && result.stdout.is_empty(),
            "{condition}: {}",
            report(&result)
        );
    }
}

fn check_merge_snapshot_recovery(rootless: bool) {
    // 1. Merge-commit duplicate snapshot recovery works with --context.
    let repo = Repo::new();
    if rootless {
        repo.git(&["rm", "package.json"]);
    } else {
        repo.write("package.json", "{}");
    }
    let root = if rootless { "" } else { "  .: {}\n" };
    repo.write("pnpm-workspace.yaml", "packages: ['apps/*']\n");
    repo.write("apps/web/package.json", "{}");
    repo.write(
        "pnpm-lock.yaml",
        &format!("lockfileVersion: '9.0'\nimporters:\n{root}  apps/web: {{}}\n"),
    );
    repo.commit("start without widget");
    repo.git(&["branch", "-f", "topic", "HEAD"]);

    let snapshot =
        |version: &str| format!("  widget@1.0.0:\n    dependencies:\n      child: {version}\n");
    let make_lock = |snapshots: &str| {
        format!(
            "lockfileVersion: '9.0'\n\
importers:\n{root}  apps/web:\n    dependencies:\n      widget: {{specifier: 1.0.0, version: 1.0.0}}\n\
packages:\n  child@1.0.0: {{resolution: {{integrity: sha512-child-one}}}}\n  child@2.0.0: {{resolution: {{integrity: sha512-child-two}}}}\n  widget@1.0.0: {{resolution: {{integrity: sha512-widget}}}}\n\
snapshots:\n  child@1.0.0: {{}}\n  child@2.0.0: {{}}\n{snapshots}"
        )
    };
    let ours = snapshot("1.0.0");
    let theirs = snapshot("2.0.0");
    for (branch, snap) in [("main", &ours), ("topic", &theirs)] {
        repo.git(&["switch", branch]);
        repo.write(
            "apps/web/package.json",
            r#"{"dependencies":{"widget":"1.0.0"}}"#,
        );
        repo.write("pnpm-lock.yaml", &make_lock(snap));
        repo.commit(branch);
    }
    repo.git(&["switch", "main"]);
    repo.git(&["merge", "-s", "ours", "--no-commit", "topic"]);
    repo.write("pnpm-lock.yaml", &make_lock(&format!("{theirs}{ours}")));
    repo.commit("merge with conflicting duplicate snapshot");

    let mut merge_ctx = json!({
        "rootless": rootless,
        "manifests": {
            ".": {},
            "apps/web": {"dependencies": {"widget": "1.0.0"}}
        },
        "configuration": {}
    });
    if rootless {
        merge_ctx["manifests"].as_object_mut().unwrap().remove(".");
    }
    repo.write("merge-ctx.json", &merge_ctx.to_string());
    for args in [
        vec!["repair", "HEAD"],
        vec!["repair", "HEAD", "--context", "merge-ctx.json"],
    ] {
        let recovered = repo.cmd(CLI, &args);
        assert!(recovered.status.success(), "{}", report(&recovered));
        assert_eq!(recovered.stdout, make_lock(&ours).as_bytes());
    }
}
