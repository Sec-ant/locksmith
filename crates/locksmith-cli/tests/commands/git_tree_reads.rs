use super::*;

#[test]
fn sha256_workspace_reads_manifests_from_packed_commits_and_ignores_gitlinks() {
    let repo = Repo(tempfile::tempdir().unwrap());
    repo.git(&["init", "-b", "main", "--object-format=sha256"]);
    repo.git(&["config", "user.name", "Test"]);
    repo.git(&["config", "user.email", "test@example.org"]);
    repo.git(&["config", "commit.gpgsign", "false"]);
    repo.write("package.json", "{}");
    repo.write("pnpm-workspace.yaml", "packages: ['apps/*']");
    repo.write("apps/web/package.json", "{}");
    repo.write("apps/docs/README.txt", "no manifest");
    repo.write(
        "pnpm-lock.yaml",
        "lockfileVersion: '9.0'\nimporters: {.: {}, apps/web: {}}\n",
    );
    repo.commit("initial SHA-256 project");
    let head = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&[
        "update-index",
        "--add",
        "--cacheinfo",
        "160000",
        head.trim(),
        "apps/submodule",
    ]);
    repo.git(&["commit", "-m", "record a gitlink"]);
    repo.git(&["gc", "--quiet"]);
    let expected = json!({".":{}, "apps/web":{}});
    for operation in ["repair", "converge"] {
        let out = repo.cmd(CLI, &[operation, "HEAD"]);
        assert!(out.status.success(), "{}", report(&out));
        assert_eq!(graph(&out.stdout)["importers"], expected);
    }
}

#[test]
fn repair_reports_a_missing_committed_member_manifest_object() {
    let repo = Repo::new();
    repo.write("missing.json", r#"{"name":"missing"}"#);
    let missing = repo.git(&["hash-object", "missing.json"]);
    repo.git(&[
        "update-index",
        "--add",
        "--cacheinfo",
        "100644",
        missing.trim(),
        "apps/missing/package.json",
    ]);
    let tree = repo.git(&["write-tree", "--missing-ok"]);
    let commit = repo.git(&[
        "commit-tree",
        tree.trim(),
        "-m",
        "member with unavailable blob",
    ]);
    let out = repo.cmd(CLI, &["repair", commit.trim()]);
    assert!(
        !out.status.success() && out.stdout.is_empty(),
        "{}",
        report(&out)
    );
    assert!(
        report(&out).contains(&format!(
            "missing manifest at {}:apps/missing/package.json",
            commit.trim()
        )),
        "{}",
        report(&out)
    );
}

#[test]
fn repair_rejects_missing_committed_workspace_directories() {
    for revision in ["HEAD:apps/web", "HEAD:apps", "HEAD^{tree}"] {
        let repo = Repo::new();
        let id = repo.git(&["rev-parse", revision]);
        let (prefix, rest) = id.trim().split_at(2);
        fs::remove_file(repo.0.path().join(".git/objects").join(prefix).join(rest)).unwrap();
        let out = repo.cmd(CLI, &["repair", "HEAD"]);
        assert!(
            !out.status.success() && out.stdout.is_empty(),
            "{revision}: {}",
            report(&out)
        );
        assert!(
            report(&out).contains("git") || report(&out).contains(id.trim()),
            "{revision}: {}",
            report(&out)
        );
    }
}

#[test]
fn repair_reports_replacing_a_workspace_tree_with_a_non_tree_object() {
    let repo = Repo::new();
    let tree = repo.git(&["rev-parse", "HEAD:apps/web"]);
    let blob = repo.git(&["rev-parse", "HEAD:package.json"]);
    repo.git(&["replace", "-f", tree.trim(), blob.trim()]);
    let out = repo.cmd(CLI, &["repair", "HEAD"]);
    assert!(
        !out.status.success() && out.stdout.is_empty(),
        "{}",
        report(&out)
    );
    assert!(report(&out).contains("not a tree"), "{}", report(&out));
}

#[test]
fn commands_follow_native_git_chained_manifest_replacements_and_depth_limit() {
    let repo = Repo::new();
    let root = repo.0.path();
    let member = "apps/web/package.json";
    let original_manifest = fs::read_to_string(root.join(member)).unwrap();
    let working_lock = fs::read_to_string(root.join("pnpm-lock.yaml")).unwrap();
    repo.side("ours");
    let first_replacement = fs::read_to_string(root.join(member)).unwrap();
    repo.side("theirs");
    let final_replacement = fs::read_to_string(root.join(member)).unwrap();
    let committed_lock = fs::read_to_string(root.join("pnpm-lock.yaml")).unwrap();
    repo.write(member, &original_manifest);
    repo.commit("lock described by the final replacement");
    repo.write("pnpm-lock.yaml", &working_lock);
    let original = repo.git(&["rev-parse", "HEAD:apps/web/package.json"]);
    let object = |text: &str| {
        repo.write("replacement.json", text);
        repo.git(&["hash-object", "-w", "replacement.json"])
    };
    let first = object(&first_replacement);
    let final_id = object(&final_replacement);
    repo.git(&["replace", original.trim(), first.trim()]);
    repo.git(&["replace", first.trim(), final_id.trim()]);
    assert_eq!(
        repo.git(&["cat-file", "blob", original.trim()]),
        final_replacement
    );
    let repaired = repo.cmd(CLI, &["repair", "HEAD"]);
    assert!(repaired.status.success(), "{}", report(&repaired));
    assert_eq!(graph(&repaired.stdout), graph(committed_lock.as_bytes()));
    let converged = repo.cmd(CLI, &["converge", "HEAD"]);
    assert!(converged.status.success(), "{}", report(&converged));
    assert_eq!(graph(&converged.stdout), graph(working_lock.as_bytes()));

    // Extend the chain beyond Git's depth limit. Repair must not return an
    // intermediate object after Git has refused the chain.
    let mut tail = final_id;
    for index in 0..4 {
        let next = object(&json!({"name":format!("replacement{index}")}).to_string());
        repo.git(&[
            "update-ref",
            &format!("refs/replace/{}", tail.trim()),
            next.trim(),
        ]);
        tail = next;
    }
    let native = repo.cmd("git", &["cat-file", "blob", original.trim()]);
    assert!(!native.status.success(), "{}", report(&native));
    let repaired = repo.cmd(CLI, &["repair", "HEAD"]);
    assert!(
        !repaired.status.success() && repaired.stdout.is_empty(),
        "{}",
        report(&repaired)
    );
}

#[test]
fn repair_walks_the_final_replacement_tree_in_a_chain() {
    let repo = Repo::new();
    let baseline = repo.git(&["rev-parse", "HEAD"]);
    let original = repo.git(&["rev-parse", "HEAD:apps"]);
    let mut lock = graph(&fs::read(repo.0.path().join("pnpm-lock.yaml")).unwrap());
    repo.write("apps/second/package.json", "{}");
    repo.commit("first replacement tree");
    let first = repo.git(&["rev-parse", "HEAD:apps"]);
    repo.write("apps/final/package.json", "{}");
    repo.commit("final replacement tree");
    let final_tree = repo.git(&["rev-parse", "HEAD:apps"]);
    repo.git(&["replace", original.trim(), first.trim()]);
    repo.git(&["replace", first.trim(), final_tree.trim()]);
    let native = repo.git(&["ls-tree", "-r", &format!("{}:apps", baseline.trim())]);
    assert!(native.contains("final/package.json"), "{native}");
    lock["importers"]["apps/second"] = json!({});
    lock["importers"]["apps/final"] = json!({});
    let repaired = repo.cmd(CLI, &["repair", baseline.trim()]);
    assert!(repaired.status.success(), "{}", report(&repaired));
    assert_eq!(graph(&repaired.stdout)["importers"], lock["importers"]);
}

#[test]
fn repair_honors_replacement_tree_ref_names_supported_by_native_git() {
    for form in ["canonical", "nested", "symbolic"] {
        let repo = Repo::new();
        let baseline = repo.git(&["rev-parse", "HEAD"]);
        let original = repo.git(&["rev-parse", "HEAD:apps"]);
        let mut expected = graph(&fs::read(repo.0.path().join("pnpm-lock.yaml")).unwrap());
        repo.write("apps/replaced/package.json", "{}");
        repo.commit("replacement workspace tree");
        let replacement = repo.git(&["rev-parse", "HEAD:apps"]);
        match form {
            "canonical" => {
                repo.git(&["replace", original.trim(), replacement.trim()]);
                repo.git(&["pack-refs", "--all"]);
            }
            "nested" => {
                repo.git(&[
                    "update-ref",
                    &format!("refs/replace/nested/{}", original.trim()),
                    replacement.trim(),
                ]);
                repo.git(&["pack-refs", "--all"]);
            }
            "symbolic" => {
                repo.git(&["update-ref", "refs/tags/workspace-tree", replacement.trim()]);
                repo.git(&[
                    "symbolic-ref",
                    &format!("refs/replace/{}", original.trim()),
                    "refs/tags/workspace-tree",
                ]);
            }
            _ => unreachable!(),
        }
        let native = repo.git(&["ls-tree", "-r", &format!("{}:apps", baseline.trim())]);
        assert!(native.contains("replaced/package.json"), "{form}: {native}");
        expected["importers"]["apps/replaced"] = json!({});
        let repaired = repo.cmd(CLI, &["repair", baseline.trim()]);
        assert!(repaired.status.success(), "{form}: {}", report(&repaired));
        assert_eq!(
            graph(&repaired.stdout)["importers"],
            expected["importers"],
            "{form}"
        );

        // Disabling replacements restores the nominal tree, independently
        // of how any replacement refs happen to be named.
        repo.git(&["config", "core.useReplaceRefs", "false"]);
        let native = repo.git(&["ls-tree", "-r", &format!("{}:apps", baseline.trim())]);
        assert!(
            !native.contains("replaced/package.json"),
            "{form}: {native}"
        );
        let repaired = repo.cmd(CLI, &["repair", baseline.trim()]);
        assert!(repaired.status.success(), "{form}: {}", report(&repaired));
        expected["importers"]
            .as_object_mut()
            .unwrap()
            .remove("apps/replaced");
        assert_eq!(
            graph(&repaired.stdout)["importers"],
            expected["importers"],
            "{form}"
        );
    }
}

#[test]
fn repair_uses_native_revision_resolution_with_reference_namespaces() {
    let repo = Repo::new();
    let root = repo.0.path();
    let native = repo.git(&["rev-parse", "HEAD"]);
    let lock = fs::read(root.join("pnpm-lock.yaml")).unwrap();
    repo.side("ours");
    repo.commit("namespaced branch tip");
    let namespaced = repo.git(&["rev-parse", "HEAD"]);
    assert_ne!(native, namespaced);
    repo.git(&[
        "update-ref",
        "refs/namespaces/foo/refs/heads/main",
        namespaced.trim(),
    ]);
    repo.git(&["update-ref", "refs/heads/main", native.trim()]);
    let run = |exe: &str, args: &[&str]| {
        Command::new(exe)
            .current_dir(root)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_NAMESPACE", "foo")
            .output()
            .unwrap()
    };
    let selected = run("git", &["rev-parse", "--verify", "main^{commit}"]);
    assert!(selected.status.success(), "{}", report(&selected));
    assert_eq!(String::from_utf8_lossy(&selected.stdout), native);
    let repaired = run(CLI, &["repair", "main"]);
    assert!(repaired.status.success(), "{}", report(&repaired));
    assert_eq!(graph(&repaired.stdout), graph(&lock));
}

#[test]
fn repair_respects_relative_and_absolute_shallow_file_paths() {
    let repo = Repo::new();
    let root = repo.0.path();
    let healthy = repo.git(&["show", "HEAD:pnpm-lock.yaml"]);
    let parent = repo.git(&["rev-parse", "HEAD"]);
    let mut damaged = graph(healthy.as_bytes());
    damaged["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("left@1.0.0")
        .unwrap();
    repo.write("pnpm-lock.yaml", &damaged.to_string());
    repo.commit("tip requiring parent evidence");
    let tip = repo.git(&["rev-parse", "HEAD"]);
    repo.write("boundary", &tip);
    // The file comes from the command's cwd, not .git, and the parent
    // object is actually available for ordinary nonshallow repair.
    repo.git(&["cat-file", "-e", parent.trim()]);
    let normal = repo.cmd(CLI, &["repair", "HEAD"]);
    assert!(normal.status.success(), "{}", report(&normal));
    assert_eq!(graph(&normal.stdout), graph(healthy.as_bytes()));
    for boundary in [std::path::PathBuf::from("boundary"), root.join("boundary")] {
        let run = |exe: &str, args: &[&str]| {
            Command::new(exe)
                .current_dir(root)
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_SHALLOW_FILE", &boundary)
                .output()
                .unwrap()
        };
        let native = run("git", &["rev-list", "--parents", "-1", "HEAD"]);
        assert!(native.status.success(), "{}", report(&native));
        assert_eq!(String::from_utf8_lossy(&native.stdout), tip);
        let native = run("git", &["rev-parse", "--verify", "HEAD^^{commit}"]);
        assert!(!native.status.success(), "{}", report(&native));
        for revision in ["HEAD^", "HEAD"] {
            let repaired = run(CLI, &["repair", revision]);
            assert!(
                !repaired.status.success() && repaired.stdout.is_empty(),
                "{boundary:?}: {revision}: {}",
                report(&repaired)
            );
        }
    }
}

#[test]
fn repair_reports_invalid_promisor_configuration() {
    let repo = Repo::new();
    repo.git(&["config", "remote.origin.promisor", "not-a-boolean"]);
    let out = repo.cmd(CLI, &["repair", "HEAD"]);
    assert!(!out.status.success(), "{}", report(&out));
    assert!(
        report(&out).contains("not-a-boolean") && report(&out).contains("promisor"),
        "{}",
        report(&out)
    );
}

#[test]
fn repair_uses_the_committed_repository_without_a_worktree() {
    let source = Repo::new();
    let original = source.git(&["show", "HEAD:pnpm-lock.yaml"]);
    let mut damaged = graph(original.as_bytes());
    damaged["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("left@1.0.0")
        .unwrap();
    source.write("pnpm-lock.yaml", &damaged.to_string());
    source.commit("drop a live snapshot");
    let bare = Repo(tempfile::tempdir().unwrap());
    source.git(&[
        "clone",
        "--bare",
        source.0.path().to_str().unwrap(),
        bare.0.path().to_str().unwrap(),
    ]);
    let out = bare.cmd(CLI, &["repair", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(graph(&out.stdout), graph(original.as_bytes()));
}

#[test]
fn repair_preserves_members_across_large_committed_workspaces() {
    let repo = Repo::new();
    repo.write("apps/target/package.json", "{}");
    let mut lock = graph(&fs::read(repo.0.path().join("pnpm-lock.yaml")).unwrap());
    lock["importers"]["apps/target"] = json!({});
    for index in 0..513 {
        let id = format!("apps/member{index:03}");
        let (manifest, importer) = if index % 2 == 0 {
            (
                json!({"dependencies":{"target":"link:../target"}}),
                json!({"dependencies":{"target":{"specifier":"link:../target","version":"link:../target"}}}),
            )
        } else {
            (json!({}), json!({}))
        };
        repo.write(&format!("{id}/package.json"), &manifest.to_string());
        lock["importers"][id] = importer;
    }
    repo.write("pnpm-lock.yaml", &lock.to_string());
    repo.commit("large workspace");
    repo.git(&["gc", "--quiet"]);
    for operation in ["repair", "converge"] {
        let out = repo.cmd(CLI, &[operation, "HEAD"]);
        assert!(out.status.success(), "{}", report(&out));
        assert_eq!(graph(&out.stdout)["importers"], lock["importers"]);
    }
}

#[test]
fn committed_workspace_discovers_a_member_with_its_own_nested_members() {
    let repo = Repo::new();
    repo.write(
        "pnpm-workspace.yaml",
        "packages: ['apps/*', 'apps/*/children/*']",
    );
    repo.write("apps/web/children/inner/package.json", "{}");
    let mut lock = graph(&fs::read(repo.0.path().join("pnpm-lock.yaml")).unwrap());
    lock["importers"]["apps/web/children/inner"] = json!({});
    repo.write("pnpm-lock.yaml", &lock.to_string());
    repo.commit("nested members");
    for operation in ["repair", "converge"] {
        let out = repo.cmd(CLI, &[operation, "HEAD"]);
        assert!(out.status.success(), "{}", report(&out));
        assert_eq!(graph(&out.stdout)["importers"], lock["importers"]);
    }
}

#[test]
fn repair_reads_legacy_commits_and_trees_recognized_by_git() {
    let repo = Repo::new();
    let original = repo.git(&["show", "HEAD:pnpm-lock.yaml"]);
    let expected = graph(original.as_bytes());
    let parent = repo.git(&["rev-parse", "HEAD"]);
    let mut damaged = expected.clone();
    damaged["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("left@1.0.0")
        .unwrap();
    repo.write("pnpm-lock.yaml", &damaged.to_string());
    repo.git(&["add", "pnpm-lock.yaml"]);
    let tree = repo.git(&["write-tree"]);
    // Git can read the commits surviving some old/imported histories despite
    // their incomplete author/committer metadata.
    repo.write(
        "imported-commit",
        &format!(
            "tree {}\nparent {}\n\nimported\n",
            tree.trim(),
            parent.trim()
        ),
    );
    let commit = repo.git(&[
        "hash-object",
        "--literally",
        "-w",
        "-t",
        "commit",
        "imported-commit",
    ]);
    let out = repo.cmd(CLI, &["repair", commit.trim()]);
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(graph(&out.stdout), expected);

    // Git accepts octal modes with excess leading zeroes in tree objects.
    // Such historical objects are readable through Git's tree listing.
    for tree_path in ["HEAD^{tree}", "HEAD:apps"] {
        let original = repo.git(&["rev-parse", tree_path]);
        let raw = repo.cmd("git", &["cat-file", "tree", original.trim()]);
        assert!(raw.status.success(), "{}", report(&raw));
        let mut legacy = b"000000000000".to_vec();
        legacy.extend(raw.stdout);
        fs::write(repo.0.path().join("imported-tree"), legacy).unwrap();
        let tree = repo.git(&[
            "hash-object",
            "--literally",
            "-w",
            "-t",
            "tree",
            "imported-tree",
        ]);
        repo.git(&["replace", original.trim(), tree.trim()]);
        let out = repo.cmd(CLI, &["repair", "HEAD"]);
        assert!(out.status.success(), "{}", report(&out));
        assert_eq!(graph(&out.stdout), expected);
        repo.git(&["replace", "-d", original.trim()]);
    }
}

#[test]
fn repair_ignores_non_member_manifests_and_directories_named_like_manifests() {
    let repo = Repo::new();
    repo.write(
        "pnpm-workspace.yaml",
        "packages: ['apps/*/children/*', 'docs/*']",
    );
    repo.write("apps/web/children/inner/package.json", "{}");
    repo.write(
        "docs/example/package.json/README.md",
        "a directory, not a manifest",
    );
    let lock = json!({"lockfileVersion":"9.0","importers":{".":{},"apps/web/children/inner":{}}});
    repo.write("pnpm-lock.yaml", &lock.to_string());
    repo.commit("only the nested importer is a member");
    let out = repo.cmd(CLI, &["repair", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(graph(&out.stdout)["importers"], lock["importers"]);
}

#[test]
fn converge_accepts_workspace_patterns_matching_no_members() {
    let repo = Repo::new();
    repo.write("pnpm-workspace.yaml", "packages: ['unused/*']");
    let lock = json!({"lockfileVersion":"9.0","importers":{".":{}}});
    repo.write("pnpm-lock.yaml", &lock.to_string());
    repo.commit("empty workspace");
    let out = repo.cmd(CLI, &["converge", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(graph(&out.stdout)["importers"], lock["importers"]);
}

#[test]
fn reading_a_partial_clone_leaves_unrelated_historical_blobs_on_the_remote() {
    check_partial_clone(false);
}

#[test]
fn repair_reports_the_git_error_when_a_promisor_remote_is_unreachable() {
    let source = Repo::new();
    let lock_oid = source.git(&["rev-parse", "HEAD:pnpm-lock.yaml"]);
    source.git(&["config", "uploadpack.allowFilter", "true"]);
    let clone = Repo(tempfile::tempdir().unwrap());
    source.git(&[
        "clone",
        "--no-local",
        "--no-checkout",
        "--filter=blob:none",
        source.0.path().to_str().unwrap(),
        clone.0.path().to_str().unwrap(),
    ]);
    let unavailable = source.0.path().join("unreachable-promisor.git");
    clone.git(&["remote", "set-url", "origin", unavailable.to_str().unwrap()]);
    let result = Command::new(CLI)
        .current_dir(clone.0.path())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_NO_LAZY_FETCH", "0")
        .args(["repair", "HEAD"])
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(
        !result.status.success() && result.stdout.is_empty(),
        "{error}"
    );
    assert!(error.contains(unavailable.to_str().unwrap()), "{error}");
    assert!(error.contains(lock_oid.trim()), "{error}");
}

#[test]
fn converge_reads_missing_manifests_from_a_filter_only_remote() {
    check_partial_clone(true);
}

#[test]
fn a_blobless_clone_fetches_missing_workspace_manifests_together() {
    let source = Repo::new();
    let manifests = |version: &str| {
        for i in 0..12 {
            source.write(
                &format!("apps/pkg{i}/package.json"),
                &json!({"name":format!("pkg{i}"),"version":version}).to_string(),
            );
        }
    };
    manifests("1.0.0");
    source.commit("add workspace packages");
    let baseline = source.git(&["rev-parse", "HEAD"]);
    manifests("2.0.0");
    source.commit("change all workspace manifests");
    source.git(&["config", "uploadpack.allowFilter", "true"]);
    for promisor in ["true", "yes", "implicit", "legacy", "repeated"] {
        let clone = Repo(tempfile::tempdir().unwrap());
        source.git(&[
            "clone",
            "--no-local",
            "--filter=blob:none",
            source.0.path().to_str().unwrap(),
            clone.0.path().to_str().unwrap(),
        ]);
        match promisor {
            "implicit" => {
                clone.git(&["config", "--unset", "remote.origin.promisor"]);
                use std::io::Write;
                let mut config = fs::OpenOptions::new()
                    .append(true)
                    .open(clone.0.path().join(".git/config"))
                    .unwrap();
                writeln!(config, "[remote \"origin\"]\n\tpromisor").unwrap();
            }
            "legacy" => {
                clone.git(&["config", "--unset", "remote.origin.promisor"]);
                clone.git(&["config", "extensions.partialclone", "origin"]);
            }
            "repeated" => {
                clone.git(&["config", "--add", "remote.origin.promisor", "false"]);
            }
            value => {
                clone.git(&["config", "remote.origin.promisor", value]);
            }
        }
        let trace = clone.0.path().join("trace.jsonl");
        let result = Command::new(CLI)
            .current_dir(clone.0.path())
            .env("GIT_TRACE2_EVENT", &trace)
            .env("GIT_NO_LAZY_FETCH", "0")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["repair", baseline.trim()])
            .output()
            .unwrap();
        assert!(result.status.success(), "{}", report(&result));
        let lock = graph(&result.stdout);
        let importers = lock["importers"].as_object().unwrap();
        let expected: std::collections::BTreeSet<_> = [".".to_owned(), "apps/web".to_owned()]
            .into_iter()
            .chain((0..12).map(|i| format!("apps/pkg{i}")))
            .collect();
        assert_eq!(
            importers
                .keys()
                .cloned()
                .collect::<std::collections::BTreeSet<_>>(),
            expected,
            "complete workspace membership with {promisor} config"
        );
        let events = fs::read_to_string(trace).unwrap();
        let sessions = events
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|e| e["event"] == "cmd_name" && e["name"] == "upload-pack")
            .count();
        assert_eq!(
            sessions, 1,
            "server sessions needed to retrieve twelve manifests with {promisor} config"
        );
    }
}

#[cfg(unix)]
#[test]
fn committed_directory_links_preserve_aliases_and_stop_at_physical_ancestors() {
    use std::os::unix::fs::symlink;
    let repo = Repo::new();
    repo.write("pnpm-workspace.yaml", "packages: ['apps/**']\n");
    repo.write("one/package.json", "{}");
    repo.write("two/package.json", "{}");
    symlink("../two", repo.0.path().join("one/to-two")).unwrap();
    symlink("../one", repo.0.path().join("two/to-one")).unwrap();
    for alias in ["a", "b"] {
        symlink("../one", repo.0.path().join("apps").join(alias)).unwrap();
    }
    repo.git(&["add", "."]);
    // Store raw paths in the index even on filesystems that cannot check them out.
    repo.stage_blob("120000", b"apps/raw", b"../raw-\xff");
    repo.stage_blob("100644", b"raw-\xff/package.json", br#"{"name":"raw"}"#);
    repo.git(&["commit", "-m", "aliases, a directory cycle and a raw path"]);
    let mut cmd = Command::new(CLI);
    cmd.current_dir(repo.0.path()).args(["repair", "HEAD"]);
    let out = output_with_timeout(&mut cmd);
    assert!(out.status.success(), "{}", report(&out));
    let doc = graph(&out.stdout);
    let ids: Vec<_> = doc["importers"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let expected = std::collections::BTreeSet::from([
        ".",
        "apps/web",
        "apps/a",
        "apps/b",
        "apps/a/to-two",
        "apps/b/to-two",
        "apps/raw",
    ]);
    assert_eq!(
        ids.into_iter().collect::<std::collections::BTreeSet<_>>(),
        expected
    );
}

#[cfg(unix)]
#[test]
fn repair_reads_the_committed_target_of_a_workspace_directory_link() {
    let r = Repo::new();
    r.write(
        "sources/tool/package.json",
        r#"{"name":"tool","dependencies":{"leaf":"link:../../leaf"}}"#,
    );
    let mut doc = graph(r.git(&["show", "HEAD:pnpm-lock.yaml"]).as_bytes());
    for (id, target) in [
        ("apps/tool", "../sources/tool"),
        ("apps/alias", "./../sources/./tool"),
    ] {
        std::os::unix::fs::symlink(target, r.0.path().join(id)).unwrap();
        doc["importers"][id] = json!({"dependencies":{"leaf":{"specifier":"link:../../leaf","version":"link:../../leaf"}}});
    }
    std::os::unix::fs::symlink("./../apps", r.0.path().join("apps/ancestor")).unwrap();
    std::os::unix::fs::symlink("./self", r.0.path().join("apps/self")).unwrap();
    let source = doc.to_string();
    r.write("pnpm-lock.yaml", &source);
    r.commit("include linked workspace");
    fs::remove_file(r.0.path().join("apps/tool")).unwrap();
    fs::remove_file(r.0.path().join("apps/alias")).unwrap();
    r.write("sources/tool/package.json", "{}");
    let out = r.cmd(CLI, &["repair", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(out.stdout, source.as_bytes());
    std::os::unix::fs::symlink("../../outside", r.0.path().join("apps/escape")).unwrap();
    r.commit("record an external workspace link");
    let outside = r.cmd(CLI, &["repair", "HEAD"]);
    assert!(!outside.status.success());
    assert!(
        report(&outside).contains("leaves the committed Git tree"),
        "{}",
        report(&outside)
    );
}

#[cfg(unix)]
#[test]
fn only_non_utf8_conflicts_reached_through_a_manifest_link_block_the_driver() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    for linked in [true, false] {
        let r = Repo::new();
        // Construct the raw tree entries in Git's index. Some filesystems cannot
        // check out the target filename even though Git can merge its revisions.
        let target = b"tool-\xff.json";
        r.stage_blob(
            "120000",
            b"apps/tool/package.json",
            if linked {
                b"../../tool-\xff.json"
            } else {
                b"../../package.json"
            },
        );
        let revision = |side: &str, parent: &str| {
            r.side(side);
            r.git(&["add", "apps/web/package.json", "pnpm-lock.yaml"]);
            if side == "theirs" {
                let out = Command::new("git")
                    .current_dir(r.0.path())
                    .args(["update-index", "--force-remove", "--"])
                    .arg(OsStr::from_bytes(target))
                    .output()
                    .unwrap();
                assert!(out.status.success(), "{}", report(&out));
            } else {
                r.stage_blob(
                    "100644",
                    target,
                    json!({"name":side}).to_string().as_bytes(),
                );
            }
            fs::copy(r.0.path().join("pnpm-lock.yaml"), r.0.path().join(side)).unwrap();
            let tree = r.git(&["write-tree"]);
            r.git(&["commit-tree", tree.trim(), "-p", parent, "-m", side])
                .trim()
                .to_owned()
        };
        let base = revision("base", "HEAD");
        let ours = revision("ours", &base);
        let theirs = revision("theirs", &base);
        r.git(&["update-ref", "refs/heads/main", &ours]);
        let out = Command::new(CLI)
            .current_dir(r.0.path())
            .env(format!("GITHEAD_{theirs}"), "theirs")
            .args(["driver", "run", "base", "ours", "theirs", "pnpm-lock.yaml"])
            .output()
            .unwrap();
        assert_eq!(out.status.success(), !linked, "{}", report(&out));
        if linked {
            assert!(
                report(&out).contains("resolve dependency configuration first"),
                "{}",
                report(&out)
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn a_shadowed_workspace_manifest_is_never_followed() {
    let r = Repo::new();
    std::os::unix::fs::symlink(
        "/unused-manifest",
        r.0.path().join("apps/web/package.json5"),
    )
    .unwrap();
    r.commit("add a lower-priority manifest link");
    let out = r.cmd(CLI, &["repair", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));

    let r = Repo::new();
    r.write("outside/unused.json", "{}");
    std::os::unix::fs::symlink(
        "../../outside/unused.json",
        r.0.path().join("apps/web/package.json5"),
    )
    .unwrap();
    std::os::unix::fs::symlink("outside/unused.json", r.0.path().join("package.json5")).unwrap();
    r.commit("link the lower-priority manifest");
    r.git(&["branch", "-f", "topic", "HEAD"]);
    r.branches(|r, side| r.write("outside/unused.json", &json!({"side":side}).to_string()));
    let out = r.cmd("git", &["merge", "--no-edit", "topic"]);
    assert!(!out.status.success());
    assert_eq!(
        r.git(&["diff", "--name-only", "--diff-filter=U"]).trim(),
        "outside/unused.json",
        "{}",
        report(&out)
    );
}

#[cfg(unix)]
#[test]
fn a_lower_priority_manifest_name_can_also_link_a_nested_member_directory() {
    let r = Repo::new();
    r.write(
        "pnpm-workspace.yaml",
        "packages: ['apps/*', 'apps/web/package.json5/*', '!apps/[a/b]']\npmOnFail: ignore\n",
    );
    r.write(
        "sources/collection/nested/package.json",
        r#"{"name":"nested"}"#,
    );
    std::os::unix::fs::symlink(
        "../../sources/collection",
        r.0.path().join("apps/web/package.json5"),
    )
    .unwrap();
    r.commit("add nested workspace member");
    let out = r.cmd(CLI, &["repair", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    assert!(
        graph(&out.stdout)["importers"]
            .get("apps/web/package.json5/nested")
            .is_some()
    );
}

#[cfg(unix)]
#[test]
fn an_unresolved_member_directory_link_blocks_the_lock_even_if_the_preview_has_no_manifest() {
    let r = Repo::new();
    for path in ["old", "empty", "member"] {
        r.write(&format!("sources/{path}/readme"), "tracked");
    }
    r.write("sources/member/package.json", r#"{"name":"member"}"#);
    let link = r.0.path().join("apps/tool");
    std::os::unix::fs::symlink("../sources/old", &link).unwrap();
    r.commit("link to an empty member");
    r.git(&["branch", "-f", "topic", "HEAD"]);
    r.branches(|_, side| {
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(
            if side == "ours" {
                "../sources/empty"
            } else {
                "../sources/member"
            },
            &link,
        )
        .unwrap();
    });
    let out = r.cmd("git", &["merge", "--no-edit", "topic"]);
    assert!(!out.status.success());
    assert!(
        r.git(&["diff", "--name-only", "--diff-filter=U"])
            .lines()
            .any(|p| p == "pnpm-lock.yaml"),
        "{}",
        report(&out)
    );
}

#[cfg(unix)]
#[test]
fn an_untracked_link_through_a_regular_file_is_not_a_workspace_directory() {
    let repo = Repo::new();
    repo.write("file", "not a directory");
    std::os::unix::fs::symlink("../file/child", repo.0.path().join("apps/broken")).unwrap();
    for args in [["converge", "HEAD"], ["validate", "--workspace"]] {
        let out = repo.cmd(CLI, &args);
        assert!(out.status.success(), "{}", report(&out));
    }
}

#[cfg(unix)]
#[test]
fn converge_ignores_a_cyclic_directory_symlink_like_pnpm() {
    let r = Repo::new();
    std::os::unix::fs::symlink("self", r.0.path().join("apps/self")).unwrap();
    r.commit("add a symlink cycle");
    let out = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
}

#[cfg(unix)]
#[test]
fn a_conflicted_target_manifest_keeps_its_linked_workspaces_lock_unmerged() {
    let r = Repo::new();
    r.write("sources/tool/package.json", r#"{"name":"tool"}"#);
    std::os::unix::fs::symlink("../sources/tool", r.0.path().join("apps/tool")).unwrap();
    r.commit("link the workspace");
    r.git(&["branch", "-f", "topic", "HEAD"]);
    r.branches(|r, side| {
        if side == "ours" {
            r.write("sources/tool/package.json", r#"{"name":"renamed-tool"}"#);
        } else {
            fs::remove_file(r.0.path().join("sources/tool/package.json")).unwrap();
        }
        let mut doc = graph(&fs::read(r.0.path().join("pnpm-lock.yaml")).unwrap());
        if side == "ours" {
            doc["importers"]["apps/tool"] = json!({});
        }
        r.write("pnpm-lock.yaml", &doc.to_string());
    });
    let merge = r.cmd("git", &["merge", "--no-edit", "topic"]);
    assert!(!merge.status.success());
    assert!(
        r.git(&["diff", "--name-only", "--diff-filter=U"])
            .lines()
            .any(|p| p == "pnpm-lock.yaml"),
        "{}",
        report(&merge)
    );
    assert!(
        report(&merge).contains("sources/tool/package.json"),
        "{}",
        report(&merge)
    );
}

#[cfg(unix)]
#[test]
fn converge_checks_the_installed_importer_for_a_new_working_directory_link() {
    for assumed_unchanged in [false, true] {
        let r = Repo::new();
        r.write(
            "sources/tool/package.json",
            r#"{"name":"tool","dependencies":{"local":"link:../../local"}}"#,
        );
        if assumed_unchanged {
            r.write("apps/tool", "regular file in the index");
            r.commit("track an ordinary file");
            r.git(&["update-index", "--assume-unchanged", "apps/tool"]);
            fs::remove_file(r.0.path().join("apps/tool")).unwrap();
        }
        std::os::unix::fs::symlink("../sources/tool", r.0.path().join("apps/tool")).unwrap();
        let out = r.cmd(CLI, &["converge", "HEAD"]);
        assert_eq!(out.status.code(), Some(2), "{}", report(&out));
        assert!(report(&out).contains("apps/tool"));
        let mut doc = graph(r.git(&["show", "HEAD:pnpm-lock.yaml"]).as_bytes());
        doc["importers"]["apps/tool"] = json!({"dependencies":{"local":{"specifier":"link:../../local","version":"link:../../local"}}});
        r.write("pnpm-lock.yaml", &doc.to_string());
        let out = r.cmd(CLI, &["converge", "HEAD"]);
        assert!(out.status.success(), "{}", report(&out));
        let importer = &graph(&out.stdout)["importers"]["apps/tool"];
        assert_eq!(
            importer["dependencies"]["local"]["version"],
            "link:../../local"
        );
    }
}

#[cfg(unix)]
#[test]
fn git_workspace_commands_ignore_unrelated_non_utf8_tree_entries() {
    use std::os::unix::ffi::OsStrExt;
    let r = Repo::new();
    let blob = r.git(&["rev-parse", "HEAD:package.json"]);
    let out = Command::new("git")
        .current_dir(r.0.path())
        .args([
            "update-index",
            "--add",
            "--cacheinfo",
            "100644",
            blob.trim(),
        ])
        .arg(std::ffi::OsStr::from_bytes(b"archive-\xff.bin"))
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", report(&out));
    r.stage_blob(
        "100644",
        b"apps/web/extra-\xff.bin",
        b"unrelated leaf asset",
    );
    r.git(&["commit", "-m", "track a binary asset"]);
    for operation in ["repair", "converge"] {
        let out = r.cmd(CLI, &[operation, "HEAD"]);
        assert!(out.status.success(), "{}", report(&out));
    }
}

fn check_partial_clone(multiple_remotes: bool) {
    let repo = Repo::new();
    repo.write("unrelated/src.txt", "old source");
    repo.write("excluded/package.json", r#"{"name":"unused-old"}"#);
    repo.commit("baseline files");
    let baseline = repo.git(&["rev-parse", "HEAD"]);
    let other = repo.git(&["rev-parse", "HEAD:unrelated/src.txt"]);
    let excluded = repo.git(&["rev-parse", "HEAD:excluded/package.json"]);
    // All three historical blobs are missing after a blobless checkout.
    repo.write(
        "apps/web/package.json",
        &repo
            .git(&["show", "HEAD:apps/web/package.json"])
            .replace("web", "renamed"),
    );
    repo.write("unrelated/src.txt", "new source");
    repo.write("excluded/package.json", r#"{"name":"unused-new"}"#);
    repo.commit("change both members and unrelated files");
    repo.git(&["config", "uploadpack.allowFilter", "true"]);
    let clone = Repo(tempfile::tempdir().unwrap());
    let origin = repo.0.path().to_str().unwrap();
    repo.git(&[
        "clone",
        "--no-local",
        "--filter=blob:none",
        origin,
        clone.0.path().to_str().unwrap(),
    ]);
    if multiple_remotes {
        let empty = repo.0.path().join(".git/empty.git");
        let empty = empty.to_str().unwrap();
        repo.git(&["init", "--bare", empty]);
        clone.git(&["config", "--unset", "remote.origin.promisor"]);
        clone.git(&["remote", "add", "empty", empty]);
        clone.git(&["config", "remote.empty.promisor", "true"]);

        // Both remotes lack the manifest until origin points back to the source.
        clone.git(&["remote", "set-url", "origin", empty]);
        let failed = clone.cmd(CLI, &["converge", baseline.trim()]);
        assert!(!failed.status.success());
        assert!(failed.stdout.is_empty());
        clone.git(&["remote", "set-url", "origin", origin]);
    }
    let result = clone.cmd(CLI, &["converge", baseline.trim()]);
    assert!(result.status.success(), "{}", report(&result));
    let missing = clone.git(&["rev-list", "--objects", "--missing=print", baseline.trim()]);
    for oid in [other, excluded] {
        assert!(
            missing
                .lines()
                .any(|line| line.strip_prefix('?') == Some(oid.trim()))
        );
    }
}
