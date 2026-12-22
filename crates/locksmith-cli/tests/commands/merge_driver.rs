use super::*;

mod implicit_peer_sources;
mod vite_plus_cycle;

#[test]
fn normal_merge_collects_the_cleanly_merged_manifest() {
    let r = Repo::new();
    r.branches(|_, _| {});
    let merge = r.cmd("git", &["merge", "--no-edit", "topic"]);
    assert!(merge.status.success(), "{}", report(&merge));
    assert_both(graph(r.git(&["show", "HEAD:pnpm-lock.yaml"]).as_bytes()));
}

#[test]
fn a_clean_text_merge_obeys_the_final_strict_peer_policy() {
    for strict in [false, true] {
        let repo = Repo::new();
        let settings = |strict| {
            format!("packages: ['apps/*']\npmOnFail: ignore\nstrictPeerDependencies: {strict}\n")
        };
        let write = |comment: &str, add_plugin| {
            let mut web = json!({"dependencies":{"host":"2.0.0"}});
            let mut lock = json!({
                "lockfileVersion":"9.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
                "importers":{".":{},"apps/web":{"dependencies":{"host":{"specifier":"2.0.0","version":"2.0.0"}}}},
                "packages":{"host@2.0.0":{"resolution":{"integrity":"sha512-host"}}},
                "snapshots":{"host@2.0.0":{}}
            });
            if add_plugin {
                web["dependencies"]["plugin"] = "1.0.0".into();
                lock["importers"]["apps/web"]["dependencies"]["plugin"] =
                    json!({"specifier":"1.0.0","version":"1.0.0(host@2.0.0)"});
                lock["packages"]["plugin@1.0.0"] = json!({"resolution":{"integrity":"sha512-plugin"},"peerDependencies":{"host":"^1"}});
                lock["snapshots"]["plugin@1.0.0(host@2.0.0)"] =
                    json!({"dependencies":{"host":"2.0.0"}});
            }
            repo.write("apps/web/package.json", &web.to_string());
            repo.write("pnpm-lock.yaml", &format!("# {comment}\n\n{lock:#}\n"));
        };
        repo.write("pnpm-workspace.yaml", &settings(false));
        write("base", false);
        let out = merge_workspace_edits(
            &repo,
            || {
                repo.write("pnpm-workspace.yaml", &settings(strict));
                write("main", false);
            },
            || write("base", true),
        );
        let unmerged = repo.git(&["ls-files", "-u", "--", "pnpm-lock.yaml"]);
        if strict {
            assert_eq!(out.status.code(), Some(1), "{}", report(&out));
            assert_eq!(unmerged.lines().count(), 3);
            assert!(
                report(&out).contains("requires host@^1"),
                "{}",
                report(&out)
            );
        } else {
            assert!(out.status.success(), "{}", report(&out));
            assert!(unmerged.is_empty());
            assert_eq!(
                graph(repo.git(&["show", ":pnpm-lock.yaml"]).as_bytes())["snapshots"]["plugin@1.0.0(host@2.0.0)"]
                    ["dependencies"]["host"],
                "2.0.0"
            );
        }
    }
}

#[test]
fn a_valid_text_merge_keeps_the_branch_pin_and_unrelated_edits() {
    let repo = Repo::new();
    let path = "pnpm-lock.yaml";
    let base = repo.git(&["show", "HEAD:pnpm-lock.yaml"]);
    repo.write(path, &format!("# dependencies\n\n{base}\n"));
    repo.commit("annotate the lockfile");
    repo.git(&["branch", "-f", "topic", "HEAD"]);
    repo.write(path, &format!("# managed dependencies\n\n{base}\n"));
    repo.commit("edit the comment on main");
    repo.git(&["switch", "topic"]);
    pin_right(&repo, "1.2.0");
    let updated = fs::read_to_string(repo.0.path().join(path)).unwrap();
    repo.write(path, &format!("# dependencies\n\n{updated}\n"));
    repo.commit("upgrade within the declared range");
    repo.git(&["switch", "main"]);
    repo.git(&["merge", "--no-commit", "topic"]);
    let merged = repo.git(&["show", ":pnpm-lock.yaml"]);
    assert_eq!(merged, format!("# managed dependencies\n\n{updated}\n"));
    assert_eq!(
        graph(merged.as_bytes())["importers"]["apps/web"]["devDependencies"]["right"]["version"],
        "1.2.0"
    );
}

#[test]
fn a_clean_text_merge_reuses_the_target_auto_peer_and_keeps_an_unrelated_upgrade() {
    let repo = Repo::new();
    repo.git(&["config", "locksmith.mainline", "main"]);
    repo.write(
        "pnpm-workspace.yaml",
        "packages: ['apps/*']\npmOnFail: ignore\ndedupePeers: true\n",
    );
    repo.write(
        "apps/tools/package.json",
        r#"{"dependencies":{"tool":"^1.0.0"}}"#,
    );
    let write = |comment: &str, tool: &str, add_bundle: bool| {
        let mut web = json!({"dependencies":{"widget":"1.0.0"}});
        let mut lock = json!({
            "lockfileVersion":"9.0",
            "settings":{"autoInstallPeers":true,"dedupePeers":true,"excludeLinksFromLockfile":false},
            "importers":{
                ".":{},
                "apps/tools":{"dependencies":{"tool":{"specifier":"^1.0.0","version":tool}}},
                "apps/web":{"dependencies":{"widget":{"specifier":"1.0.0","version":"1.0.0(host@1.0.0)"}}}
            },
            "packages":{
                "host@1.0.0":{"resolution":{"integrity":"sha512-first"}},
                "widget@1.0.0":{"resolution":{"integrity":"sha512-widget"},"peerDependencies":{"host":">=1"}},
                format!("tool@{tool}"):{"resolution":{"integrity":format!("sha512-tool-{tool}")}}
            },
            "snapshots":{
                "host@1.0.0":{},
                "widget@1.0.0(host@1.0.0)":{"dependencies":{"host":"1.0.0"}},
                format!("tool@{tool}"): {}
            }
        });
        if add_bundle {
            web["dependencies"]["bundle"] = json!("1.0.0");
            lock["importers"]["apps/web"]["dependencies"]["bundle"] =
                json!({"specifier":"1.0.0","version":"1.0.0(host@2.0.0)"});
            lock["packages"]["host@2.0.0"] = json!({"resolution":{"integrity":"sha512-second"}});
            lock["packages"]["bundle@1.0.0"] = json!({"resolution":{"integrity":"sha512-bundle"}});
            lock["snapshots"]["host@2.0.0"] = json!({});
            lock["snapshots"]["widget@1.0.0(host@2.0.0)"] =
                json!({"dependencies":{"host":"2.0.0"}});
            lock["snapshots"]["bundle@1.0.0(host@2.0.0)"] = json!({
                "dependencies":{"widget":"1.0.0(host@2.0.0)"},"transitivePeerDependencies":["host"]
            });
        }
        repo.write("apps/web/package.json", &web.to_string());
        repo.write("pnpm-lock.yaml", &format!("# {comment}\n\n{lock}\n"));
    };
    write("dependencies", "1.0.0", false);
    let merge = merge_workspace_edits(
        &repo,
        || write("managed dependencies", "1.0.0", false),
        || write("dependencies", "1.2.0", true),
    );
    assert!(merge.status.success(), "{}", report(&merge));
    let merged = graph(&fs::read(repo.0.path().join("pnpm-lock.yaml")).unwrap());
    assert_eq!(
        merged["importers"]["apps/tools"]["dependencies"]["tool"]["version"],
        "1.2.0"
    );
    assert_eq!(
        merged["importers"]["apps/web"]["dependencies"]["bundle"]["version"],
        "1.0.0(host@1.0.0)"
    );
    assert_eq!(
        merged["snapshots"]["bundle@1.0.0(host@1.0.0)"]["dependencies"]["widget"],
        "1.0.0(host@1.0.0)"
    );
    assert!(merged["packages"].get("host@2.0.0").is_none());
}

#[test]
fn clean_text_missing_a_snapshot_is_resolved_from_the_other_branch() {
    let repo = Repo::new();
    // Registry access is allowed, but both parents already supply all records.
    repo.git(&[
        "config",
        "merge.locksmith.driver",
        &format!(
            "'{}' driver run --allow-network -- %O %A %B %P",
            CLI.replace('\'', "'\\''")
        ),
    ]);
    let baseline = |pin: &str, extra: &str| {
        format!(
            "lockfileVersion: '9.0'
settings: {{autoInstallPeers: true, excludeLinksFromLockfile: false}}
importers:
  .: {{}}
  apps/web:
    dependencies:
      left: {{specifier: 1.0.0, version: 1.0.0}}
    devDependencies:
      right: {{specifier: ^1.0.0, version: {pin}}}
packages:
  left@1.0.0: {{resolution: {{}}}}
  right@1.0.0: {{resolution: {{}}}}
  right@1.2.0: {{resolution: {{}}}}
snapshots:
  left@1.0.0: {{}}
  right@1.0.0: {{}}
{extra}"
        )
    };
    let snapshot = "  right@1.2.0: {}\n";
    let merge = merge_lockfile_edits(
        &repo,
        &baseline("1.0.0", snapshot),
        &baseline("1.0.0", ""),
        &baseline("1.2.0", snapshot),
    );
    assert!(merge.status.success(), "{}", report(&merge));
    let merged = graph(repo.git(&["show", ":pnpm-lock.yaml"]).as_bytes());
    assert!(merged["snapshots"]["right@1.2.0"].is_object());
    assert_eq!(
        merged["importers"]["apps/web"]["devDependencies"]["right"]["version"],
        "1.2.0"
    );
}

fn merge_lockfile_edits(repo: &Repo, base: &str, main: &str, topic: &str) -> Output {
    repo.write("pnpm-lock.yaml", base);
    merge_workspace_edits(
        repo,
        || repo.write("pnpm-lock.yaml", main),
        || repo.write("pnpm-lock.yaml", topic),
    )
}

fn merge_workspace_edits(repo: &Repo, main: impl FnOnce(), topic: impl FnOnce()) -> Output {
    repo.commit("record the shared lockfile");
    repo.git(&["branch", "-f", "topic", "HEAD"]);
    main();
    repo.commit("edit the lockfile on main");
    repo.git(&["switch", "topic"]);
    topic();
    repo.commit("edit the lockfile on topic");
    repo.cmd("git", &["merge", "--no-commit", "main"])
}

#[test]
fn a_new_override_rebinds_a_consumer_added_on_the_other_branch() {
    let text = merge_new_consumer(json!({"leaf":"2.0.0"}));
    let merged = graph(text.as_bytes());
    assert_eq!(merged["overrides"]["leaf"], "2.0.0");
    assert_eq!(
        merged["snapshots"]["consumer@1.0.0"]["dependencies"]["leaf"],
        "2.0.0"
    );
}

#[test]
fn unrelated_overrides_keep_the_other_branch_pin_and_comment() {
    let text = merge_new_consumer(json!({"unrelated":"2.0.0","other>leaf":"2.0.0"}));
    assert!(text.contains("# managed dependencies"));
    let merged = graph(text.as_bytes());
    assert_eq!(
        merged["snapshots"]["consumer@1.0.0"]["dependencies"]["leaf"],
        "1.0.0"
    );
}

fn merge_new_consumer(overrides: Value) -> String {
    let repo = Repo::new();
    repo.write(
        "apps/web/package.json",
        r#"{"dependencies":{"leaf":"2.0.0"}}"#,
    );
    let base = json!({
        "lockfileVersion":"9.0",
        "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
        "overrides":{},
        "importers":{".":{},"apps/web":{"dependencies":{"leaf":{"specifier":"2.0.0","version":"2.0.0"}}}},
        "packages":{"leaf@2.0.0":{"resolution":{"integrity":"sha512-new"}}},
        "snapshots":{"leaf@2.0.0":{}}
    });
    let write = |lock: &Value| {
        repo.write(
            "pnpm-lock.yaml",
            &format!(
                "# managed dependencies\n{}",
                serde_json::to_string_pretty(lock).unwrap()
            ),
        )
    };
    write(&base);
    let merge = merge_workspace_edits(
        &repo,
        || {
            repo.write(
                "pnpm-workspace.yaml",
                &json!({"packages":["apps/*"], "pmOnFail":"ignore", "overrides":overrides})
                    .to_string(),
            );
            let mut main = base.clone();
            main["overrides"] = overrides;
            write(&main);
        },
        || {
            repo.write(
                "apps/new/package.json",
                r#"{"dependencies":{"consumer":"1.0.0"}}"#,
            );
            let mut topic = base.clone();
            topic["importers"]["apps/new"] =
                json!({"dependencies":{"consumer":{"specifier":"1.0.0","version":"1.0.0"}}});
            topic["packages"]["consumer@1.0.0"] =
                json!({"resolution":{"integrity":"sha512-consumer"}});
            topic["packages"]["leaf@1.0.0"] = json!({"resolution":{"integrity":"sha512-old"}});
            topic["snapshots"]["consumer@1.0.0"] = json!({"dependencies":{"leaf":"1.0.0"}});
            topic["snapshots"]["leaf@1.0.0"] = json!({});
            write(&topic);
        },
    );
    assert!(merge.status.success(), "{}", report(&merge));
    repo.git(&["show", ":pnpm-lock.yaml"])
}

#[test]
fn unreachable_snapshots_do_not_force_a_rewrite_of_clean_text() {
    let repo = Repo::new();
    let mut lock = graph(repo.git(&["show", "HEAD:pnpm-lock.yaml"]).as_bytes());
    lock["packages"]["unused@1.0.0"] = json!({"resolution":{}});
    lock["snapshots"]["unused@1.0.0"] = json!({});
    let base = format!("# header\n\n{lock}\n\n# footer\n");
    let merge = merge_lockfile_edits(
        &repo,
        &base,
        &base.replace("header", "local"),
        &base.replace("footer", "incoming"),
    );
    assert!(merge.status.success(), "{}", report(&merge));
    assert_eq!(
        repo.git(&["show", ":pnpm-lock.yaml"]),
        format!("# local\n\n{lock}\n\n# incoming\n")
    );
}

#[test]
fn a_new_required_path_makes_the_shared_subtree_required() {
    check_shared_subtree(true);
}

#[test]
fn removing_the_last_two_required_paths_makes_the_shared_subtree_optional() {
    check_shared_subtree(false);
}

fn check_shared_subtree(add_required: bool) {
    let repo = Repo::new();
    repo.write(
        "apps/web/package.json",
        r#"{"optionalDependencies":{"shared":"1.0.0"}}"#,
    );
    let write = |first: bool, last: bool| {
        let mut lock = json!({
            "lockfileVersion":"9.0",
            "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "importers":{".":{},"apps/a":{},"apps/web":{"optionalDependencies":{"shared":{"specifier":"1.0.0","version":"1.0.0"}}},"apps/z":{}},
            "packages":{"shared@1.0.0":{"resolution":{}},"child@1.0.0":{"resolution":{}}},
            "snapshots":{"shared@1.0.0":{"dependencies":{"child":"1.0.0"}},"child@1.0.0":{}}
        });
        for (app, required) in [("apps/a", first), ("apps/z", last)] {
            let manifest = if required {
                lock["importers"][app] =
                    json!({"dependencies":{"shared":{"specifier":"1.0.0","version":"1.0.0"}}});
                r#"{"dependencies":{"shared":"1.0.0"}}"#
            } else {
                "{}"
            };
            repo.write(&format!("{app}/package.json"), manifest);
        }
        if !first && !last {
            for id in ["shared@1.0.0", "child@1.0.0"] {
                lock["snapshots"][id]["optional"] = json!(true);
            }
        }
        repo.write(
            "pnpm-lock.yaml",
            &serde_json::to_string_pretty(&lock).unwrap(),
        );
    };
    // Main drops its required path. Topic either adds one or drops the other one.
    write(true, !add_required);
    let merge = merge_workspace_edits(
        &repo,
        || write(false, !add_required),
        || write(true, add_required),
    );
    assert!(merge.status.success(), "{}", report(&merge));
    let merged = graph(repo.git(&["show", ":pnpm-lock.yaml"]).as_bytes());
    for id in ["shared@1.0.0", "child@1.0.0"] {
        assert_eq!(
            merged["snapshots"][id].get("optional"),
            (!add_required).then_some(&Value::Bool(true)),
            "{id}, add_required={add_required}"
        );
    }
}

#[test]
fn independent_edits_cannot_invent_a_package_record() {
    let repo = Repo::new();
    let mut base = graph(repo.git(&["show", "HEAD:pnpm-lock.yaml"]).as_bytes());
    let id = "right@1.0.0";
    base["packages"][id]["engines"] = json!({"node":">=18"});
    let mut main = base.clone();
    main["packages"][id]["resolution"]["integrity"] = json!("sha512-updated");
    let mut topic = base.clone();
    topic["packages"][id]["engines"]["node"] = json!(">=20");
    let [base_yaml, main_yaml, topic_yaml] =
        [&base, &main, &topic].map(|v| serde_json::to_string_pretty(v).unwrap());
    let merge = merge_lockfile_edits(&repo, &base_yaml, &main_yaml, &topic_yaml);
    assert!(merge.status.success(), "{}", report(&merge));
    let merged = graph(repo.git(&["show", ":pnpm-lock.yaml"]).as_bytes());
    let record = &merged["packages"][id];
    assert!(
        [&main["packages"][id], &topic["packages"][id]].contains(&record),
        "{record}"
    );
}

#[test]
fn a_range_link_uses_the_tracked_target_even_outside_the_member_list() {
    for (version, accepted) in [(Some("1.2.0"), true), (Some("2.0.0"), false), (None, false)] {
        let repo = Repo::new();
        repo.write(
            "package.json",
            r#"{"packageManager":"pnpm@12.19.0","dependencies":{"lib":"^1"}}"#,
        );
        repo.write(
            "pnpm-workspace.yaml",
            "packages: []\npmOnFail: ignore\nlinkWorkspacePackages: true\n",
        );
        if let Some(version) = version {
            repo.write(
                "lib/package.json",
                &json!({"name":"lib","version":version}).to_string(),
            );
        }
        let lock = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"lib":{"specifier":"^1","version":"link:lib"}}}}});
        let text = format!("# header\n\n{lock}\n\n# footer\n");
        let merge = merge_lockfile_edits(
            &repo,
            &text,
            &text.replace("header", "local"),
            &text.replace("footer", "incoming"),
        );
        assert_eq!(
            merge.status.success(),
            accepted,
            "{version:?}: {}",
            report(&merge)
        );
        if accepted {
            let merged = graph(repo.git(&["show", ":pnpm-lock.yaml"]).as_bytes());
            assert_eq!(
                merged["importers"]["."]["dependencies"]["lib"]["version"],
                "link:lib"
            );
        } else {
            assert!(
                report(&merge).contains("text merged cleanly"),
                "{}",
                report(&merge)
            );
        }
    }
}

#[test]
fn driver_leaves_a_competing_compact_patch_selection_unmerged() {
    let repo = Repo::new();
    repo.write("package.json", r#"{"packageManager":"pnpm@12.29.0"}"#);
    let base = r#"{"lockfileVersion":"13.0","projects":{".":{}}}"#;
    let main = json!({"lockfileVersion":"13.0",
        "settings":{"patchedDependencies":{
            "lib@>=1.0.0 <1.0.9007199254740991":"outer",
            "lib@>=1.0.1 <1.0.9007199254740990":"inner"
        }},
        "projects":{".":{"dependencies":{"lib":"1.1.0"}}},
        "packages":{"lib@1.1.0":{"integrity":"sha512-lib"}}
    });
    let output = merge_lockfile_edits(
        &repo,
        base,
        &main.to_string(),
        &format!("# topic\n{base}\n"),
    );
    assert_eq!(output.status.code(), Some(1), "{}", report(&output));
    assert!(
        report(&output).contains("competing patches for lib@1.1.0"),
        "{}",
        report(&output)
    );
    assert_eq!(
        repo.git(&["ls-files", "-u", "--", "pnpm-lock.yaml"])
            .lines()
            .count(),
        3
    );
}

#[test]
fn an_unreadable_merge_input_does_not_overwrite_ours() {
    let repo = Repo::new();
    let path = "pnpm-lock.yaml";
    let original = repo.git(&["show", "HEAD:pnpm-lock.yaml"]);
    let result = repo.cmd(CLI, &["driver", "run", "missing-base", path, path, path]);
    assert_eq!(result.status.code(), Some(2), "{}", report(&result));
    assert!(
        report(&result).contains("git merge-file failed"),
        "{}",
        report(&result)
    );
    assert_eq!(
        fs::read_to_string(repo.0.path().join(path)).unwrap(),
        original
    );
}

#[test]
fn setup_rejects_an_external_workspace_root_before_writing_config() {
    let repo = Repo::new();
    let original = repo.git(&["config", "merge.locksmith.driver"]);
    let result = repo.cmd(
        CLI,
        &["driver", "setup", "--apply", "--workspace-root", ".."],
    );
    assert!(!result.status.success());
    assert!(
        report(&result).contains("inside the Git worktree"),
        "{}",
        report(&result)
    );
    assert_eq!(repo.git(&["config", "merge.locksmith.driver"]), original);
}

#[test]
fn the_configured_root_must_also_contain_the_lockfile() {
    let repo = subspace(false);
    let setup = repo.cmd(
        CLI,
        &[
            "driver",
            "setup",
            "--apply",
            "--bin",
            CLI,
            "--workspace-root",
            "team %P/apps",
        ],
    );
    assert!(setup.status.success(), "{}", report(&setup));
    let merge = repo.cmd("git", &["merge", "--no-commit", "topic"]);
    assert!(!merge.status.success());
    assert!(
        report(&merge).contains("outside --workspace-root"),
        "{}",
        report(&merge)
    );
}

fn subspace(conflict: bool) -> Repo {
    let repo = Repo::new();
    repo.write(".gitattributes", "pnpm-lock.yaml merge=locksmith\n");
    repo.write(
        "team %P/config/package.json",
        r#"{"packageManager":"pnpm@10.34.9"}"#,
    );
    repo.write(
        "team %P/config/pnpm-workspace.yaml",
        "packages: ['../apps/*']\n",
    );
    let copy = |repo: &Repo, name: &str| {
        let read = |file: &str| fs::read_to_string(repo.0.path().join(file)).unwrap();
        repo.write(
            "team %P/apps/web/package.json",
            &read("apps/web/package.json").replace("\"web\"", &format!("\"{name}\"")),
        );
        repo.write(
            "team %P/config/pnpm-lock.yaml",
            &read("pnpm-lock.yaml").replace("apps/web", "../apps/web"),
        );
    };
    copy(&repo, "web");
    repo.commit("track a subspace lockfile beside its member directory");
    repo.git(&["branch", "-f", "topic", "HEAD"]);
    repo.branches(|repo, side| {
        copy(repo, if conflict { side } else { "web" });
        repo.git(&["restore", "pnpm-lock.yaml", "apps/web/package.json"]);
    });
    repo
}

#[test]
fn configured_workspace_root_allows_a_subspace_to_read_its_siblings() {
    let repo = subspace(false);
    let args = ["driver", "setup", "--apply", "--bin", CLI];
    let merge = repo.cmd("git", &["merge", "--no-commit", "topic"]);
    assert!(!merge.status.success());
    assert!(
        report(&merge).contains("workspace glob escapes"),
        "{}",
        report(&merge)
    );
    repo.git(&["merge", "--abort"]);
    let setup = repo.cmd(CLI, &[&args[..], &["--workspace-root", "team %P"]].concat());
    assert!(setup.status.success(), "{}", report(&setup));
    repo.git(&["merge", "--no-commit", "topic"]);
    let lock = graph(
        repo.git(&["show", ":team %P/config/pnpm-lock.yaml"])
            .as_bytes(),
    );
    let web = &lock["importers"]["../apps/web"];
    assert_eq!(web["dependencies"]["left"]["version"], "2.0.0");
    assert_eq!(web["devDependencies"]["right"]["version"], "3.0.0");
}

#[test]
fn a_conflicted_sibling_member_blocks_the_subspace_lockfile() {
    let repo = subspace(true);
    let setup = repo.cmd(
        CLI,
        &[
            "driver",
            "setup",
            "--apply",
            "--bin",
            CLI,
            "--workspace-root",
            ".",
        ],
    );
    assert!(setup.status.success(), "{}", report(&setup));
    let merge = repo.cmd("git", &["merge", "--no-commit", "topic"]);
    assert!(!merge.status.success());
    assert!(
        report(&merge)
            .contains("resolve dependency configuration first:\n  team %P/apps/web/package.json"),
        "{}",
        report(&merge)
    );
    assert_eq!(
        repo.git(&["ls-files", "-u", "--", "team %P/config/pnpm-lock.yaml"])
            .lines()
            .count(),
        3
    );
}

#[test]
fn configured_driver_merges_a_workspace_whose_path_starts_with_a_dash() {
    let repo = Repo::new();
    let mirror_workspace = |repo: &Repo| {
        for file in [
            "package.json",
            "pnpm-workspace.yaml",
            "apps/web/package.json",
            "pnpm-lock.yaml",
        ] {
            let contents = fs::read_to_string(repo.0.path().join(file)).unwrap();
            repo.write(&format!("-client/{file}"), &contents);
        }
    };
    mirror_workspace(&repo);
    repo.write(".gitattributes", "pnpm-lock.yaml merge=locksmith\n");
    repo.commit("add nested workspace");
    repo.git(&["branch", "-f", "topic", "HEAD"]);
    let setup = repo.cmd(CLI, &["driver", "setup", "--apply", "--bin", CLI]);
    assert!(setup.status.success(), "{}", report(&setup));
    repo.branches(|repo, _| mirror_workspace(repo));
    let merge = repo.cmd("git", &["merge", "--no-edit", "topic"]);
    assert!(merge.status.success(), "{}", report(&merge));
    assert_both(graph(
        repo.git(&["show", "HEAD:-client/pnpm-lock.yaml"])
            .as_bytes(),
    ));
}

#[test]
fn git_merge_reads_the_final_workspace_with_the_selected_bootstrap_version() {
    let repo = Repo::new();
    repo.write(
        "package.json",
        r#"{"devEngines":{"packageManager":{"name":"pnpm","version":"^12.18.0"}}}"#,
    );
    let write_project = |pnpm: &str, tool: &str, scoped: bool| {
        let settings = if scoped {
            "projectScopedOptionalPeers: true\n"
        } else {
            ""
        };
        repo.write(
            "pnpm-workspace.yaml",
            &format!("packages: []\nconfigDependencies: {{tool: '{tool}'}}\n{settings}"),
        );
        let bootstrap = json!({"lockfileVersion":"9.0","importers":{".":{
            "configDependencies":{"tool":{"specifier":tool,"version":tool}},
            "packageManagerDependencies":{"pnpm":{"specifier":"^12.18.0","version":pnpm}}}},
            "packages":{format!("pnpm@{pnpm}"):{"resolution":{}},format!("tool@{tool}"):{"resolution":{}}},
            "snapshots":{format!("pnpm@{pnpm}"): {},format!("tool@{tool}"): {}}});
        let mut project = json!({"lockfileVersion":"9.0","importers":{".":{}}});
        if scoped {
            project["settings"] = json!({"projectScopedOptionalPeers":true});
        }
        repo.write(
            "pnpm-lock.yaml",
            &format!("---\n{bootstrap}\n---\n{project}\n"),
        );
    };
    write_project("12.18.0", "1.0.0", false);
    repo.commit("configure the bootstrap range");
    repo.git(&["branch", "-f", "topic", "HEAD"]);
    write_project("12.18.1", "1.0.0", false);
    repo.commit("update pnpm on main");
    repo.git(&["switch", "topic"]);
    write_project("12.21.0", "2.0.0", true);
    repo.commit("update the configuration package and pnpm");
    repo.git(&["switch", "main"]);
    repo.git(&["merge", "--no-commit", "topic"]);
    let merged = Lockfile::parse(&repo.git(&["show", ":pnpm-lock.yaml"])).unwrap();
    assert_eq!(
        merged.recorded_pnpm_version().unwrap().to_string(),
        "12.21.0"
    );
    assert_eq!(
        merged.project().unwrap()["settings"]["projectScopedOptionalPeers"],
        true
    );
}

#[test]
fn git_merge_keeps_the_bootstrap_of_the_runner_that_loaded_the_workspace() {
    let repo = Repo::new();
    repo.write("package.json", "{}");
    repo.write("pnpm-workspace.yaml", "packages: []\n");
    let project = "lockfileVersion: '9.0'\nimporters: {.: {}}\n";
    repo.write("pnpm-lock.yaml", project);
    repo.commit("project without a bootstrap manager");
    repo.git(&["branch", "-f", "topic", "HEAD"]);
    repo.write("pnpm-lock.yaml", &format!("{project}# main\n"));
    repo.commit("change the project lock on main");
    repo.git(&["switch", "topic"]);
    repo.write("package.json", r#"{"pnpm":false}"#);
    let env = json!({"lockfileVersion":"9.0","importers":{".":{"packageManagerDependencies":{
        "pnpm":{"specifier":"^12","version":"12.21.0"}}}},
        "packages":{"pnpm@12.21.0":{"resolution":{}}},"snapshots":{"pnpm@12.21.0":{}}});
    repo.write("pnpm-lock.yaml", &format!("---\n{env}\n---\n{project}"));
    repo.commit("upgrade to a runner that ignores the legacy pnpm field");
    repo.git(&["switch", "main"]);
    repo.git(&["merge", "--no-commit", "topic"]);
    let lock = Lockfile::parse(&repo.git(&["show", ":pnpm-lock.yaml"])).unwrap();
    assert_eq!(
        lock.recorded_pnpm_version(),
        Some("12.21.0".parse().unwrap())
    );
}

#[test]
fn unrelated_source_and_excluded_manifest_conflicts_leave_lock_resolved() {
    let r = Repo::new();
    r.branches(|r, side| {
        r.write("index.ts", side);
        r.write("apps/ignored/package.json", side);
    });
    let merge = r.cmd("git", &["merge", "--no-edit", "topic"]);
    assert!(!merge.status.success());
    assert_eq!(
        r.git(&["diff", "--name-only", "--diff-filter=U"]),
        "apps/ignored/package.json\nindex.ts\n",
        "{}",
        report(&merge)
    );
    assert_both(graph(r.git(&["show", ":pnpm-lock.yaml"]).as_bytes()));
}

#[test]
fn only_active_hook_conflicts_block_the_lockfile_merge() {
    for ignored in [true, false] {
        let repo = Repo::new();
        repo.write(
            "pnpm-workspace.yaml",
            &format!(
                "packages: ['apps/*']\nignorePnpmfile: {ignored}\npnpmfile: hooks/custom.cjs\n"
            ),
        );
        repo.commit("configure the workspace hook");
        repo.git(&["branch", "-f", "topic", "HEAD"]);
        repo.branches(|repo, side| {
            for path in [".pnpmfile.cjs", "hooks/custom.cjs"] {
                repo.write(path, side);
            }
        });

        let out = repo.cmd("git", &["merge", "--no-edit", "topic"]);
        assert!(!out.status.success());
        let conflicts = repo.git(&["diff", "--name-only", "--diff-filter=U"]);
        if ignored {
            assert_eq!(
                conflicts,
                ".pnpmfile.cjs\nhooks/custom.cjs\n",
                "{}",
                report(&out)
            );
            assert_both(graph(repo.git(&["show", ":pnpm-lock.yaml"]).as_bytes()));
        } else {
            assert_eq!(
                conflicts,
                ".pnpmfile.cjs\nhooks/custom.cjs\npnpm-lock.yaml\n",
                "{}",
                report(&out)
            );
            assert!(report(&out).contains("resolve dependency configuration first"));
        }
    }
}

#[cfg(unix)]
#[test]
fn only_the_selected_default_hook_follows_conflicted_symlink_targets() {
    for (hook, active) in [(".pnpmfile.cjs", true), (".pnpmfile.mjs", false)] {
        let repo = Repo::new();
        repo.write("tools/hook", "module.exports = {};\n");
        std::os::unix::fs::symlink("tools/hook", repo.0.path().join(hook)).unwrap();
        repo.commit("store the hook through a symlink");
        repo.git(&["branch", "-f", "topic", "HEAD"]);
        repo.branches(|r, side| r.write("tools/hook", side));
        let out = repo.cmd("git", &["merge", "--no-edit", "topic"]);
        assert!(!out.status.success());
        let conflicts = repo.git(&["diff", "--name-only", "--diff-filter=U"]);
        assert!(conflicts.lines().any(|p| p == "tools/hook"));
        assert_eq!(
            conflicts.lines().any(|p| p == "pnpm-lock.yaml"),
            active,
            "{hook}: {}",
            report(&out)
        );
    }
}

#[test]
fn names_conflicted_configuration_and_preserves_all_lock_stages() {
    let r = Repo::new();
    r.branches(|r, side| {
        let path = r.0.path().join("apps/web/package.json");
        let contents = fs::read_to_string(path)
            .unwrap()
            .replace("\"web\"", &format!("\"{side}\""));
        r.write("apps/web/package.json", &contents);
        r.write(
            ".npmrc",
            &format!("strict-peer-dependencies={}\n", side == "ours"),
        );
    });
    let merge = r.cmd("git", &["merge", "--no-edit", "topic"]);
    let message = report(&merge);
    assert!(!merge.status.success());
    assert!(
        message
            .contains("resolve dependency configuration first:\n  .npmrc\n  apps/web/package.json"),
        "{message}"
    );
    assert_eq!(
        r.git(&["ls-files", "-u", "--", "pnpm-lock.yaml"])
            .lines()
            .count(),
        3
    );
    let text = fs::read_to_string(r.0.path().join("pnpm-lock.yaml")).unwrap();
    assert!(text.contains("<<<<<<< ours"));
    assert!(text.contains("======="));
    assert!(text.contains(">>>>>>> theirs"));
    assert!(text.contains("left@2.0.0") && text.contains("right@3.0.0"));
}

#[test]
fn ordinary_cli_merge_works_outside_git() {
    let temp = tempfile::tempdir().unwrap();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../locksmith/tests/fixtures/concurrent-additions");
    let output = Command::new(CLI)
        .arg("merge")
        .args(["base.yaml", "ours.yaml", "theirs.yaml"].map(|p| fixtures.join(p)))
        .current_dir(temp.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", report(&output));
    let graph = graph(&output.stdout);
    let deps = &graph["importers"]["."]["dependencies"];
    assert_eq!(deps["is-even"]["version"], "1.0.0");
    assert_eq!(deps["is-buffer"]["version"], "2.0.5");
}

#[test]
fn merged_intent_with_an_unavailable_release_leaves_lock_unmerged() {
    let r = Repo::new();
    r.branches(|r, side| {
        if side == "ours" {
            let path = r.0.path().join("apps/web/package.json");
            let manifest = fs::read_to_string(path).unwrap().replace("2.0.0", "11.3.2");
            r.write("apps/web/package.json", &manifest);
        }
    });
    let merge = r.cmd("git", &["merge", "--no-edit", "topic"]);
    assert!(!merge.status.success());
    assert_eq!(
        r.git(&["diff", "--name-only", "--diff-filter=U"]),
        "pnpm-lock.yaml\n"
    );
    assert!(report(&merge).contains("left"), "{}", report(&merge));
}

#[test]
fn conflicted_patch_is_named_even_when_the_manifests_merge_cleanly() {
    let r = Repo::new();
    r.branches(|r, side| {
        r.write("pnpm-workspace.yaml", "packages: ['apps/*', '!apps/ignored']\npatchedDependencies:\n  left: ./patches/left.patch\n");
        r.write("patches/left.patch", side);
    });
    let out = r.cmd("git", &["merge", "--no-edit", "topic"]);
    assert!(!out.status.success());
    assert!(
        report(&out).contains("resolve dependency configuration first:\n  patches/left.patch"),
        "{}",
        report(&out)
    );
    assert_eq!(
        r.git(&["ls-files", "-u", "--", "pnpm-lock.yaml"])
            .lines()
            .count(),
        3
    );
}

#[test]
fn explicit_cli_context_selects_pins_without_a_git_checkout() {
    let r = Repo::new();
    let dir = tempfile::tempdir().unwrap();
    for side in ["base", "ours", "theirs"] {
        r.side(side);
        fs::copy(r.0.path().join("pnpm-lock.yaml"), dir.path().join(side)).unwrap();
    }
    let context = json!({
        "target":"ours",
        "manifests": {".":{}, "apps/web":{"dependencies":{"left":"2.0.0"},"devDependencies":{"right":"^3.0.0"}}},
        "configuration":{}, "configurations":[{},{},{}], "patches":{}
    });
    fs::write(dir.path().join("context.json"), context.to_string()).unwrap();
    let out = Command::new(CLI)
        .current_dir(dir.path())
        .args([
            "merge",
            "base",
            "ours",
            "theirs",
            "--context",
            "context.json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", report(&out));
    assert_both(graph(&out.stdout));
}

#[test]
fn explicit_cli_context_defaults_omitted_patches_to_an_empty_map() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(
        root,
        "lock.yaml",
        "lockfileVersion: '9.0'\nimporters: {'.': {}}\n",
    );
    let context = json!({
        "target": "ours", "manifests": {".": {}},
        "configurations": [{}, {}, {}], "configuration": {}
    });
    let merge = |context: &Value| {
        write_input(root, "context.json", context);
        Command::new(CLI)
            .current_dir(root)
            .args([
                "merge",
                "lock.yaml",
                "lock.yaml",
                "lock.yaml",
                "--context",
                "context.json",
            ])
            .output()
            .unwrap()
    };
    let implicit = merge(&context);
    assert!(implicit.status.success(), "{}", report(&implicit));

    let mut configured = context.clone();
    configured["configuration"]["patchedDependencies"] = json!({"pkg": "patches/pkg.patch"});
    let missing = merge(&configured);
    assert_eq!(missing.status.code(), Some(1), "{}", report(&missing));
    assert!(missing.stdout.is_empty());
    assert!(report(&missing).contains("missing patch contents: patches/pkg.patch"));

    let mut explicit = context;
    explicit["patches"] = json!({});
    let empty = merge(&explicit);
    assert!(empty.status.success(), "{}", report(&empty));
    assert_eq!(implicit.stdout, empty.stdout);
    Lockfile::parse(&String::from_utf8(implicit.stdout).unwrap())
        .unwrap()
        .validate(locksmith::ValidateOptions::default())
        .unwrap();

    for invalid in [Value::Null, json!({"patches/pkg.patch": 1})] {
        explicit["patches"] = invalid;
        let result = merge(&explicit);
        assert_eq!(result.status.code(), Some(2), "{}", report(&result));
        assert!(result.stdout.is_empty());
        assert!(report(&result).contains("invalid type"));
    }
}

#[test]
fn a_pnpm_upgrade_preserves_the_new_resolvers_peers_and_mainline_additions() {
    let dir = tempfile::tempdir().unwrap();
    let base = json!({"lockfileVersion":"9.0",
        "importers":{".":{"dependencies":{"widget":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "packages":{"widget@1.0.0":{"resolution":{"integrity":"sha512-widget"},"peerDependencies":{"host":"*"},"peerDependenciesMeta":{"host":{"optional":true}}}},
        "snapshots":{"widget@1.0.0":{}}});
    let mut main = base.clone();
    main["importers"]["."]["dependencies"]["extra"] =
        json!({"specifier":"1.0.0","version":"1.0.0"});
    main["packages"]["extra@1.0.0"] = json!({"resolution":{"integrity":"sha512-extra"}});
    main["snapshots"]["extra@1.0.0"] = json!({});
    let mut upgrade = base.clone();
    let bound = "1.0.0(host@2.0.0)";
    upgrade["importers"]["."]["dependencies"]["widget"]["version"] = json!(bound);
    upgrade["packages"]["host@2.0.0"] = json!({"resolution":{"integrity":"sha512-host"}});
    upgrade["snapshots"] =
        json!({"host@2.0.0":{},"widget@1.0.0(host@2.0.0)":{"dependencies":{"host":"2.0.0"}}});
    for (name, doc) in [("base", base), ("main", main), ("upgrade", upgrade)] {
        fs::write(dir.path().join(name), doc.to_string()).unwrap();
    }
    let older = json!({"packageManager":"pnpm@10.33.2"});
    let context = json!({
        "target":"ours",
        "manifests":{".":{"packageManager":"pnpm@12.21.0","dependencies":{"widget":"1.0.0","extra":"1.0.0"}}},
        "configurations":[older,older,{"packageManager":"pnpm@12.21.0"}],
        "configuration":{"linkWorkspacePackages":false,"pmOnFail":"ignore"}, "patches":{}
    });
    fs::write(dir.path().join("context.json"), context.to_string()).unwrap();
    let out = Command::new(CLI)
        .current_dir(dir.path())
        .args([
            "merge",
            "base",
            "main",
            "upgrade",
            "--context",
            "context.json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", report(&out));
    let merged = graph(&out.stdout);
    let deps = &merged["importers"]["."]["dependencies"];
    assert_eq!(deps["widget"]["version"], bound);
    assert_eq!(deps["extra"]["version"], "1.0.0");
    assert_eq!(
        merged["snapshots"]["widget@1.0.0(host@2.0.0)"]["dependencies"]["host"],
        "2.0.0"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn ordinary_merge_accepts_non_utf8_file_paths() {
    use std::os::unix::ffi::OsStrExt;
    let root = tempfile::tempdir().unwrap();
    let path = root
        .path()
        .join(std::ffi::OsStr::from_bytes(b"lock-\xff.yaml"));
    let lock = b"lockfileVersion: '9.0'\nimporters: {'.': {}}\n";
    fs::write(&path, lock).unwrap();
    let out = Command::new(CLI)
        .arg("merge")
        .args([&path; 3])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(out.stdout, lock);
}

#[test]
fn git_driver_uses_the_declaration_emitted_by_read_package() {
    for declared in [">=1.0.0", "^1.0.0"] {
        let repo = Repo::new();
        repo.write(".pnpmfile.cjs", "module.exports = { hooks: { readPackage(pkg) { if (pkg.name === 'web') pkg.devDependencies.right = '^1.0.0'; return pkg } } };\n");
        let manifest = repo.git(&["show", "HEAD:apps/web/package.json"]);
        repo.write(
            "apps/web/package.json",
            &manifest.replace("^1.0.0", declared),
        );
        let mut lock = graph(repo.git(&["show", "HEAD:pnpm-lock.yaml"]).as_bytes());
        lock["pnpmfileChecksum"] = json!("sha256-McXv0B4PcDHSHgRXsRN9U0EvPmvebHoGV0LZHCcQUS0=");
        repo.write("pnpm-lock.yaml", &lock.to_string());
        repo.commit("record the dependency declaration emitted by readPackage");
        repo.git(&["branch", "-f", "topic", "HEAD"]);
        pin_right(&repo, "1.1.0");
        repo.commit("main pin");
        repo.git(&["switch", "topic"]);
        pin_right(&repo, "1.2.0");
        repo.commit("topic pin");
        repo.git(&["switch", "main"]);
        let out = repo.cmd("git", &["merge", "--no-commit", "topic"]);
        assert!(out.status.success(), "{}", report(&out));
        let merged = graph(repo.git(&["show", ":pnpm-lock.yaml"]).as_bytes());
        assert_eq!(
            merged["importers"]["apps/web"]["devDependencies"]["right"]["specifier"],
            "^1.0.0"
        );
    }
}

#[test]
fn driver_prefers_default_branch_pins_in_either_merge_direction() {
    let r = Repo::new();
    r.git(&["branch", "-m", "trunk"]);
    pin_right(&r, "1.1.0");
    r.commit("trunk pin");
    r.git(&["update-ref", "refs/remotes/origin/trunk", "HEAD"]);
    r.git(&[
        "symbolic-ref",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/trunk",
    ]);
    r.git(&["switch", "topic"]);
    pin_right(&r, "1.2.0");
    r.commit("topic pin");
    for (branch, incoming) in [("topic", "trunk"), ("trunk", "topic")] {
        r.git(&["switch", branch]);
        r.git(&["merge", "--no-commit", incoming]);
        let lock = graph(r.git(&["show", ":pnpm-lock.yaml"]).as_bytes());
        assert_eq!(
            lock["importers"]["apps/web"]["devDependencies"]["right"]["version"],
            "1.1.0"
        );
        r.git(&["merge", "--abort"]);
    }

    r.git(&[
        "config",
        "--local",
        "locksmith.mainline",
        "refs/heads/topic",
    ]);
    r.git(&["switch", "trunk"]);
    r.git(&["merge", "--no-commit", "topic"]);
    let lock = graph(r.git(&["show", ":pnpm-lock.yaml"]).as_bytes());
    assert_eq!(
        lock["importers"]["apps/web"]["devDependencies"]["right"]["version"],
        "1.2.0"
    );
    r.git(&["merge", "--abort"]);

    r.git(&[
        "config",
        "--local",
        "locksmith.mainline",
        "refs/heads/missing",
    ]);
    let result = r.cmd("git", &["merge", "--no-commit", "topic"]);
    assert!(!result.status.success());
    assert!(report(&result).contains("invalid locksmith.mainline \"refs/heads/missing\""));
}

#[test]
fn driver_prefers_ours_without_a_mainline() {
    let r = Repo::new();
    pin_right(&r, "1.1.0");
    r.commit("main pin");
    r.git(&["branch", "master"]);
    r.git(&["switch", "topic"]);
    pin_right(&r, "1.2.0");
    r.commit("topic pin");

    r.git(&["merge", "--no-commit", "main"]);
    let lock = graph(r.git(&["show", ":pnpm-lock.yaml"]).as_bytes());
    assert_eq!(
        lock["importers"]["apps/web"]["devDependencies"]["right"]["version"],
        "1.2.0"
    );
}

#[test]
fn driver_prefers_mainline_ancestor_pins_when_neither_side_is_the_tip() {
    let repo = Repo::new();
    pin_right(&repo, "1.1.0");
    repo.commit("mainline pin");
    repo.git(&["branch", "mainline-ancestor"]);
    repo.git(&["commit", "--allow-empty", "-m", "advance mainline"]);
    repo.git(&["config", "locksmith.mainline", "refs/heads/main"]);
    repo.git(&["switch", "topic"]);
    pin_right(&repo, "1.2.0");
    repo.commit("topic pin");
    repo.git(&["merge", "--no-commit", "mainline-ancestor"]);
    let lock = graph(repo.git(&["show", ":pnpm-lock.yaml"]).as_bytes());
    assert_eq!(
        lock["importers"]["apps/web"]["devDependencies"]["right"]["version"],
        "1.1.0"
    );
}

#[test]
fn rebase_replays_each_commit_against_its_own_parent() {
    let r = Repo::new();
    r.side("ours");
    pin_right(&r, "1.1.0");
    r.commit("main changes left and pins right");
    r.git(&["switch", "topic"]);
    pin_right(&r, "1.2.0");
    r.write("one", "keep first commit");
    r.commit("compatible pin");
    r.side("theirs");
    r.commit("require right 3");
    r.git(&["rebase", "main"]);
    let first = graph(r.git(&["show", "HEAD^:pnpm-lock.yaml"]).as_bytes());
    assert_eq!(
        first["importers"]["apps/web"]["devDependencies"]["right"]["version"],
        "1.1.0"
    );
    assert_both(graph(r.git(&["show", "HEAD:pnpm-lock.yaml"]).as_bytes()));
}

#[test]
fn rebase_reports_conflicted_manifest_and_retains_lock_stages() {
    let r = Repo::new();
    r.branches(|r, side| {
        let manifest = fs::read_to_string(r.0.path().join("apps/web/package.json")).unwrap();
        r.write(
            "apps/web/package.json",
            &manifest.replace("\"web\"", &format!("\"{side}\"")),
        );
    });
    r.git(&["switch", "topic"]);
    let result = r.cmd("git", &["rebase", "main"]);
    assert!(!result.status.success());
    assert!(report(&result).contains("apps/web/package.json"));
    assert_eq!(
        r.git(&["ls-files", "-u", "--", "pnpm-lock.yaml"])
            .lines()
            .count(),
        3
    );
}

#[test]
fn clean_text_fallback_still_requires_manual_acceptance() {
    let r = Repo::new();
    let path = "pnpm-lock.yaml";
    let original = r.git(&["show", "HEAD:pnpm-lock.yaml"]);
    let baseline = format!("# header\n\n{original}\n\n# footer\n");
    r.write(path, &baseline);
    r.commit("separate header and footer");
    r.git(&["branch", "-f", "topic", "HEAD"]);
    r.branches(|r, side| {
        let content = match side {
            "ours" => baseline.replace("# header", "# local header"),
            _ => baseline.replace("# footer", "# incoming footer"),
        };
        r.write(path, &content);
    });
    let result = r.cmd("git", &["merge", "--no-edit", "topic"]);
    assert!(!result.status.success());
    assert!(report(&result).contains("text merged cleanly"));
    let expected = baseline
        .replace("# header", "# local header")
        .replace("# footer", "# incoming footer");
    assert_eq!(fs::read_to_string(r.0.path().join(path)).unwrap(), expected);
    assert_eq!(r.git(&["ls-files", "-u", "--", path]).lines().count(), 3);
}

#[test]
fn git_merge_driver_obeys_the_invocations_environment_manager_policy() {
    let repo = Repo::new();
    repo.write("package.json", r#"{"packageManager":"pnpm@12.21.0"}"#);
    repo.write("pnpm-workspace.yaml", "packages: ['apps/*']\n");
    repo.commit("declare a manager without a bootstrap record");
    repo.git(&["branch", "-f", "topic", "HEAD"]);
    repo.branches(|_, _| {});
    let merge = || {
        let mut command = Command::new("git");
        command
            .current_dir(repo.0.path())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("pnpm_config_pm_on_fail")
            .env_remove("PNPM_CONFIG_PM_ON_FAIL")
            .args(["merge", "--no-commit", "--no-edit", "topic"]);
        command
    };
    let out = merge().output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", report(&out));
    assert!(
        report(&out).contains("packageManagerDependencies"),
        "{}",
        report(&out)
    );
    repo.git(&["merge", "--abort"]);
    let out = merge()
        .env("pnpm_config_pm_on_fail", "ignore")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", report(&out));
    assert_both(graph(repo.git(&["show", ":pnpm-lock.yaml"]).as_bytes()));
}

#[test]
fn an_unpinned_strict_merge_uses_unspecified_peer_policy_consistently() {
    let dir = tempfile::tempdir().unwrap();
    let manifest = json!({"dependencies":{"plugin":"1.0.0","host":"2.0.0"}});
    let raw = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"plugin":{"specifier":"1.0.0","version":"1.0.0(host@2.0.0)"},"host":{"specifier":"2.0.0","version":"2.0.0"}}}},"packages":{"plugin@1.0.0":{"resolution":{},"peerDependencies":{"host":"^1"}},"host@2.0.0":{"resolution":{}}},"snapshots":{"plugin@1.0.0(host@2.0.0)":{"dependencies":{"host":"2.0.0"}},"host@2.0.0":{}}});
    fs::write(dir.path().join("pnpm-lock.yaml"), raw.to_string()).unwrap();
    for (pinned, allowed, expected_code) in [
        (false, false, 1),
        (false, true, 1),
        (true, false, 1),
        (true, true, 0),
    ] {
        let mut cfg = json!({"strictPeerDependencies":true});
        if pinned {
            cfg["packageManager"] = json!("pnpm@10.34.9");
        }
        if allowed {
            cfg["peerDependencyRules"] = json!({"allowAny":["host"]});
        }
        let ctx = json!({"target":"ours","configuration":cfg,"configurations":[cfg,cfg,cfg],"patches":{},"manifests":{".":manifest}});
        fs::write(dir.path().join("ctx.json"), ctx.to_string()).unwrap();
        let out = Command::new(CLI)
            .current_dir(dir.path())
            .args([
                "merge",
                "pnpm-lock.yaml",
                "pnpm-lock.yaml",
                "pnpm-lock.yaml",
                "--context",
                "ctx.json",
            ])
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(expected_code),
            "pinned={pinned} allowed={allowed}: {}",
            report(&out)
        );
        if expected_code != 0 {
            assert!(String::from_utf8_lossy(&out.stderr).contains("peer"));
        }
    }
    fs::write(
        dir.path().join("pnpm-workspace.yaml"),
        "peerDependencyRules: { allowAny: [host] }\n",
    )
    .unwrap();
    let out = Command::new(CLI)
        .current_dir(dir.path())
        .args(["inspect", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", report(&out));
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["peerPolicy"], "unspecified");
    assert_eq!(r["peers"][0]["disposition"], "unknown");
}
