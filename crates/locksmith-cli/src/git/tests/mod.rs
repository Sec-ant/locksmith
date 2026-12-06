use super::*;

fn fixture_git(path: &std::path::Path) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(path)
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap())
        .env("HOME", path)
        .env("XDG_CONFIG_HOME", path)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ATTR_NOSYSTEM", "1");
    command
}

#[test]
fn revision_open_disables_the_local_backend_for_incompatible_namespaces() {
    const CHILD: &str = "LOCKSMITH_TEST_REPLACEMENT_NAMESPACE";
    // Run the actual cwd-based discovery path without mutating the working
    // directory or environment of the other tests.
    if let Ok(namespace) = env::var(CHILD) {
        if namespace == "refs/other/" {
            assert!(gix::discover_with_environment_overrides(".").is_ok());
        }
        let (commit, prefix, blobs) = Blobs::open_revision("HEAD", &[], &[]).unwrap();
        assert_eq!(commit, output(&["rev-parse", "HEAD"]).unwrap().trim());
        assert!(prefix.is_empty());
        assert!(blobs.local_repo().is_none());
        println!("verified native backend");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let git = || fixture_git(dir.path());
    checked(git().args(["init", "-q"])).unwrap();
    checked(git().args([
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.org",
        "commit",
        "--allow-empty",
        "-qm",
        "fixture",
    ]))
    .unwrap();
    for namespace in ["refs/other/", "/invalid"] {
        checked(git().args(["config", "gitoxide.objects.replaceRefBase", namespace])).unwrap();
        let mut child = Command::new(env::current_exe().unwrap());
        child
            .current_dir(dir.path())
            .env_clear()
            .env("PATH", env::var_os("PATH").unwrap())
            .env("HOME", dir.path())
            .env("XDG_CONFIG_HOME", dir.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(CHILD, namespace)
            .args([
                "--exact",
                "git::tests::revision_open_disables_the_local_backend_for_incompatible_namespaces",
                "--nocapture",
            ]);
        if let Some(profile) = env::var_os("LLVM_PROFILE_FILE") {
            child.env("LLVM_PROFILE_FILE", profile);
        }
        let result = checked(&mut child).unwrap();
        assert!(result.contains("verified native backend"), "{result}");
    }
}

#[test]
fn blobs_stays_synchronized_after_non_blob_object() {
    let dir = tempfile::tempdir().unwrap();
    let git = || fixture_git(dir.path());
    checked(git().args(["init", "-q"])).unwrap();
    let contents = "known blob contents\n";
    std::fs::write(dir.path().join("fixture.txt"), contents).unwrap();
    checked(git().args(["add", "fixture.txt"])).unwrap();
    checked(git().args([
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.org",
        "commit",
        "-qm",
        "fixture",
    ]))
    .unwrap();

    let head = checked(git().args(["rev-parse", "HEAD"])).unwrap();
    let tree = checked(git().args(["rev-parse", "HEAD^{tree}"])).unwrap();
    let file = checked(git().args(["rev-parse", "HEAD:fixture.txt"])).unwrap();
    checked(git().args([
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.org",
        "tag",
        "-am",
        "tagged",
        "v1",
    ]))
    .unwrap();
    let tag = checked(git().args(["rev-parse", "v1"])).unwrap();
    for use_local in [false, true] {
        let mut blobs = Blobs::spawn(git, &[], &[]).unwrap();
        if use_local {
            blobs.local = local::LocalRepo::from_repo(
                gix::open_opts(dir.path(), gix::open::Options::isolated()).unwrap(),
                String::new(),
            );
            assert_eq!(
                blobs.tree_subdir_oid(head.trim(), "").unwrap().as_deref(),
                Some(tree.trim())
            );
            // A blob, or a missing pathname, cannot identify a subtree.
            assert!(
                blobs
                    .tree_subdir_oid(head.trim(), "fixture.txt")
                    .unwrap()
                    .is_none()
            );
            assert!(
                blobs
                    .tree_subdir_oid(head.trim(), "missing")
                    .unwrap()
                    .is_none()
            );
            assert!(blobs.tree_subdir_oid(file.trim(), "").unwrap().is_none());
        }
        assert!(
            blobs
                .read_object_limit(file.trim(), contents.len() - 1)
                .unwrap_err()
                .to_string()
                .contains("exceeds")
        );
        for object in [head.trim(), tree.trim(), tag.trim()] {
            let error = blobs.read_object(object).unwrap_err().to_string();
            assert!(error.contains("expected a Git blob"));
        }
        assert_eq!(
            blobs
                .read_object(&format!("{}:fixture.txt", head.trim()))
                .unwrap()
                .as_deref(),
            Some(contents)
        );
    }
}

#[test]
fn shallow_boundary_hides_raw_parents_even_when_objects_are_present() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    std::fs::create_dir(&source).unwrap();
    let git = || fixture_git(&source);
    checked(git().args(["init", "-q"])).unwrap();
    checked(git().args(["config", "user.name", "Test"])).unwrap();
    checked(git().args(["config", "user.email", "test@example.org"])).unwrap();
    checked(git().args(["commit", "--allow-empty", "-qm", "base"])).unwrap();
    let base = checked(git().args(["rev-parse", "HEAD"])).unwrap();
    checked(git().args(["commit", "--allow-empty", "-qm", "parent"])).unwrap();
    let parent = checked(git().args(["rev-parse", "HEAD"])).unwrap();
    let tree = checked(git().args(["rev-parse", "HEAD^{tree}"])).unwrap();
    let merge = checked(git().args([
        "commit-tree",
        tree.trim(),
        "-p",
        parent.trim(),
        "-p",
        base.trim(),
        "-m",
        "merge",
    ]))
    .unwrap();
    let merge = merge.trim();
    checked(git().args(["update-ref", "HEAD", merge])).unwrap();
    let check_parents = |path: &std::path::Path| {
        let git = || fixture_git(path);
        let mut blobs = Blobs::spawn(git, &[], &[]).unwrap();
        blobs.local = local::LocalRepo::from_repo(
            gix::open_opts(path, gix::open::Options::isolated()).unwrap(),
            String::new(),
        );
        assert!(blobs.local.is_some());
        let expected: Vec<_> = checked(git().args(["rev-list", "--parents", "-1", merge]))
            .unwrap()
            .split_whitespace()
            .skip(1)
            .map(str::to_owned)
            .collect();
        assert_eq!(blobs.parents(merge).unwrap(), expected);
        // Loading the tree can also populate the raw parent cache.
        blobs.commit_parents.clear();
        blobs.commit_trees.clear();
        assert!(blobs.resolve_tree_oid(merge).unwrap().is_some());
        assert_eq!(blobs.parents(merge).unwrap(), expected);
    };
    check_parents(&source);
    let shallow = dir.path().join("shallow");
    checked(
        fixture_git(dir.path())
            .args(["clone", "-q", "--no-local", "--depth", "1"])
            .arg(&source)
            .arg(&shallow),
    )
    .unwrap();
    assert!(
        !fixture_git(&shallow)
            .args(["cat-file", "-e", parent.trim()])
            .output()
            .unwrap()
            .status
            .success()
    );
    check_parents(&shallow);
    // Also test an explicitly shallow commit whose parent objects exist
    // locally: Git still treats it as a root.
    std::fs::write(source.join(".git/shallow"), format!("{merge}\n")).unwrap();
    assert!(
        git()
            .args(["cat-file", "-e", parent.trim()])
            .output()
            .unwrap()
            .status
            .success()
    );
    check_parents(&source);
}
