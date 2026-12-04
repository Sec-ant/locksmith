use super::*;

#[test]
fn reading_a_partial_clone_leaves_unrelated_historical_blobs_on_the_remote() {
    check_partial_clone(false);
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
    let clone = Repo(tempfile::tempdir().unwrap());
    source.git(&[
        "clone",
        "--no-local",
        "--filter=blob:none",
        source.0.path().to_str().unwrap(),
        clone.0.path().to_str().unwrap(),
    ]);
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
    assert!(
        graph(&result.stdout)["importers"]
            .get("apps/pkg11")
            .is_some()
    );
    let events = fs::read_to_string(trace).unwrap();
    let sessions = events
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|e| e["event"] == "cmd_name" && e["name"] == "upload-pack")
        .count();
    assert_eq!(
        sessions, 1,
        "server sessions needed to retrieve twelve manifests"
    );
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
