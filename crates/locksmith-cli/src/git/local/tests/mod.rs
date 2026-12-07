use super::*;
use std::{fs, process::Command};

#[test]
fn raw_git_object_decoders_reject_incomplete_objects() {
    assert!(parse_commit(b"tree not-an-object-id\n").is_none());
    assert!(parse_tree(b"100644 package.json\0short", gix::hash::Kind::Sha1).is_none());
}

#[test]
fn gix_backend_reads_loose_and_packed_commits_trees_blobs_and_index() {
    let dir = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .current_dir(dir.path())
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", dir.path())
            .env("XDG_CONFIG_HOME", dir.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    };
    git(&["init", "-q"]);
    git(&["config", "user.name", "Test"]);
    git(&["config", "user.email", "test@example.org"]);
    git(&["config", "commit.gpgsign", "false"]);
    fs::write(dir.path().join("package.json"), r#"{"name":"root"}"#).unwrap();
    git(&["add", "package.json"]);
    git(&["commit", "-qm", "init"]);

    let check_repo = |path: &std::path::Path| {
        let local = LocalRepo::from_repo(
            gix::open_opts(path, gix::open::Options::isolated()).unwrap(),
            String::new(),
        )
        .unwrap();
        let hash_kind = local.hash_kind;
        let head = local.resolve_commit("HEAD").expect("resolve HEAD");
        let reader = local.reader();
        let Some(LooseObject::Found(ObjectKind::Commit, commit_bytes)) =
            reader.read_object(&head, usize::MAX)
        else {
            panic!("expected commit object");
        };
        let (tree_oid, parents) = parse_commit(&commit_bytes).expect("parse commit");
        assert!(parents.is_empty());
        let Some(LooseObject::Found(ObjectKind::Tree, tree_bytes)) =
            reader.read_object(&tree_oid, usize::MAX)
        else {
            panic!("expected tree object");
        };
        let entries = parse_tree(&tree_bytes, hash_kind).expect("parse tree");
        let (_, blob_oid, _) = entries
            .iter()
            .find(|(_, _, name)| name == b"package.json")
            .expect("package.json in tree");
        let Some(LooseObject::Found(ObjectKind::Blob, blob_bytes)) =
            reader.read_object(blob_oid, usize::MAX)
        else {
            panic!("expected blob object");
        };
        assert_eq!(blob_bytes, br#"{"name":"root"}"#);
        assert_eq!(
            reader.blob_size(blob_oid),
            Some(br#"{"name":"root"}"#.len())
        );
        assert_eq!(reader.blob_size(&tree_oid), None);
        assert_eq!(reader.blob_size(&head), None);
        assert!(matches!(
            reader.read_object(blob_oid, 4),
            Some(LooseObject::TooLarge)
        ));
        let paths = local.simple_index_paths().expect("read index");
        assert!(paths.contains("package.json"));
        blob_oid.clone()
    };

    let original = check_repo(dir.path());
    // Repack into .pack/.idx and verify identical results.
    git(&["gc", "--quiet"]);
    assert_eq!(check_repo(dir.path()), original);

    // Direct canonical replacement refs are represented by the local reader,
    // whether loose or packed. The adapter should retain this supported path.
    let open = || gix::open_opts(dir.path(), gix::open::Options::isolated()).unwrap();
    let new_bytes = br#"{"name":"replacement"}"#;
    let replacement = open().write_blob(new_bytes).unwrap().to_string();
    git(&["replace", &original, &replacement]);
    for packed in [false, true] {
        if packed {
            git(&["pack-refs", "--all"]);
        }
        let local = LocalRepo::from_repo(open(), String::new()).expect("canonical replacement");
        let reader = local.reader();
        let Some(LooseObject::Found(ObjectKind::Blob, bytes)) =
            reader.read_object(&original, usize::MAX)
        else {
            panic!("expected replacement blob");
        };
        assert_eq!(bytes, new_bytes);
        assert_eq!(reader.blob_size(&original), Some(new_bytes.len()));
    }
}
