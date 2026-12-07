use super::*;

#[test]
fn workspace_leaf_discovery_requires_exact_manifest_names() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(root, "package.json", "{}");
    write_input(root, "pnpm-workspace.yaml", "packages: ['apps/*']");
    write_input(root, "apps/upper/PACKAGE.JSON", "{}");
    write_input(root, "apps/lower/package.json", "{}");
    write_input(
        root,
        "pnpm-lock.yaml",
        "lockfileVersion: '9.0'\nimporters: {.: {}, apps/lower: {}}\n",
    );
    check_workspace(root, 0, "manifest discovery uses exact names");
}

#[test]
fn convergence_ignores_obsolete_nonmanifest_paths_under_replaced_directories() {
    let repo = Repo::new();
    repo.write(
        "pnpm-workspace.yaml",
        "packages: ['apps/**']\npmOnFail: ignore\n",
    );
    repo.write("apps/nonmember/notes.txt", "not a workspace member");
    repo.commit("track an unrelated file under a recursive glob");
    let path = repo.0.path().join("apps/nonmember");
    fs::remove_dir_all(&path).unwrap();
    fs::write(&path, "now an ordinary file").unwrap();
    assert!(
        repo.git(&["ls-files", "--cached", "--", "apps/nonmember"])
            .lines()
            .any(|p| p == "apps/nonmember/notes.txt")
    );
    let expected = graph(repo.git(&["show", "HEAD:pnpm-lock.yaml"]).as_bytes());
    let check = || {
        let out = repo.cmd(CLI, &["converge", "HEAD"]);
        assert!(out.status.success(), "{}", report(&out));
        assert_eq!(graph(&out.stdout), expected);
    };
    check();
    #[cfg(unix)]
    {
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink("nonmember", &path).unwrap();
        check();
    }
}

#[test]
fn committed_manifests_larger_than_a_batch_budget_are_still_parsed() {
    let repo = Repo::new();
    let mut lock = graph(&fs::read(repo.0.path().join("pnpm-lock.yaml")).unwrap());
    for (index, mib) in [9, 9, 17].into_iter().enumerate() {
        let importer = format!("apps/large-{index}");
        let mut manifest = format!(r#"{{"name":"large-{index}"}}"#);
        manifest.extend(std::iter::repeat_n(' ', mib * 1024 * 1024));
        repo.write(&format!("{importer}/package.json"), &manifest);
        lock["importers"][importer] = json!({});
    }
    repo.write("pnpm-lock.yaml", &lock.to_string());
    repo.commit("large manifests");
    repo.git(&["gc", "--quiet"]);
    let out = repo.cmd(CLI, &["repair", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(graph(&out.stdout), lock);
}

#[test]
fn committed_workspace_rejects_a_manifest_replaced_by_a_non_blob() {
    let repo = Repo::new();
    let blob = repo.git(&["rev-parse", "HEAD:apps/web/package.json"]);
    let tree = repo.git(&["rev-parse", "HEAD:apps/web"]);
    repo.git(&["replace", "-f", blob.trim(), tree.trim()]);
    let out = repo.cmd(CLI, &["repair", "HEAD"]);
    assert!(
        !out.status.success() && out.stdout.is_empty(),
        "{}",
        report(&out)
    );
    assert!(
        report(&out).contains("expected a Git blob"),
        "{}",
        report(&out)
    );
}

#[test]
fn workspace_subtree_exclusions_preserve_explicit_hidden_members() {
    let repo = Repo::new();
    // pnpm 10.34.9 includes the literal hidden directory even though the
    // recursive exclusion matches the other descendants.
    repo.write(
        "pnpm-workspace.yaml",
        "packages: ['apps/**', 'apps/ignored/.hidden', '!apps/ignored/**']\npmOnFail: ignore\n",
    );
    repo.write("apps/ignored/visible/package.json", "not a manifest");
    repo.write("apps/ignored/.hidden/package.json", r#"{"name":"hidden"}"#);
    let mut lock = graph(&fs::read(repo.0.path().join("pnpm-lock.yaml")).unwrap());
    lock["importers"]["apps/ignored/.hidden"] = json!({});
    repo.write("pnpm-lock.yaml", &lock.to_string());
    repo.commit("explicit hidden member");

    for args in [
        ["validate", "--workspace"],
        ["repair", "HEAD"],
        ["converge", "HEAD"],
    ] {
        let out = repo.cmd(CLI, &args);
        assert!(out.status.success(), "{args:?}: {}", report(&out));
        if args[0] != "validate" {
            assert_eq!(graph(&out.stdout)["importers"], lock["importers"]);
        }
    }
}

#[test]
fn convergence_reports_untracked_hidden_manifests_inside_excluded_subtrees() {
    let repo = Repo::new();
    repo.write(
        "pnpm-workspace.yaml",
        "packages: ['apps/**', 'apps/ignored/.hidden', '!apps/ignored/**']\npmOnFail: ignore\n",
    );
    repo.commit("workspace with recursive exclusion");
    repo.write("apps/ignored/.hidden/package.json", "not a manifest");

    let out = repo.cmd(CLI, &["converge", "HEAD"]);
    assert!(!out.status.success(), "{}", report(&out));
    assert!(
        report(&out).contains("apps/ignored/.hidden/package.json"),
        "{}",
        report(&out)
    );
    assert!(out.stdout.is_empty());
}

#[cfg(unix)]
#[test]
fn workspace_subtree_exclusions_do_not_open_unrelated_directories() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(root, "package.json", r#"{"packageManager":"pnpm@10.34.9"}"#);
    write_input(
        root,
        "pnpm-workspace.yaml",
        "packages: ['apps/**', 'apps/ignored/.hidden', '!apps/ignored/**']",
    );
    write_input(root, "apps/ignored/.hidden/package.json", "{}");
    write_input(root, "apps/ignored/visible/package.json", "excluded");
    write_input(
        root,
        "pnpm-lock.yaml",
        "lockfileVersion: '9.0'\nimporters: {.: {}, apps/ignored/.hidden: {}}\n",
    );
    let excluded = root.join("apps/ignored/visible");
    let original = fs::metadata(&excluded).unwrap().permissions();
    fs::set_permissions(&excluded, fs::Permissions::from_mode(0o000)).unwrap();
    let result = Command::new(CLI)
        .current_dir(root)
        .args(["validate", "--workspace"])
        .output();
    fs::set_permissions(&excluded, original).unwrap();
    let out = result.unwrap();
    assert!(out.status.success(), "{}", report(&out));
}

#[test]
fn workspace_globs_can_contain_a_slash_in_a_character_class() {
    let repo = Repo::new();
    repo.write("pnpm-workspace.yaml", "packages: ['apps/[v/w]eb']\n");
    repo.commit("select web through a character class");
    for args in [["repair", "HEAD"], ["validate", "--workspace"]] {
        let out = repo.cmd(CLI, &args);
        assert!(out.status.success(), "{}", report(&out));
        if args[0] == "repair" {
            assert!(graph(&out.stdout)["importers"].get("apps/web").is_some());
        }
    }
}

#[test]
fn workspace_walks_follow_the_runners_character_class_semantics() {
    let repo = Repo::new();
    let names = ["web", "veb", "[v/w]eb", "fo/bar", "foobar", "foabar"];
    for (index, name) in names.iter().enumerate() {
        repo.write(
            &format!("apps/{name}/package.json"),
            &json!({"name":format!("pkg{index}")}).to_string(),
        );
    }
    let ordinary = ["web", "veb", "foobar", "foabar"];
    let bounded = &["apps/[v/w]eb", "apps/fo[o/a]bar"][..];
    let recursive = &["apps/**/[v/w]eb", "apps/**/fo[o/a]bar"][..];
    let excluded = &["apps/**", "!apps/[v/w]eb", "!apps/fo[o/a]bar"][..];
    let grouped = &["apps/{[v/w]eb,absent}", "apps/{fo[o/a]bar,absent}"][..];
    // Expected members from pnpm install --lockfile-only at the indicated releases.
    for (version, patterns, expected) in [
        ("10.5.2", bounded, &ordinary[..]),
        ("10.6.0", bounded, &names[..]),
        ("10.34.9", &["apps/{[a/../b],web}"], &[][..]),
        ("11.28.12", bounded, &names[..]),
        ("9.15.9", recursive, &names[..]),
        ("12.14.0", bounded, &ordinary[..]),
        ("12.15.0", bounded, &[][..]),
        ("12.21.0", recursive, &ordinary[..]),
        ("12.21.0", excluded, &["[v/w]eb", "fo/bar"][..]),
        ("12.21.0", grouped, &ordinary[..]),
    ] {
        repo.write(
            "package.json",
            &json!({"packageManager":format!("pnpm@{version}")}).to_string(),
        );
        repo.write(
            "pnpm-workspace.yaml",
            &json!({"packages":patterns,"pmOnFail":"ignore"}).to_string(),
        );
        let mut lock = json!({"lockfileVersion":"9.0","importers":{".":{}}});
        for name in expected {
            lock["importers"][format!("apps/{name}")] = json!({});
        }
        repo.write("pnpm-lock.yaml", &lock.to_string());
        let out = repo.cmd(CLI, &["validate", "--workspace"]);
        assert!(
            out.status.success(),
            "{version} {patterns:?}: {}",
            report(&out)
        );
    }
}

#[test]
fn pnpm10_normalizes_parent_segments_before_matching_workspace_globs() {
    let repo = Repo::new();
    repo.write("pnpm-workspace.yaml", "packages: ['apps/[a/../b]']\n");
    repo.write("apps/b]/package.json", r#"{"name":"b"}"#);
    let lock = "lockfileVersion: '9.0'\nimporters: {.: {}, 'apps/b]': {}}\n";
    repo.write("pnpm-lock.yaml", lock);
    repo.commit("record the directory selected by pnpm 10.34.9");
    let validated = repo.cmd(CLI, &["validate", "--workspace"]);
    assert!(validated.status.success(), "{}", report(&validated));
    let repaired = repo.cmd(CLI, &["repair", "HEAD"]);
    assert!(repaired.status.success(), "{}", report(&repaired));
    assert_eq!(repaired.stdout, lock.as_bytes());
}

#[test]
fn pnpm10_negated_classes_do_not_select_the_literal_bracket_path() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(root, "package.json", r#"{"packageManager":"pnpm@10.34.9"}"#);
    write_input(root, "pnpm-workspace.yaml", "packages: ['apps/[!v/w]eb']\n");
    for path in ["apps/xeb", "apps/veb", "apps/web", "apps/[!v/w]eb"] {
        write_input(root, &format!("{path}/package.json"), "{}");
    }
    // pnpm 10.34.9 selects xeb and the root for this pattern.
    write_input(
        root,
        "pnpm-lock.yaml",
        "lockfileVersion: '9.0'\nimporters: {.: {}, apps/xeb: {}}\n",
    );
    check_workspace(root, 0, "negated character class");
}

#[test]
fn normalized_workspace_globs_and_pnpm_manifest_formats_keep_healthy_importers() {
    let repo = Repo::new();
    let lock = repo.git(&["show", "HEAD:pnpm-lock.yaml"]);
    let web = repo.git(&["show", "HEAD:apps/web/package.json"]);
    repo.write(
        "pnpm-workspace.yaml",
        "packages: ['{apps,libs}/tmp/.././*']\n",
    );
    repo.write(
        "package.json",
        "\u{feff}{\"packageManager\":\"pnpm@10.34.9\"}",
    );
    repo.write("apps/web/package.json", &format!("\u{feff}{web}"));
    repo.write(
        "apps/web/package.json5",
        "// JSON5\n{name:'web',dependencies:{left:'1.0.0'},devDependencies:{right:'^1.0.0'},}",
    );
    repo.write("apps/web/package.yaml", "invalid: [");
    repo.commit("multiple manifest formats");
    for args in [["repair", "HEAD"], ["converge", "HEAD"]] {
        let out = repo.cmd(CLI, &args);
        assert!(out.status.success(), "{}", report(&out));
        assert_eq!(out.stdout, lock.as_bytes());
    }

    // The working tree and Git revision can use different manifest formats.
    repo.git(&["rm", "apps/web/package.json"]);
    let out = repo.cmd(CLI, &["converge", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(out.stdout, lock.as_bytes());
    repo.commit("use JSON5");
    repo.git(&["rm", "apps/web/package.json5", "package.json"]);
    repo.write("package.yaml", "packageManager: pnpm@10.34.9\n");
    repo.write(
        "apps/web/package.yaml",
        "name: web\ndependencies: {left: 1.0.0}\ndevDependencies: {right: ^1.0.0}\n",
    );
    repo.commit("use YAML");
    for args in [["repair", "HEAD"], ["converge", "HEAD^"]] {
        let out = repo.cmd(CLI, &args);
        assert!(out.status.success(), "{}", report(&out));
        assert_eq!(out.stdout, lock.as_bytes());
    }
}

#[cfg(unix)]
#[test]
fn validate_follows_workspace_directory_links_and_preserves_importer_paths() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("ws");
    let external = dir.path().join("external");
    fs::create_dir_all(external.join("nested")).unwrap();
    fs::create_dir_all(root.join("packages/internal")).unwrap();
    for path in [external.join("nested"), root.join("packages/internal")] {
        fs::write(
            path.join("package.json"),
            r#"{"name":"lib","version":"1.0.0"}"#,
        )
        .unwrap();
    }
    symlink(&external, root.join("linked")).unwrap();
    symlink("packages/internal", root.join("alias")).unwrap();
    symlink(&root, external.join("back")).unwrap();
    let nested = "linked/nested";
    let dirs = &["linked/**"][..];
    let aliases = &["alias", "packages/*"][..];
    for (manager, globs, member, spec, has_importer, status) in [
        ("10.28.1", dirs, nested, "workspace:^1", false, 0),
        ("10.28.1", dirs, nested, "workspace:^2", false, 1),
        ("10.28.1", aliases, "alias", "workspace:^1", true, 0),
        ("10.28.1", &["alias"], "alias", "workspace:^1", false, 1),
        ("12.7.0", dirs, nested, "workspace:^1", false, 1),
        ("12.8.0", dirs, nested, "workspace:^1", false, 0),
        ("12.14.0", dirs, nested, "workspace:^1", true, 0),
        ("12.15.0", dirs, nested, "workspace:^1", true, 1),
        (
            "12.15.0",
            dirs,
            nested,
            "workspace:./linked/nested",
            true,
            0,
        ),
    ] {
        write_input(
            &root,
            "package.json",
            json!({"packageManager":format!("pnpm@{manager}"),"dependencies":{"lib":spec}}),
        );
        write_input(
            &root,
            "pnpm-workspace.yaml",
            json!({"packages":globs,"pmOnFail":"ignore"}),
        );
        let mut lock = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"lib":{"specifier":spec,"version":format!("link:{member}")}}}}});
        if has_importer {
            lock["importers"][member] = json!({});
        }
        if globs.contains(&"packages/*") {
            lock["importers"]["packages/internal"] = json!({});
        }
        write_input(&root, "pnpm-lock.yaml", &lock);
        check_workspace(&root, status, (manager, member, spec));
        if manager == "12.15.0" && spec == "workspace:^1" {
            let allowed = Command::new(CLI)
                .current_dir(&root)
                .args(["--workspace-root", "..", "validate", "--workspace"])
                .output()
                .unwrap();
            assert!(allowed.status.success(), "{}", report(&allowed));
        }
    }
    write_input(
        &root,
        "package.json",
        json!({"packageManager":"pnpm@12.19.0","dependencies":{"lib":"^1"}}),
    );
    write_input(
        &root,
        "pnpm-workspace.yaml",
        "packages: ['linked/*']\npmOnFail: ignore\nlinkWorkspacePackages: true\nexcludeLinksFromLockfile: true",
    );
    write_input(
        &root,
        "pnpm-lock.yaml",
        json!({"lockfileVersion":"9.0","settings":{"excludeLinksFromLockfile":true},"importers":{".":{},"linked/nested":{}}}),
    );
    check_workspace(&root, 0, "excluded implicit workspace link");
    write_input(&root, "pnpm-workspace.yaml", "packages: ['linked/*']");
    fs::write(
        external.join("nested/package.json"),
        r#"{"name":"lib","version":"1.0.0","dependencies":{"child":"link:./child"}}"#,
    )
    .unwrap();
    write_input(
        &root,
        "package.json",
        r#"{"packageManager":"pnpm@10.28.1"}"#,
    );
    write_input(
        &root,
        "pnpm-lock.yaml",
        r#"{"lockfileVersion":"9.0","importers":{".":{}}}"#,
    );
    assert!(report(&check_workspace(&root, 1, ())).contains("child"));
}

#[test]
fn validate_discovers_only_the_members_selected_by_the_pnpm_version_and_globs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("app");
    for path in [root.join("internal"), dir.path().join("shared")] {
        fs::create_dir_all(&path).unwrap();
        fs::write(
            path.join("package.json"),
            r#"{"name":"lib","version":"1.0.0"}"#,
        )
        .unwrap();
    }
    for (version, yaml, members, code) in [
        ("", "{}", vec![], 0),
        ("", "packages: ['internal']", vec!["internal"], 0),
        ("9.15.9", "{}", vec!["internal"], 0),
        ("10.4.1", "{}", vec!["internal"], 0),
        ("10.4.1", "linkWorkspacePackages: true", vec![], 2),
        ("10.5.0", "{}", vec![], 0),
        (
            "10.34.9",
            "packages: ['internal', '../shared/**', '!../shared/**']",
            vec!["internal"],
            0,
        ),
        ("12.18.0", "linkWorkspacePackages: true", vec![], 0),
        ("12.18.0", "packages: ['**']", vec!["internal"], 0),
        ("12.18.0", "packages: ['../shared']", vec!["../shared"], 0),
        ("12.18.0", "packages: ['../*']", vec!["../shared"], 0),
        ("12.18.0", "packages: ['../sha*']", vec![], 1),
    ] {
        let mut manifest = json!({"pnpm":{"packages":["unused"]}});
        if !version.is_empty() {
            manifest["packageManager"] = json!(format!("pnpm@{version}"));
        }
        let mut lock = json!({"lockfileVersion":"9.0","importers":{".":{}}});
        for &id in &members {
            lock["importers"][id] = json!({});
        }
        if members.contains(&"../shared") {
            manifest["dependencies"] = json!({"lib":"workspace:*"});
            lock["importers"]["."]["dependencies"] =
                json!({"lib":{"specifier":"workspace:*","version":"link:../shared"}});
        }
        write_input(&root, "package.json", &manifest);
        write_input(&root, "pnpm-workspace.yaml", yaml);
        let project = lock.to_string();
        let lock = if version.starts_with("12.") {
            with_recorded_manager(version, &project)
        } else {
            project
        };
        write_input(&root, "pnpm-lock.yaml", lock);
        if yaml.contains("../") {
            let out = check_workspace(&root, 2, (version, yaml));
            assert!(report(&out).contains("workspace glob escapes the root"));
            let allowed = Command::new(CLI)
                .current_dir(&root)
                .args(["--workspace-root", "..", "validate", "--workspace"])
                .output()
                .unwrap();
            assert_eq!(allowed.status.code(), Some(code), "{}", report(&allowed));
        } else {
            check_workspace(&root, code, (version, yaml));
        }
    }
}

#[cfg(unix)]
#[test]
fn validate_resolves_only_symlinks_selected_by_a_workspace_pattern() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(root, "package.json", "{}");
    write_input(
        root,
        "pnpm-lock.yaml",
        "lockfileVersion: '9.0'\nimporters: {.: {}}\n",
    );
    std::os::unix::fs::symlink("scratch", root.join("scratch")).unwrap();
    for (pattern, code) in [
        ("app", 0),
        ("'*', '!scratch'", 0),
        ("'**', '!scratch/**'", 0),
        ("scratch", 0),
    ] {
        write_input(
            root,
            "pnpm-workspace.yaml",
            format!("packages: [{pattern}]"),
        );
        check_workspace(root, code, ());
    }
}

#[test]
fn workspace_root_supports_cross_directory_subspace_layouts_and_enforces_boundary() {
    let repo = Repo::new();
    let patch_contents = "old\n";
    let patch_hash = "01d09d19c2139a46aebfb577780d123d7396e97201bc7ead210a2ebff8239dee";
    let pin = format!("1.0.0(patch_hash={patch_hash})");

    // Create a cross-directory subspace (e.g. Rush subspace) without a sibling root package.json:
    // lockfile and pnpm-workspace.yaml live under common/temp/subspace-a/,
    // while workspace members live at ../../../apps/* and patches at ../../../common/patches/*.
    repo.write("common/patches/left.patch", patch_contents);
    repo.write(
        "apps/web/package.json",
        r#"{"name":"web","dependencies":{"left":"1.0.0"}}"#,
    );
    repo.write(
        "common/temp/subspace-a/pnpm-workspace.yaml",
        "packages:\n  - '../../../apps/*'\npatchedDependencies:\n  left: '../../../common/patches/left.patch'\n",
    );
    let subspace_lock = json!({
        "lockfileVersion": "9.0",
        "patchedDependencies": {
            "left": {
                "hash": patch_hash,
                "path": "../../../common/patches/left.patch"
            }
        },
        "importers": {
            "../../../apps/web": {
                "dependencies": {
                    "left": {"specifier": "1.0.0", "version": pin}
                }
            }
        },
        "packages": {
            "left@1.0.0": {"resolution": {"integrity": "sha512-left"}}
        },
        "snapshots": {
            format!("left@{pin}"): {}
        }
    });
    let lock_text = subspace_lock.to_string();
    repo.write("common/temp/subspace-a/pnpm-lock.yaml", &lock_text);
    repo.commit("add cross-directory subspace without root manifest");

    // 1. Without --workspace-root, repair rejects parent-directory globs/patches.
    let denied = repo.cmd(CLI, &["-C", "common/temp/subspace-a", "repair", "HEAD"]);
    assert_eq!(denied.status.code(), Some(2), "{}", report(&denied));
    assert!(
        report(&denied).contains("workspace-relative configuration path")
            || report(&denied).contains("escapes the root"),
        "{}",
        report(&denied)
    );

    // 2. With --workspace-root pointing at the monorepo root, validate, repair, and converge succeed.
    let validated = repo.cmd(
        CLI,
        &[
            "--workspace-root",
            ".",
            "validate",
            "--workspace",
            "common/temp/subspace-a/pnpm-lock.yaml",
        ],
    );
    assert!(validated.status.success(), "{}", report(&validated));

    let repaired = repo.cmd(
        CLI,
        &[
            "--workspace-root",
            "../../..",
            "-C",
            "common/temp/subspace-a",
            "repair",
            "HEAD",
        ],
    );
    assert!(repaired.status.success(), "{}", report(&repaired));
    assert_eq!(repaired.stdout, lock_text.as_bytes());

    let converged = repo.cmd(
        CLI,
        &[
            "--workspace-root",
            "../../..",
            "-C",
            "common/temp/subspace-a",
            "converge",
            "HEAD",
        ],
    );
    assert!(converged.status.success(), "{}", report(&converged));
    assert_eq!(converged.stdout, lock_text.as_bytes());

    // 3. Passing a file as --workspace-root is rejected with exit code 2.
    let bad_root = repo.cmd(CLI, &["--workspace-root", "package.json", "validate"]);
    assert_eq!(bad_root.status.code(), Some(2), "{}", report(&bad_root));
    assert!(
        report(&bad_root).contains("not a directory"),
        "{}",
        report(&bad_root)
    );

    // 4. Escaping above --workspace-root is still rejected across validate and repair.
    let escape_ws = repo.cmd(
        CLI,
        &[
            "--workspace-root",
            "common",
            "validate",
            "--workspace",
            "common/temp/subspace-a/pnpm-lock.yaml",
        ],
    );
    assert_eq!(escape_ws.status.code(), Some(2), "{}", report(&escape_ws));
    assert!(
        report(&escape_ws).contains("workspace-relative configuration path")
            || report(&escape_ws).contains("escapes the root"),
        "{}",
        report(&escape_ws)
    );
}

#[test]
fn workspace_root_normalizes_duplicate_cross_directory_importer_paths() {
    let repo = Repo::new();
    let web = "apps/web";
    let legacy = "apps/legacy";
    let sibling = "../sibling/apps/api";
    let outer = "../../other/group/apps/lib";
    for (path, name) in [
        (web, "web"),
        (legacy, "legacy"),
        (sibling, "api"),
        (outer, "lib"),
    ] {
        repo.write(
            &format!("level/work/{path}/package.json"),
            &json!({"name":name,"dependencies":{"left":"1.0.0"}}).to_string(),
        );
    }
    let check = |version: &str, patterns: &[&str], expected: &[&str]| {
        let case = format!("pnpm {version} {patterns:?}");
        repo.write(
            "level/work/package.json",
            &json!({"private":true,"packageManager":format!("pnpm@{version}")}).to_string(),
        );
        repo.write(
            "level/work/pnpm-workspace.yaml",
            &json!({"packages":patterns,"pmOnFail":"ignore"}).to_string(),
        );
        let mut importers = json!({".": {}});
        for id in expected {
            importers[id] =
                json!({"dependencies":{"left":{"specifier":"1.0.0","version":"1.0.0"}}});
        }
        let lock = json!({
            "lockfileVersion":"9.0", "importers":importers,
            "packages":{"left@1.0.0":{"resolution":{"integrity":"sha512-left"}}},
            "snapshots":{"left@1.0.0":{}}
        })
        .to_string();
        repo.write("level/work/pnpm-lock.yaml", &lock);
        repo.commit(&case);
        for args in [
            ["validate", "--workspace"],
            ["repair", "HEAD"],
            ["converge", "HEAD"],
        ] {
            let out = repo.cmd(
                CLI,
                &[
                    "--workspace-root",
                    "../..",
                    "-C",
                    "level/work",
                    args[0],
                    args[1],
                ],
            );
            assert!(out.status.success(), "{case} {args:?}: {}", report(&out));
            if args[0] != "validate" {
                assert_eq!(out.stdout, lock.as_bytes(), "{case} {args:?}");
            }
        }
    };

    // These memberships come from lockfiles generated by each runner.
    for version in ["9.15.2", "10.11.0", "10.11.1", "10.33.2", "12.15.0"] {
        let fast_glob = version.starts_with('9');
        let tinyglobby = version.starts_with("10.");
        let folds_parents = matches!(version, "10.11.1" | "10.33.2");
        let both = [web, legacy];
        let just_web = [web];
        let just_sibling = [sibling];
        let just_outer = [outer];
        let neighbors = [web, legacy, sibling];
        let all = [web, legacy, sibling, outer];
        check(
            version,
            &["apps/*", "../work/apps/*", "!apps/legacy"],
            if fast_glob { &both } else { &just_web },
        );
        check(
            version,
            &["apps/*", "../work/apps/*", "!../work/apps/legacy"],
            if folds_parents { &just_web } else { &both },
        );
        check(
            version,
            &["../*/apps/*"],
            if tinyglobby {
                &just_sibling
            } else {
                &neighbors
            },
        );
        check(
            version,
            &["../../*/*/apps/*"],
            if tinyglobby { &just_outer } else { &all },
        );
        check(
            version,
            &["../{work,sibling}/apps/*"],
            if tinyglobby {
                &just_sibling
            } else {
                &neighbors
            },
        );
    }
}

#[test]
fn tinyglobby_does_not_fold_a_character_class_that_spells_the_directory_name() {
    let repo = Repo::new();
    for (dir, name) in [
        ("work[ab]", "literal"),
        ("worka", "alpha"),
        ("workb", "beta"),
    ] {
        repo.write(
            &format!("{dir}/apps/{name}/package.json"),
            &json!({"name":name}).to_string(),
        );
    }
    repo.write(
        "work[ab]/package.json",
        r#"{"name":"root","packageManager":"pnpm@10.33.2"}"#,
    );
    repo.write(
        "work[ab]/pnpm-workspace.yaml",
        "packages: ['../work[ab]/apps/*']",
    );
    repo.write("work[ab]/pnpm-lock.yaml",r#"{"lockfileVersion":"9.0","importers":{".":{},"../worka/apps/alpha":{},"../workb/apps/beta":{}}}"#);
    repo.commit("members selected by pnpm 10.33.2");
    for args in [["validate", "--workspace"], ["repair", "HEAD"]] {
        let result = repo.cmd(
            CLI,
            &["--workspace-root", "..", "-C", "work[ab]", args[0], args[1]],
        );
        assert!(result.status.success(), "{}", report(&result));
        if args[0] == "repair" {
            assert_eq!(
                graph(&result.stdout)["importers"],
                json!({".":{},"../worka/apps/alpha":{},"../workb/apps/beta":{}})
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn parent_glob_distinguishes_a_linked_member_from_a_linked_ancestor() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let ws = repo.join("ws");
    fs::create_dir_all(&ws).unwrap();
    write_input(
        &ws,
        "package.json",
        r#"{"packageManager":"pnpm@12.15.0","dependencies":{"lib":"workspace:^1"}}"#,
    );
    write_input(
        &ws,
        "pnpm-workspace.yaml",
        "packages: ['../shared/*']\npmOnFail: ignore\n",
    );
    write_input(
        &ws,
        "pnpm-lock.yaml",
        r#"{"lockfileVersion":"9.0","importers":{".":{"dependencies":{"lib":{"specifier":"workspace:^1","version":"link:../shared/lib"}}},"../shared/lib":{}}}"#,
    );
    let shared = repo.join("shared");
    let target = tmp.path().join("storage");
    write_input(
        &target,
        "lib/package.json",
        r#"{"name":"lib","version":"1.0.0"}"#,
    );
    std::os::unix::fs::symlink(&target, &shared).unwrap();
    let validate = || {
        Command::new(CLI)
            .current_dir(&ws)
            .args(["--workspace-root", "..", "validate", "--workspace"])
            .output()
            .unwrap()
    };
    assert!(validate().status.success());
    fs::remove_file(&shared).unwrap();
    fs::create_dir(&shared).unwrap();
    std::os::unix::fs::symlink(target.join("lib"), shared.join("lib")).unwrap();
    let out = validate();
    assert_eq!(out.status.code(), Some(1), "{}", report(&out));
}
