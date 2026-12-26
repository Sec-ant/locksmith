use super::*;

#[test]
fn help_version_and_usage_errors_work_outside_a_repository() {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        Command::new(CLI)
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap()
    };
    let help = run(&["--help"]);
    let bare = run(&[]);
    assert!(help.status.success() && bare.status.success());
    assert!(!help.stdout.is_empty());
    assert_eq!(bare.stdout, help.stdout);
    assert!(bare.stderr.is_empty());
    for name in ["merge", "converge", "repair", "validate"] {
        let out = run(&[name, "--help"]);
        assert!(out.status.success());
        let alias = run(&["help", name]);
        assert!(alias.status.success());
        assert_eq!(alias.stdout, out.stdout);
        assert!(
            String::from_utf8(out.stdout)
                .unwrap()
                .contains(&format!("locksmith {name} "))
        );
        assert!(out.stderr.is_empty());
    }
    let version = run(&["--version"]);
    assert!(version.status.success());
    assert_eq!(
        String::from_utf8(version.stdout).unwrap().trim(),
        format!("locksmith {}", env!("CARGO_PKG_VERSION"))
    );
    let invalid = run(&["merge"]);
    assert_eq!(invalid.status.code(), Some(2));
    assert!(invalid.stdout.is_empty());
    let invalid_stderr = String::from_utf8(invalid.stderr).unwrap();
    assert!(invalid_stderr.contains("<BASE>"), "{invalid_stderr}");
    assert!(invalid_stderr.contains("<OURS>"), "{invalid_stderr}");
    assert!(invalid_stderr.contains("<THEIRS>"), "{invalid_stderr}");
    let typo = run(&["converg"]);
    assert_eq!(typo.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&typo.stderr).contains("converge"));
    for args in [
        &["converg"][..],
        &["merge", "base", "ours", "theirs", "--allow-network"][..],
        &["driver", "run", "base", "ours", "theirs"][..],
    ] {
        let invalid = run(args);
        assert_eq!(invalid.status.code(), Some(2));
        assert!(invalid.stdout.is_empty());
        assert!(!invalid.stderr.is_empty());
    }
}

#[test]
fn failed_merge_preserves_the_output_file() {
    let dir = tempfile::tempdir().unwrap();
    let lock =
        |value| format!("lockfileVersion: '9.0'\nimporters: {{'.': {{}}}}\nextra: {value}\n");
    fs::write(dir.path().join("base.yaml"), lock("base")).unwrap();
    fs::write(dir.path().join("ours.yaml"), lock("ours")).unwrap();
    let output = dir.path().join("result.yaml");
    let original = b"previous successful result\r\n";
    fs::write(&output, original).unwrap();

    for (theirs, expected_status, diagnostic) in [
        (lock("theirs"), 1, "extra"),
        ("lockfileVersion: '6.0'\n".into(), 2, "6.0"),
    ] {
        fs::write(dir.path().join("theirs.yaml"), theirs).unwrap();
        let result = Command::new(CLI)
            .args([
                "merge",
                "base.yaml",
                "ours.yaml",
                "theirs.yaml",
                "-o",
                "result.yaml",
            ])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert_eq!(
            result.status.code(),
            Some(expected_status),
            "{}",
            report(&result)
        );
        assert!(result.stdout.is_empty());
        assert!(
            String::from_utf8_lossy(&result.stderr).contains(diagnostic),
            "{}",
            report(&result)
        );
        assert_eq!(fs::read(&output).unwrap(), original);
    }
}

#[test]
fn git_driver_accepts_bare_relative_destination_filename() {
    let r = Repo::new();
    r.branches(|_, _| {});
    let base_yaml = r.git(&["show", "main~1:pnpm-lock.yaml"]);
    let theirs_yaml = r.git(&["show", "topic:pnpm-lock.yaml"]);
    let topic_oid = r.git(&["rev-parse", "topic"]).trim().to_owned();
    r.write("base.yaml", &base_yaml);
    r.write("theirs.yaml", &theirs_yaml);
    let out = Command::new(CLI)
        .current_dir(r.0.path())
        .args([
            "driver",
            "run",
            "base.yaml",
            "pnpm-lock.yaml",
            "theirs.yaml",
            "pnpm-lock.yaml",
        ])
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(format!("GITHEAD_{topic_oid}"), "topic")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", report(&out));
    let merged = fs::read_to_string(r.0.path().join("pnpm-lock.yaml")).unwrap();
    let doc: Value = serde_saphyr::from_str(&merged).unwrap();
    assert_eq!(
        doc["importers"]["apps/web"]["dependencies"]["left"]["version"],
        "2.0.0"
    );
    assert_eq!(
        doc["importers"]["apps/web"]["devDependencies"]["right"]["version"],
        "3.0.0"
    );
}

#[test]
fn converge_and_repair_support_output_write_diff_and_check_modes() {
    let r = Repo::new();
    let path = r.0.path().join("pnpm-lock.yaml");

    // Clean state: --check exits 0 and --diff prints nothing.
    let clean_check = r.cmd(CLI, &["converge", "HEAD", "--check"]);
    assert_eq!(
        clean_check.status.code(),
        Some(0),
        "{}",
        report(&clean_check)
    );
    assert!(clean_check.stdout.is_empty());
    let clean_diff = r.cmd(CLI, &["converge", "HEAD", "--diff"]);
    assert_eq!(clean_diff.status.code(), Some(0), "{}", report(&clean_diff));
    assert!(clean_diff.stdout.is_empty());

    // Introduce drift in pnpm-lock.yaml.
    r.side("ours");
    let mut drifted = graph(&fs::read(&path).unwrap());
    drifted["importers"]["apps/web"]["devDependencies"]["right"]["version"] = json!("1.5.0");
    for section in ["packages", "snapshots"] {
        let old = drifted[section]
            .as_object_mut()
            .unwrap()
            .remove("right@1.0.0")
            .unwrap();
        drifted[section]["right@1.5.0"] = old;
    }
    r.write("pnpm-lock.yaml", &drifted.to_string());

    // --check reports drift with exit code 1 and does not modify the file.
    let original = fs::read(&path).unwrap();
    let drift_check = r.cmd(CLI, &["converge", "HEAD", "--check"]);
    assert_eq!(
        drift_check.status.code(),
        Some(1),
        "{}",
        report(&drift_check)
    );
    assert!(drift_check.stdout.is_empty());
    assert!(String::from_utf8_lossy(&drift_check.stderr).contains("would change"));

    assert_eq!(fs::read(&path).unwrap(), original);

    // --diff prints unified diff without modifying pnpm-lock.yaml.
    let diff = r.cmd(CLI, &["converge", "HEAD", "--diff", "--color=never"]);
    assert!(diff.status.success(), "{}", report(&diff));
    let diff_text = String::from_utf8(diff.stdout).unwrap();
    assert!(diff_text.contains("--- a/pnpm-lock.yaml"), "{diff_text}");
    assert!(diff_text.contains("+++ b/pnpm-lock.yaml"), "{diff_text}");
    assert!(
        diff_text.contains("1.5.0") && diff_text.contains("1.0.0"),
        "{diff_text}"
    );
    assert_eq!(fs::read(&path).unwrap(), original);

    // -o writes atomically to another file.
    let out_file = r.0.path().join("out.yaml");
    let to_file = r.cmd(CLI, &["converge", "HEAD", "-o", "out.yaml"]);
    assert!(to_file.status.success(), "{}", report(&to_file));
    assert!(to_file.stdout.is_empty());
    assert_eq!(
        graph(&fs::read(&out_file).unwrap())["importers"]["apps/web"]["devDependencies"]["right"]["version"],
        "1.0.0"
    );

    // -w updates pnpm-lock.yaml in place.
    let write = r.cmd(CLI, &["converge", "HEAD", "--write"]);
    assert!(write.status.success(), "{}", report(&write));
    assert!(write.stdout.is_empty());
    assert_eq!(
        graph(&fs::read(&path).unwrap())["importers"]["apps/web"]["devDependencies"]["right"]["version"],
        "1.0.0"
    );
    assert_eq!(
        r.cmd(CLI, &["converge", "HEAD", "--check"]).status.code(),
        Some(0)
    );
}

#[test]
fn validate_workspace_exit_status_is_independent_of_output_format() {
    let workspace = tempfile::tempdir().unwrap();
    fs::write(
        workspace.path().join("package.json"),
        r#"{"name":"probe","version":"1.0.0","packageManager":"pnpm@10.34.9"}"#,
    )
    .unwrap();
    let lock = workspace.path().join("pnpm-lock.yaml");
    for (contents, status) in [
        (None, 2),
        (Some("lockfileVersion: '8.0'\n"), 2),
        (
            Some(
                "lockfileVersion: '9.0'\nsettings: {autoInstallPeers: true, excludeLinksFromLockfile: false, peersSuffixMaxLength: 999}\nimporters: {'.': {}}\n",
            ),
            1,
        ),
    ] {
        if let Some(text) = contents {
            fs::write(&lock, text).unwrap();
        }
        for format in [&[][..], &["--json"][..], &["--format", "json"][..]] {
            let output = Command::new(CLI)
                .current_dir(workspace.path())
                .args(["validate", "--workspace"])
                .args(format)
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(status), "{}", report(&output));
        }
    }
}

#[test]
fn validate_json_directory_flag_driver_setup_completions_and_man_work() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let valid = "\
lockfileVersion: '9.0'
importers:
  .: {}
";
    fs::write(ws.join("pnpm-lock.yaml"), valid).unwrap();

    // -C / --directory works from outside the workspace.
    let ok = Command::new(CLI)
        .current_dir(dir.path())
        .args(["-C", ws.to_str().unwrap(), "validate", "--json"])
        .output()
        .unwrap();
    assert_eq!(ok.status.code(), Some(0), "{}", report(&ok));
    let parsed: Value = serde_json::from_slice(&ok.stdout).unwrap();
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["issues"], json!([]));

    // --format json works identically and reports graph issues with exit code 1.
    fs::write(
        ws.join("pnpm-lock.yaml"),
        "\
lockfileVersion: '9.0'
importers:
  .:
    dependencies:
      foo:
        specifier: 1.0.0
        version: 1.0.0
packages:
  foo@1.0.0:
    resolution: {tarball: https://example.org/foo-1.0.0.tgz}
snapshots: {}
",
    )
    .unwrap();
    let bad = Command::new(CLI)
        .current_dir(&ws)
        .args(["validate", "--format", "json"])
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(1), "{}", report(&bad));
    let parsed: Value = serde_json::from_slice(&bad.stdout).unwrap();
    assert_eq!(parsed["ok"], false);
    assert!(!parsed["issues"].as_array().unwrap().is_empty());

    // driver setup prints instructions by default and applies git config with --apply.
    let repo = Repo::new();
    let printed = repo.cmd(CLI, &["driver", "setup"]);
    assert!(printed.status.success(), "{}", report(&printed));
    let text = String::from_utf8(printed.stdout).unwrap();
    assert!(text.contains("/pnpm-lock.yaml merge=locksmith"), "{text}");
    assert!(text.contains("driver run -- %O %A %B %P"), "{text}");

    let applied = repo.cmd(
        CLI,
        &["driver", "setup", "--bin", "custom-locksmith", "--apply"],
    );
    assert!(applied.status.success(), "{}", report(&applied));
    assert_eq!(
        repo.git(&["config", "--local", "merge.locksmith.driver"])
            .trim(),
        "custom-locksmith driver run -- %O %A %B %P"
    );

    // completions and man subcommands emit non-empty output.
    let comp = Command::new(CLI)
        .args(["completions", "zsh"])
        .output()
        .unwrap();
    assert!(comp.status.success(), "{}", report(&comp));
    assert!(String::from_utf8_lossy(&comp.stdout).contains("locksmith"));

    let man = Command::new(CLI).args(["man"]).output().unwrap();
    assert!(man.status.success(), "{}", report(&man));
    assert!(String::from_utf8_lossy(&man.stdout).contains(".TH locksmith"));

    let sub_man = Command::new(CLI).args(["man", "merge"]).output().unwrap();
    assert!(sub_man.status.success(), "{}", report(&sub_man));
    assert!(String::from_utf8_lossy(&sub_man.stdout).contains(".TH merge"));
}

#[test]
fn local_driver_registration_uses_the_members_workspace_installation() {
    let repo = Repo::new();
    repo.write("node_modules/.bin/locksmith", "");
    repo.write("nested/pnpm-workspace.yaml", "packages: ['apps/*']\n");
    repo.write("nested/apps/web/package.json", "{}");

    let register = |member: &str| {
        let result = repo.cmd(CLI, &["-C", member, "driver", "setup", "--apply"]);
        assert!(result.status.success(), "{}", report(&result));
        repo.git(&["config", "--local", "merge.locksmith.driver"])
            .trim()
            .to_owned()
    };
    assert_eq!(
        register("apps/web"),
        "./node_modules/.bin/locksmith driver run -- %O %A %B %P"
    );
    assert_eq!(
        register("nested/apps/web"),
        "locksmith driver run -- %O %A %B %P"
    );
    repo.write("nested/node_modules/.bin/locksmith", "");
    assert_eq!(
        register("nested/apps/web"),
        "./nested/node_modules/.bin/locksmith driver run -- %O %A %B %P"
    );
}

#[test]
fn driver_setup_previews_the_installed_executable_outside_git() {
    let dir = tempfile::tempdir().unwrap();
    write_input(dir.path(), "node_modules/.bin/locksmith", "#!/bin/sh\n");
    let result = Command::new(CLI)
        .current_dir(dir.path())
        .env("GIT_CEILING_DIRECTORIES", dir.path().parent().unwrap())
        .args(["driver", "setup"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", report(&result));
    let installed = dir
        .path()
        .canonicalize()
        .unwrap()
        .join("node_modules/.bin/locksmith");
    assert!(
        String::from_utf8(result.stdout)
            .unwrap()
            .contains(installed.to_str().unwrap())
    );
}

#[test]
fn driver_setup_quotes_paths_patterns_and_resolves_subdirectory_bins() {
    let repo = Repo::new();

    // Spaces and apostrophes in --bin are shell-escaped inside driver_cmd AND in the printed git config command.
    let bin = "/opt/Bob's Tools/locksmith";
    let printed = repo.cmd(
        CLI,
        &[
            "driver",
            "setup",
            "--bin",
            bin,
            "--lockfile",
            "/apps/my app/pnpm-lock.yaml",
        ],
    );
    assert!(printed.status.success(), "{}", report(&printed));
    let out = String::from_utf8(printed.stdout).unwrap();
    assert!(
        out.contains("\"/apps/my app/pnpm-lock.yaml\" merge=locksmith"),
        "{out}"
    );
    let driver_config_line = out
        .lines()
        .find(|line| line.starts_with("git config --local merge.locksmith.driver "))
        .expect("printed git config driver line");
    let exec = repo.cmd("sh", &["-c", driver_config_line]);
    assert!(exec.status.success(), "{}", report(&exec));
    assert_eq!(
        repo.git(&["config", "--local", "merge.locksmith.driver"])
            .trim(),
        "'/opt/Bob'\\''s Tools/locksmith' driver run -- %O %A %B %P"
    );

    // Applying stores the properly escaped executable inside merge.locksmith.driver.
    let applied = repo.cmd(CLI, &["driver", "setup", "--bin", bin, "--apply"]);
    assert!(applied.status.success(), "{}", report(&applied));
    assert_eq!(
        repo.git(&["config", "--local", "merge.locksmith.driver"])
            .trim(),
        "'/opt/Bob'\\''s Tools/locksmith' driver run -- %O %A %B %P"
    );

    // Glob characters without whitespace remain unquoted in .gitattributes.
    let glob = repo.cmd(CLI, &["driver", "setup", "--lockfile", "**/pnpm-lock.yaml"]);
    assert!(glob.status.success(), "{}", report(&glob));
    assert!(
        String::from_utf8(glob.stdout)
            .unwrap()
            .contains("**/pnpm-lock.yaml merge=locksmith")
    );

    // Leading `!` is escaped at the pattern layer, and `%` in --bin is doubled for Git expansion.
    let special = repo.cmd(
        CLI,
        &[
            "driver",
            "setup",
            "--bin",
            "/opt/100%fast/locksmith",
            "--lockfile",
            "!special/pnpm-lock.yaml",
        ],
    );
    assert!(special.status.success(), "{}", report(&special));
    let special_out = String::from_utf8(special.stdout).unwrap();
    assert!(
        special_out.contains("\\!special/pnpm-lock.yaml merge=locksmith"),
        "{special_out}"
    );
    assert!(special_out.contains("100%%fast/locksmith"), "{special_out}");
    let special_space = repo.cmd(
        CLI,
        &["driver", "setup", "--lockfile", "!my app/pnpm-lock.yaml"],
    );
    assert!(special_space.status.success(), "{}", report(&special_space));
    assert!(
        String::from_utf8(special_space.stdout)
            .unwrap()
            .contains("\"\\\\!my app/pnpm-lock.yaml\" merge=locksmith")
    );

    // Running driver setup from a subdirectory resolves local node_modules/.bin/locksmith relative to repo root.
    repo.write("nested/node_modules/.bin/locksmith", "#!/bin/sh\n");
    let sub = Command::new(CLI)
        .current_dir(repo.0.path().join("nested"))
        .args(["driver", "setup"])
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(sub.status.success(), "{}", report(&sub));
    assert!(
        String::from_utf8(sub.stdout)
            .unwrap()
            .contains("./nested/node_modules/.bin/locksmith driver run -- %O %A %B %P")
    );
}

#[test]
fn repair_write_guards_dirty_worktree_and_repair_check_names_commit() {
    let repo = Repo::new();
    let original = repo.git(&["show", "HEAD:pnpm-lock.yaml"]);
    let mut damaged: Value = serde_json::from_str(&original).unwrap();
    damaged["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("left@1.0.0")
        .unwrap();
    repo.write("pnpm-lock.yaml", &damaged.to_string());
    repo.commit("drop one live snapshot");

    // --check reports the commit ref and commit requirement with exit code 1.
    let check = repo.cmd(CLI, &["repair", "HEAD", "--check"]);
    assert_eq!(check.status.code(), Some(1), "{}", report(&check));
    let stderr = String::from_utf8_lossy(&check.stderr);
    assert!(stderr.contains("HEAD:pnpm-lock.yaml"), "{stderr}");
    assert!(stderr.contains("commit"), "{stderr}");

    // Dirty worktree blocks --write and directs user to --output FILE.
    repo.write("pnpm-lock.yaml", "uncommitted worktree edit\n");
    let blocked = repo.cmd(CLI, &["repair", "HEAD", "--write"]);
    assert_eq!(blocked.status.code(), Some(2), "{}", report(&blocked));
    let stderr = String::from_utf8_lossy(&blocked.stderr);
    assert!(stderr.contains("--output FILE"), "{stderr}");
    assert_eq!(
        fs::read_to_string(repo.0.path().join("pnpm-lock.yaml")).unwrap(),
        "uncommitted worktree edit\n"
    );

    // A repair from Git can reconstruct a missing worktree lockfile.
    let path = repo.0.path().join("pnpm-lock.yaml");
    fs::remove_file(&path).unwrap();
    let restored = repo.cmd(CLI, &["repair", "HEAD", "--write"]);
    assert!(restored.status.success(), "{}", report(&restored));
    assert_eq!(graph(&fs::read(&path).unwrap()), graph(original.as_bytes()));

    // Matching worktree allows --write in place and preserves file permissions.
    repo.write("pnpm-lock.yaml", &damaged.to_string());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(
            repo.0.path().join("pnpm-lock.yaml"),
            fs::Permissions::from_mode(0o640),
        )
        .unwrap();
    }
    let written = repo.cmd(CLI, &["repair", "HEAD", "--write"]);
    assert!(written.status.success(), "{}", report(&written));
    assert_eq!(
        graph(&fs::read(repo.0.path().join("pnpm-lock.yaml")).unwrap()),
        graph(original.as_bytes())
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(repo.0.path().join("pnpm-lock.yaml"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o640);
    }
}

#[test]
fn cli_help_color_and_golden_structure_stay_consistent() {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        Command::new(CLI)
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap()
    };

    // --color=always emits ANSI escapes in clap help; --color=never strips them.
    let colored = run(&["--color=always", "--help"]);
    assert!(colored.status.success());
    assert!(
        String::from_utf8_lossy(&colored.stdout).contains("\x1b["),
        "expected ANSI styling with --color=always"
    );

    let plain = run(&["--color=never", "--help"]);
    assert!(plain.status.success());
    let plain_text = String::from_utf8(plain.stdout).unwrap();
    assert!(!plain_text.contains("\x1b["));
    for expected in [
        "Usage: locksmith [OPTIONS] [COMMAND]",
        "Commands:",
        "Global options:",
        "Examples:",
        "merge",
        "converge",
        "repair",
        "validate",
        "inspect",
        "driver",
        "completions",
        "man",
    ] {
        assert!(
            plain_text.contains(expected),
            "missing {expected:?} in:\n{plain_text}"
        );
    }

    // Short -h is concise and points to --help.
    let short = run(&["--color=never", "-h"]);
    assert!(short.status.success());
    let short_text = String::from_utf8(short.stdout).unwrap();
    assert!(
        short_text.contains("see more with '--help'"),
        "{short_text}"
    );
    assert!(!short_text.contains("Examples:"), "{short_text}");

    // Parse error honors --color=always and --color=never.
    let err_colored = run(&["--color=always", "merge"]);
    assert_eq!(err_colored.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&err_colored.stderr).contains("\x1b["));

    let err_plain = run(&["--color=never", "merge"]);
    assert_eq!(err_plain.status.code(), Some(2));
    assert!(!String::from_utf8_lossy(&err_plain.stderr).contains("\x1b["));
}

#[test]
fn cli_no_orphans_and_canonical_flags_work_across_commands() {
    // 1. validate --no-orphans and --canonical (text and JSON)
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let messy_with_orphan = "\
# comment
lockfileVersion: \"9.0\"
overrides:
  zeta: 1.0.0
  alpha: 2.0.0
packages:
  orphan@1.0.0:
    resolution: {integrity: sha512-orphan}
  live@1.0.0:
    resolution: {integrity: sha512-live}
importers:
  .:
    dependencies:
      live:
        specifier: 1.0.0
        version: 1.0.0
snapshots:
  orphan@1.0.0: {}
  live@1.0.0: {}
";
    write_input(root, "pnpm-lock.yaml", messy_with_orphan);

    // Default validate passes (all references are valid).
    let default_ok = Command::new(CLI)
        .current_dir(root)
        .args(["validate"])
        .output()
        .unwrap();
    assert_eq!(default_ok.status.code(), Some(0), "{}", report(&default_ok));

    // validate --no-orphans fails with exit code 1 and reports orphan paths in JSON.
    let orphan_err = Command::new(CLI)
        .current_dir(root)
        .args(["validate", "--no-orphans", "--json"])
        .output()
        .unwrap();
    assert_eq!(orphan_err.status.code(), Some(1), "{}", report(&orphan_err));
    let parsed: Value = serde_json::from_slice(&orphan_err.stdout).unwrap();
    assert_eq!(parsed["ok"], false);
    assert!(
        parsed["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["path"] == json!(["snapshots", "orphan@1.0.0"]))
    );

    // validate --canonical fails with exit code 1.
    let canonical_err = Command::new(CLI)
        .current_dir(root)
        .args(["validate", "--canonical"])
        .output()
        .unwrap();
    assert_eq!(
        canonical_err.status.code(),
        Some(1),
        "{}",
        report(&canonical_err)
    );

    // 2. merge --canonical emits canonical YAML while preserving overrides order.
    let merged = Command::new(CLI)
        .current_dir(root)
        .args([
            "merge",
            "pnpm-lock.yaml",
            "pnpm-lock.yaml",
            "pnpm-lock.yaml",
            "--canonical",
        ])
        .output()
        .unwrap();
    assert!(merged.status.success(), "{}", report(&merged));
    let merged_yaml = String::from_utf8(merged.stdout).unwrap();
    write_input(root, "merged.yaml", &merged_yaml);
    let merged_ok = Command::new(CLI)
        .current_dir(root)
        .args(["validate", "--no-orphans", "--canonical", "merged.yaml"])
        .output()
        .unwrap();
    assert_eq!(merged_ok.status.code(), Some(0), "{}", report(&merged_ok));
    assert!(
        merged_yaml.find("zeta:").unwrap() < merged_yaml.find("alpha:").unwrap(),
        "overrides order must be preserved:\n{merged_yaml}"
    );

    // 3. repair --no-orphans --canonical cleans a broken unreachable orphan and formats canonically.
    let repo = Repo::new();
    let broken_orphan = "\
lockfileVersion: '9.0'
packages:
  left@1.0.0:
    resolution: {integrity: sha512-left}
  right@1.0.0:
    resolution: {integrity: sha512-right}
  broken-orphan@1.0.0:
    resolution: {integrity: sha512-orphan}
importers:
  .: {}
  apps/web:
    dependencies:
      left: {specifier: 1.0.0, version: 1.0.0}
    devDependencies:
      right: {specifier: ^1.0.0, version: 1.0.0}
snapshots:
  left@1.0.0: {}
  right@1.0.0: {}
  broken-orphan@1.0.0:
    dependencies:
      missing: 9.9.9
";
    repo.write("pnpm-lock.yaml", broken_orphan);
    repo.commit("broken orphan and non-canonical formatting");

    let check_before = repo.cmd(CLI, &["repair", "--no-orphans", "--canonical", "--check"]);
    assert_eq!(
        check_before.status.code(),
        Some(1),
        "{}",
        report(&check_before)
    );
    let repaired = repo.cmd(CLI, &["repair", "--no-orphans", "--canonical", "--write"]);
    assert!(repaired.status.success(), "{}", report(&repaired));
    let valid_after = repo.cmd(CLI, &["validate", "--no-orphans", "--canonical"]);
    assert_eq!(
        valid_after.status.code(),
        Some(0),
        "{}",
        report(&valid_after)
    );
    repo.commit("repaired canonical lockfile");
    let check_after = repo.cmd(CLI, &["repair", "--no-orphans", "--canonical", "--check"]);
    assert_eq!(
        check_after.status.code(),
        Some(0),
        "{}",
        report(&check_after)
    );

    // 4. converge --no-orphans --canonical prunes pre-existing orphans and canonicalizes.
    let valid_orphan = broken_orphan.replace(
        "  broken-orphan@1.0.0:\n    dependencies:\n      missing: 9.9.9",
        "  broken-orphan@1.0.0: {}",
    );
    repo.write("pnpm-lock.yaml", &valid_orphan);
    repo.commit("valid pre-existing orphan");
    let conv_check = repo.cmd(
        CLI,
        &["converge", "HEAD", "--no-orphans", "--canonical", "--check"],
    );
    assert_eq!(conv_check.status.code(), Some(1), "{}", report(&conv_check));
    let conv_write = repo.cmd(
        CLI,
        &["converge", "HEAD", "--no-orphans", "--canonical", "--write"],
    );
    assert!(conv_write.status.success(), "{}", report(&conv_write));
    let conv_valid = repo.cmd(CLI, &["validate", "--no-orphans", "--canonical"]);
    assert_eq!(conv_valid.status.code(), Some(0), "{}", report(&conv_valid));
}
