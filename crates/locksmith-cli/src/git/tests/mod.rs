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
    let mut blobs = Blobs::spawn(git, &[], &[]).unwrap();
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
        assert!(
            blobs
                .read_object_limit(object, usize::MAX - 1)
                .unwrap_err()
                .to_string()
                .contains("expected a Git blob")
        );
    }
    assert_eq!(
        blobs
            .read_object(&format!("{}:fixture.txt", head.trim()))
            .unwrap()
            .as_deref(),
        Some(contents)
    );
    let missing = "HEAD:missing";
    let ids = [file.trim(), missing, file.trim()].map(str::to_owned);
    assert_eq!(
        blobs.blob_sizes_batch(&ids).unwrap(),
        [Some(contents.len()), None, Some(contents.len())]
    );
    assert_eq!(
        blobs.read_objects_batch(&ids).unwrap(),
        [Some(contents.to_owned()), None, Some(contents.to_owned())]
    );
    assert_eq!(blobs.read_object_limit(missing, 1).unwrap(), None);
    let bad = [file.trim(), head.trim(), file.trim()].map(str::to_owned);
    assert!(
        blobs
            .blob_sizes_batch(&bad)
            .unwrap_err()
            .to_string()
            .contains("expected a Git blob")
    );
    assert!(
        blobs
            .read_objects_batch(&bad)
            .unwrap_err()
            .to_string()
            .contains("expected a Git blob")
    );
    assert_eq!(
        blobs.read_objects_batch(&ids).unwrap(),
        [Some(contents.to_owned()), None, Some(contents.to_owned())]
    );
    assert!(
        blobs
            .read_object("HEAD\nflush")
            .unwrap_err()
            .to_string()
            .contains("invalid git object name")
    );
    // Cross multiple bounded request batches, preserving order and duplicate
    // and missing objects even when replies exceed the pipe buffer.
    let many: Vec<_> = ids.iter().cloned().cycle().take(1500).collect();
    assert_eq!(
        blobs.blob_sizes_batch(&many).unwrap(),
        [Some(contents.len()), None, Some(contents.len())]
            .into_iter()
            .cycle()
            .take(1500)
            .collect::<Vec<_>>()
    );
    assert_eq!(
        blobs.read_objects_batch(&many).unwrap(),
        [Some(contents.to_owned()), None, Some(contents.to_owned())]
            .into_iter()
            .cycle()
            .take(1500)
            .collect::<Vec<_>>()
    );
}
