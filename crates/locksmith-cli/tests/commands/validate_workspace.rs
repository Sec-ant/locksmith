use super::*;

#[test]
fn validate_checks_a_standalone_lockfile_without_writing_it() {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        Command::new(CLI)
            .current_dir(dir.path())
            .args(args)
            .output()
            .unwrap()
    };
    let valid = "\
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
snapshots:
  foo@1.0.0: {}
";
    let default_file = dir.path().join("pnpm-lock.yaml");
    fs::write(&default_file, valid).unwrap();
    let ok = run(&["validate"]);
    assert_eq!(ok.status.code(), Some(0), "{}", report(&ok));
    assert!(ok.stdout.is_empty() && ok.stderr.is_empty());
    assert_eq!(fs::read_to_string(default_file).unwrap(), valid);

    let candidate = dir.path().join("candidate.yaml");
    for (input, status, diagnostic) in [
        (format!("{valid}  foo@1.0.0: {{}}\n"), 1, "duplicate"),
        (
            valid.replace("snapshots:\n  foo@1.0.0: {}", "snapshots: {}"),
            1,
            "missing snapshot foo@1.0.0",
        ),
        (
            "lockfileVersion: '6.0'\n".into(),
            2,
            "unsupported lockfileVersion",
        ),
    ] {
        fs::write(&candidate, &input).unwrap();
        let result = run(&["validate", "candidate.yaml"]);
        assert_eq!(result.status.code(), Some(status), "{}", report(&result));
        assert!(result.stdout.is_empty());
        assert!(String::from_utf8_lossy(&result.stderr).contains(diagnostic));
        assert_eq!(fs::read_to_string(&candidate).unwrap(), input);
    }
    let missing = run(&["validate", "missing.yaml"]);
    assert_eq!(missing.status.code(), Some(2), "{}", report(&missing));
    assert!(missing.stdout.is_empty());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("missing.yaml"));
}

#[test]
fn validate_workspace_detects_manifest_and_membership_drift() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    let member = root.join("apps/web");
    fs::create_dir_all(root.join("apps/example")).unwrap();
    fs::create_dir_all(&member).unwrap();
    write_input(&root, "package.json", r#"{"private":true}"#);
    write_input(&root, "apps/example/package.json", "{}");
    write_input(
        &root,
        "pnpm-workspace.yaml",
        "packages: ['apps/*', '!apps/example']\n",
    );
    let manifest = member.join("package.json");
    let current = r#"{"dependencies":{"foo":"^1.0.0"}}"#;
    fs::write(&manifest, current).unwrap();
    let lock = "\
lockfileVersion: '9.0'
importers:
  .: {}
  apps/web:
    dependencies:
      foo:
        specifier: ^1.0.0
        version: 1.0.0
packages:
  foo@1.0.0:
    resolution: {tarball: https://example.org/foo-1.0.0.tgz}
snapshots:
  foo@1.0.0: {}
";
    let file = root.join("pnpm-lock.yaml");
    fs::write(&file, lock).unwrap();
    let run = |args: &[&str]| {
        Command::new(CLI)
            .current_dir(dir.path())
            .arg("validate")
            .args(args)
            .arg("project/pnpm-lock.yaml")
            .output()
            .unwrap()
    };
    let check = || run(&["--workspace"]);
    let expect_stale = |diagnostic: &str| {
        let result = check();
        assert_eq!(result.status.code(), Some(1), "{}", report(&result));
        assert!(result.stdout.is_empty());
        assert!(String::from_utf8_lossy(&result.stderr).contains(diagnostic));
    };
    let result = check();
    assert!(result.status.success(), "{}", report(&result));
    assert!(result.stdout.is_empty() && result.stderr.is_empty());

    fs::write(&manifest, current.replace("^1.0.0", "^2.0.0")).unwrap();
    expect_stale("dependency foo");
    assert!(run(&[]).status.success());
    fs::write(&manifest, current).unwrap();

    let new_member = root.join("apps/new");
    fs::create_dir(&new_member).unwrap();
    fs::write(new_member.join("package.yaml"), "name: new\n").unwrap();
    expect_stale("missing importer");
    fs::remove_file(new_member.join("package.yaml")).unwrap();
    fs::remove_file(manifest).unwrap();
    expect_stale("absent project");
    assert_eq!(fs::read_to_string(file).unwrap(), lock);
}

#[test]
fn validate_checks_workspace_members_without_a_root_manifest() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for (name, manifest) in [
        (
            "app",
            r#"{"name":"app","dependencies":{"lib":"workspace:*"}}"#,
        ),
        ("lib", r#"{"name":"lib","version":"1.0.0"}"#),
    ] {
        fs::create_dir(root.join(name)).unwrap();
        fs::write(root.join(name).join("package.json"), manifest).unwrap();
    }
    write_input(root, "pnpm-workspace.yaml", "packages: [app, lib]\n");
    let mut lock = json!({"lockfileVersion":"9.0","importers":{
        "app":{"dependencies":{"lib":{"specifier":"workspace:*","version":"link:../lib"}}},"lib":{}
    }});
    write_input(root, "pnpm-lock.yaml", &lock);
    check_workspace(root, 0, ());

    lock["importers"]["."] = json!({});
    write_input(root, "pnpm-lock.yaml", &lock);
    let result = check_workspace(root, 1, ());
    assert!(String::from_utf8_lossy(&result.stderr).contains("absent project"));
}

#[test]
fn validate_checks_the_member_selected_by_a_workspace_link() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(
        root,
        "pnpm-workspace.yaml",
        "packages: [lib, other]\ncatalog: {alias: 'workspace:@local/lib@^1'}\n",
    );
    let member =
        json!({"name":"@local/lib","version":"1.2.0","publishConfig":{"directory":"dist"}});
    fs::create_dir(root.join("lib")).unwrap();
    fs::create_dir(root.join("other")).unwrap();
    write_input(root, "lib/package.json", &member);
    write_input(
        root,
        "other/package.json",
        r#"{"name":"@local/lib","version":"2.0.0"}"#,
    );
    for (name, specifier, target, expected) in [
        ("@local/lib", "workspace:^1", "lib/dist", 0),
        ("@local/lib", "workspace:^1", "other", 1),
        ("alias", "workspace:@local/lib@^1", "lib/dist", 0),
        ("alias", "catalog:", "lib/dist", 0),
        ("alias", "catalog:", "other", 1),
        ("renamed", "workspace:*", "lib/dist", 1),
        ("alias", "workspace:@local/lib@latest", "lib/dist", 0),
        ("alias", "workspace:./lib", "lib", 0),
        ("alias", "workspace:./lib", "other", 1),
        ("alias", "workspace:./unbuilt", "unbuilt", 0),
        ("alias", "link:../external", "../external", 0),
    ] {
        write_input(
            root,
            "package.json",
            json!({"dependencies":{name:specifier}}),
        );
        let lock = json!({"lockfileVersion":"9.0","importers":{
            ".":{"dependencies":{name:{"specifier":specifier,"version":format!("link:{target}")}}},
            "lib":{"publishDirectory":"dist"},"other":{}
        }});
        write_input(root, "pnpm-lock.yaml", &lock);
        let result = check_workspace(root, expected, (name, specifier, target));
        if expected == 1 {
            assert!(String::from_utf8_lossy(&result.stderr).contains(name));
        }
    }
}

#[test]
fn validate_allows_omitted_implicit_workspace_links_supported_by_pnpm() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("lib")).unwrap();
    write_input(
        root,
        "lib/package.json",
        r#"{"name":"lib","version":"1.0.0"}"#,
    );
    for (pnpm, linking, name, spec, status) in [
        ("10.33.2", true, "lib", "^1", 1),
        ("11.28.10", true, "lib", "^1", 1),
        ("11.28.11", true, "lib", "^1", 0),
        ("11.28.11", true, "lib", "catalog:", 0),
        ("12.5.1", true, "lib", "^1", 1),
        ("12.6.0", true, "alias", "npm:lib@^1", 0),
        ("12.6.0", true, "lib", "catalog:", 1),
        ("12.18.0", true, "lib", "catalog:", 0),
        ("12.18.0", true, "lib", "^2", 1),
        ("12.18.0", true, "external", "^1", 1),
        ("12.18.0", true, "lib", "workspace:^1", 1),
        ("12.18.0", false, "lib", "^1", 1),
    ] {
        write_input(
            root,
            "package.json",
            json!({"packageManager":format!("pnpm@{pnpm}"),"dependencies":{name:spec}}),
        );
        write_input(
            root,
            "pnpm-workspace.yaml",
            format!(
                "packages: [lib]\npmOnFail: ignore\nexcludeLinksFromLockfile: true\nlinkWorkspacePackages: {linking}\ncatalog: {{lib: '^1'}}\n"
            ),
        );
        let lock = json!({"lockfileVersion":"9.0","settings":{"excludeLinksFromLockfile":true},"importers":{".":{},"lib":{}}});
        write_input(root, "pnpm-lock.yaml", &lock);
        check_workspace(root, status, (pnpm, name, spec));
    }
}

#[test]
fn validate_requires_a_local_resolution_for_workspace_dependencies() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(
        root,
        "pnpm-workspace.yaml",
        "packages: [app, lib]\ncatalog: {alias: 'workspace:lib@^1'}\n",
    );
    write_input(root, "package.json", "{}");
    fs::create_dir(root.join("app")).unwrap();
    fs::create_dir(root.join("lib")).unwrap();
    write_input(
        root,
        "lib/package.json",
        r#"{"name":"lib","version":"1.2.0"}"#,
    );
    let registry = ("1.2.0", "lib@1.2.0", None);
    let local = ("file:lib", "lib@file:lib", Some("lib"));
    let alias = ("lib@file:lib", "lib@file:lib", Some("lib"));
    let wrong_name = ("other@file:lib", "other@file:lib", Some("lib"));
    let wrong_target = ("file:app", "lib@file:app", Some("app"));
    let wrong_record = ("file:lib", "lib@file:lib", Some("app"));
    for (name, specifier, (pin, key, directory), expected) in [
        ("lib", "^1", registry, 0),
        ("lib", "workspace:^1", registry, 1),
        ("lib", "workspace:^1", local, 0),
        ("alias", "workspace:lib@^1", alias, 0),
        ("alias", "catalog:", alias, 0),
        ("alias", "workspace:../lib", alias, 0),
        ("lib", "workspace:^2", local, 1),
        ("alias", "workspace:lib@^1", wrong_name, 1),
        ("alias", "workspace:../lib", wrong_name, 1),
        ("lib", "workspace:^1", wrong_target, 1),
        ("lib", "workspace:^1", wrong_record, 1),
    ] {
        let meta = json!({name:{"injected":true}});
        write_input(
            root,
            "app/package.json",
            json!({"dependencies":{name:specifier},"dependenciesMeta":meta}),
        );
        let resolution = directory.map_or_else(
            || json!({"integrity":"sha512-abc"}),
            |path| json!({"type":"directory","directory":path}),
        );
        let mut lock = json!({"lockfileVersion":"9.0","importers":{".":{},"lib":{},"app":{
            "dependencies":{name:{"specifier":specifier,"version":pin}},"dependenciesMeta":meta
        }},"packages":{key:{"resolution":resolution}},"snapshots":{key:{}}});
        if specifier == "catalog:" {
            lock["catalogs"] =
                json!({"default":{"alias":{"specifier":"workspace:lib@^1","version":"file:lib"}}});
        }
        write_input(root, "pnpm-lock.yaml", &lock);
        check_workspace(root, expected, (name, specifier, pin));
    }
}

#[test]
fn validate_compares_unused_recorded_catalog_specifiers() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(root, "package.json", "{}");
    let lock = json!({"lockfileVersion":"9.0","importers":{".":{}},"catalogs":{
        "tools":{"foo":{"specifier":"^1","version":"1.2.0"}}
    }});
    write_input(root, "pnpm-lock.yaml", &lock);
    for (config, expected) in [
        ("catalogs: {tools: {foo: '^1', bar: '*'}}", 0),
        ("catalogs: {tools: {foo: '^1.1'}}", 1),
        ("catalog: {foo: '^1'}", 1),
    ] {
        write_input(
            root,
            "pnpm-workspace.yaml",
            format!("packages: []\n{config}\n"),
        );
        let result = check_workspace(root, expected, config);
        if expected == 1 {
            assert!(String::from_utf8_lossy(&result.stderr).contains("tools/foo"));
        }
    }
}

#[test]
fn validate_filters_ignored_optional_declarations_before_selecting_the_dependency_group() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let pin = json!({"specifier":"^1","version":"1.0.0"});
    let optional = json!({"optionalDependencies":{"foo":"^1"}});
    let peer = json!({"optionalDependencies":{"foo":"*"},"peerDependencies":{"foo":"^1"}});
    let dev = json!({"optionalDependencies":{"foo":"*"},"devDependencies":{"foo":"^1"}});
    let both = json!({"optionalDependencies":{"foo":"^1"},"dependencies":{"foo":"*"}});
    let prod_group = Some("dependencies");
    let opt_group = Some("optionalDependencies");
    for (manager, manifest, rules, group, status) in [
        ("10.28.1", &optional, vec!["foo"], None, 0),
        ("10.28.1", &both, vec!["f*"], None, 0),
        ("10.28.1", &dev, vec!["foo"], Some("devDependencies"), 0),
        ("10.28.1", &peer, vec!["foo"], prod_group, 0),
        ("12.15.0", &peer, vec!["foo"], prod_group, 1),
        ("12.15.0", &peer, vec!["foo"], None, 0),
        ("10.28.1", &optional, vec!["f*", "!foo"], opt_group, 0),
        ("11.21.0", &optional, vec!["f*", "!foo"], opt_group, 1),
        ("10.28.1", &optional, vec!["!foo", "f*"], None, 0),
        (
            "10.28.1",
            &json!({"dependencies":{"foo":"^1"}}),
            vec!["foo"],
            None,
            1,
        ),
        ("10.28.1", &optional, vec!["bar"], None, 1),
        ("10.28.1", &optional, vec!["foo"], opt_group, 1),
    ] {
        let mut manifest = manifest.clone();
        manifest["packageManager"] = json!(format!("pnpm@{manager}"));
        write_input(root, "package.json", &manifest);
        write_input(
            root,
            "pnpm-workspace.yaml",
            json!({"packages":[], "pmOnFail":"ignore", "ignoredOptionalDependencies":rules}),
        );
        let mut recorded = rules.clone();
        recorded.sort_unstable();
        let mut lock = json!({"lockfileVersion":"9.0","ignoredOptionalDependencies":recorded,"importers":{".":{}}});
        if let Some(group) = group {
            lock["importers"]["."][group] = json!({"foo":pin});
            lock["packages"] = json!({"foo@1.0.0":{"resolution":{}}});
            lock["snapshots"] = json!({"foo@1.0.0":{}});
        }
        write_input(root, "pnpm-lock.yaml", &lock);
        check_workspace(root, status, (&manifest, &rules));
    }
}

#[test]
fn legacy_pnpm_keeps_workspace_members_when_dev_engines_names_npm() {
    let repo = Repo::new();
    repo.write("pnpm-workspace.yaml", "{}\n");
    for version in ["9.15.9", "10.4.1"] {
        let manifest = json!({"packageManager":format!("pnpm@{version}"),
            "devEngines":{"packageManager":{"name":"npm","version":"^11"}}});
        repo.write("package.json", &manifest.to_string());
        repo.commit("record a legacy pnpm workspace with npm engine metadata");
        check_workspace(repo.0.path(), 0, version);
        let repaired = repo.cmd(CLI, &["repair", "HEAD"]);
        assert!(repaired.status.success(), "{}", report(&repaired));
        assert!(
            graph(&repaired.stdout)["importers"]
                .get("apps/web")
                .is_some()
        );
    }
}

#[test]
fn a_locked_modern_manager_uses_dev_engines_over_a_legacy_pin() {
    let repo = Repo::new();
    repo.write("package.json", r#"{"packageManager":"pnpm@9.15.9","devEngines":{"packageManager":{"name":"pnpm","version":"^12.20.0"}}}"#);
    let project = repo.git(&["show", "HEAD:pnpm-lock.yaml"]);
    let input = with_recorded_manager("12.21.0", &project);
    repo.write("pnpm-workspace.yaml", "packages: ['apps/*']\n");
    repo.write("pnpm-lock.yaml", &input);
    repo.commit("record the package manager selected by devEngines");
    check_workspace(repo.0.path(), 0, "modern bootstrap");
    let out = repo.cmd(CLI, &["converge", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(out.stdout, input.as_bytes());
    let manifest: Value = serde_json::from_str(&repo.git(&["show", "HEAD:package.json"])).unwrap();
    let member: Value =
        serde_json::from_str(&repo.git(&["show", "HEAD:apps/web/package.json"])).unwrap();
    for config in [json!({}), json!({"packageManager":"pnpm@12.21.0"})] {
        let context = json!({"target":"ours","manifests":{".":manifest,"apps/web":member},
            "configurations":[{},{},{}],"configuration":config,"patches":{}});
        repo.write("ctx.json", &context.to_string());
        let out = repo.cmd(
            CLI,
            &[
                "merge",
                "pnpm-lock.yaml",
                "pnpm-lock.yaml",
                "pnpm-lock.yaml",
                "--context",
                "ctx.json",
            ],
        );
        assert!(out.status.success(), "{}", report(&out));
        assert_eq!(graph(&out.stdout), graph(project.as_bytes()));
        let merged = Lockfile::parse(std::str::from_utf8(&out.stdout).unwrap()).unwrap();
        assert_eq!(
            merged.recorded_pnpm_version().unwrap().to_string(),
            "12.21.0"
        );
    }
}

#[cfg(unix)]
#[test]
fn parallel_workspace_validation_reports_the_first_error_without_waiting_on_a_fifo() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(root, "package.json", "{}");
    write_input(root, "pnpm-workspace.yaml", "packages: ['apps/*']");
    write_input(
        root,
        "pnpm-lock.yaml",
        "lockfileVersion: '9.0'\nimporters: {.: {}}\n",
    );
    for index in 0..31 {
        let manifest = if index == 0 { "{invalid" } else { "{}" };
        write_input(root, &format!("apps/{index:02}/package.json"), manifest);
    }
    fs::create_dir(root.join("apps/31")).unwrap();
    let fifo = Command::new("mkfifo")
        .arg(root.join("apps/31/package.json"))
        .output()
        .unwrap();
    assert!(fifo.status.success(), "{}", report(&fifo));

    let out = output_with_timeout(
        Command::new(CLI)
            .current_dir(root)
            .args(["validate", "--workspace"]),
    );
    assert_eq!(out.status.code(), Some(2), "{}", report(&out));
    assert!(
        report(&out).contains("apps/00/package.json"),
        "{}",
        report(&out)
    );
}

#[test]
fn packed_workspace_commands_read_manifests_with_checkout_conversion_from_disk() {
    let repo = Repo::new();
    let root = repo.0.path();
    // The Git blob contains valid UTF-8 JSON while the worktree file is UTF-16.
    // Matching committed and staged OIDs does not make the disk JSON valid.
    let mut lock = graph(&fs::read(root.join("pnpm-lock.yaml")).unwrap());
    for index in 0..32 {
        let id = format!("apps/{index:02}");
        repo.write(&format!("{id}/package.json"), "{}");
        lock["importers"][id] = json!({});
    }
    repo.write(
        "apps/00/.gitattributes",
        "package.json working-tree-encoding=UTF-16LE\n",
    );
    let path = "apps/00/package.json";
    fs::write(root.join(path), [b'{', 0, b'}', 0]).unwrap();
    age_file_before_staging(&root.join(path));
    repo.write("pnpm-lock.yaml", &lock.to_string());
    repo.commit("converted member manifest");
    repo.git(&["gc", "--quiet"]);
    let oid = repo.git(&["rev-parse", "HEAD:apps/00/package.json"]);
    assert_eq!(repo.git(&["show", "HEAD:apps/00/package.json"]), "{}");
    assert_eq!(oid, repo.git(&["rev-parse", ":apps/00/package.json"]));
    assert_ne!(oid, repo.git(&["hash-object", "--no-filters", path]));

    // Neither nested checkout attributes, their absence on disk, nor their
    // staged deletion changes the bytes that workspace commands must parse.
    for change in ["present", "removed", "staged deletion"] {
        match change {
            "removed" => fs::remove_file(root.join("apps/00/.gitattributes")).unwrap(),
            "staged deletion" => {
                repo.git(&["rm", "--cached", "apps/00/.gitattributes"]);
                assert_eq!(oid, repo.git(&["rev-parse", ":apps/00/package.json"]));
                assert_ne!(oid, repo.git(&["hash-object", "--no-filters", path]));
            }
            _ => {}
        }
        for args in [["validate", "--workspace"], ["converge", "HEAD"]] {
            let out = repo.cmd(CLI, &args);
            assert_eq!(out.status.code(), Some(2), "{args:?}: {}", report(&out));
            assert!(
                report(&out).contains("apps/00/package.json"),
                "{args:?}: {}",
                report(&out)
            );
        }
    }
    fs::write(root.join(path), "{}").unwrap();
    for args in [["validate", "--workspace"], ["converge", "HEAD"]] {
        let out = repo.cmd(CLI, &args);
        assert!(out.status.success(), "{args:?}: {}", report(&out));
    }
}

#[cfg(unix)]
#[test]
fn workspace_commands_observe_same_size_manifest_changes_after_clean_filter_removal() {
    let repo = Repo::new();
    let root = repo.0.path();
    let mut lock = graph(&fs::read(root.join("pnpm-lock.yaml")).unwrap());
    for index in 0..32 {
        let id = format!("apps/{index:02}");
        repo.write(&format!("{id}/package.json"), "{}");
        lock["importers"][id] = json!({});
    }
    let file = "apps/web/package.json";
    let original = fs::read_to_string(root.join(file)).unwrap();
    let edited = original.replace("\"left\": \"1.0.0\"", "\"left\": \"2.0.0\"");
    assert_ne!(edited, original);
    assert_eq!(edited.len(), original.len());
    repo.write(file, &edited);
    age_file_before_staging(&root.join(file));
    repo.git(&[
        "config",
        "filter.manifest.clean",
        "sed 's/2\\.0\\.0/1.0.0/g'",
    ]);
    repo.write("apps/web/.gitattributes", "package.json filter=manifest\n");
    repo.write("pnpm-lock.yaml", &lock.to_string());
    repo.commit("filtered member");
    repo.git(&["gc", "--quiet"]);
    assert_eq!(repo.git(&["show", "HEAD:apps/web/package.json"]), original);
    repo.git(&["rm", "apps/web/.gitattributes"]);
    repo.git(&["config", "--remove-section", "filter.manifest"]);
    let oid = repo.git(&["rev-parse", "HEAD:apps/web/package.json"]);
    assert_eq!(oid, repo.git(&["rev-parse", ":apps/web/package.json"]));
    assert_ne!(oid, repo.git(&["hash-object", "--no-filters", file]));

    let validated = repo.cmd(CLI, &["validate", "--workspace"]);
    assert_eq!(validated.status.code(), Some(1), "{}", report(&validated));
    assert!(report(&validated).contains("apps/web") && report(&validated).contains("left"));
    let converged = repo.cmd(CLI, &["converge", "HEAD"]);
    assert!(!converged.status.success(), "{}", report(&converged));
    assert!(report(&converged).contains("apps/web") && report(&converged).contains("left"));
    assert!(converged.stdout.is_empty());

    // Once the installed lock matches the actual workspace declaration,
    // convergence must adopt the new pin, not the filtered baseline.
    lock["importers"]["apps/web"]["dependencies"]["left"] =
        json!({"specifier":"2.0.0","version":"2.0.0"});
    for section in ["packages", "snapshots"] {
        let old = lock[section]
            .as_object_mut()
            .unwrap()
            .remove("left@1.0.0")
            .unwrap();
        lock[section]["left@2.0.0"] = old;
    }
    repo.write("pnpm-lock.yaml", &lock.to_string());
    let validated = repo.cmd(CLI, &["validate", "--workspace"]);
    assert!(validated.status.success(), "{}", report(&validated));
    let converged = repo.cmd(CLI, &["converge", "HEAD"]);
    assert!(converged.status.success(), "{}", report(&converged));
    assert_eq!(graph(&converged.stdout)["importers"], lock["importers"]);
}

#[test]
fn workspace_commands_read_disk_manifests_instead_of_replaced_index_objects() {
    let repo = Repo::new();
    let root = repo.0.path();
    let mut lock = graph(&fs::read(root.join("pnpm-lock.yaml")).unwrap());
    for index in 0..32 {
        let id = format!("apps/{index:02}");
        // Distinct blobs let the replacement affect only one member.
        repo.write(
            &format!("{id}/package.json"),
            &json!({"name":format!("member{index}")}).to_string(),
        );
        lock["importers"][id] = json!({});
    }
    repo.write("apps/target/package.json", "{}");
    lock["importers"]["apps/target"] = json!({});
    repo.write("pnpm-lock.yaml", &lock.to_string());
    repo.commit("workspace members");
    repo.git(&["gc", "--quiet"]);
    let original = repo.git(&["rev-parse", "HEAD:apps/00/package.json"]);
    repo.write(
        "replacement.json",
        r#"{"name":"member0","dependencies":{"target":"link:../target"}}"#,
    );
    let replacement = repo.git(&["hash-object", "-w", "replacement.json"]);
    repo.git(&["replace", original.trim(), replacement.trim()]);

    // The replacement alters committed evidence. Make the baseline lock
    // consistent with that evidence, while preserving the actual worktree.
    let original_lock = repo.git(&["rev-parse", "HEAD:pnpm-lock.yaml"]);
    let mut baseline_lock = lock.clone();
    baseline_lock["importers"]["apps/00"]["dependencies"] =
        json!({"target":{"specifier":"link:../target","version":"link:../target"}});
    repo.write("replacement-lock.yaml", &baseline_lock.to_string());
    let replacement_lock = repo.git(&["hash-object", "-w", "replacement-lock.yaml"]);
    repo.git(&["replace", original_lock.trim(), replacement_lock.trim()]);

    let committed = repo.cmd(CLI, &["repair", "HEAD"]);
    assert!(committed.status.success(), "{}", report(&committed));
    assert_eq!(
        graph(&committed.stdout)["importers"],
        baseline_lock["importers"]
    );
    let validated = repo.cmd(CLI, &["validate", "--workspace"]);
    assert!(validated.status.success(), "{}", report(&validated));
    let converged = repo.cmd(CLI, &["converge", "HEAD"]);
    assert!(converged.status.success(), "{}", report(&converged));
    assert_eq!(graph(&converged.stdout)["importers"], lock["importers"]);
    // Native Git treats even an empty or false-looking value as disabling
    // replacement refs.
    for no_replace in ["1", "0", ""] {
        for operation in ["repair", "converge"] {
            let out = Command::new(CLI)
                .current_dir(root)
                .args([operation, "HEAD"])
                .env("GIT_NO_REPLACE_OBJECTS", no_replace)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            assert!(out.status.success(), "{operation}: {}", report(&out));
            assert_eq!(graph(&out.stdout)["importers"], lock["importers"]);
        }
    }
}

#[cfg(unix)]
#[test]
fn packed_nested_workspace_validates_aliases_and_manifest_drift() {
    let repo = Repo::new();
    let nested = repo.0.path().join("nested");
    write_input(&nested, "package.json", "{}");
    write_input(&nested, "pnpm-workspace.yaml", "packages: ['apps/*']");
    let mut lock = json!({"lockfileVersion":"9.0","importers":{".":{}}});
    for index in 0..32 {
        let id = format!("apps/{index:02}");
        write_input(&nested, &format!("{id}/package.json"), "{}");
        lock["importers"][id] = json!({});
    }
    write_input(&nested, "pnpm-lock.yaml", lock.to_string());
    repo.commit("nested workspace");
    repo.git(&["gc", "--quiet"]);
    check_workspace(&nested, 0, "clean nested workspace");

    std::os::unix::fs::symlink("00", nested.join("apps/alias")).unwrap();
    lock["importers"]["apps/alias"] = json!({});
    write_input(&nested, "pnpm-lock.yaml", lock.to_string());
    check_workspace(&nested, 0, "untracked directory alias");

    write_input(&nested, "apps/31/package.json", "{invalid");
    let out = check_workspace(&nested, 2, "modified tracked manifest");
    assert!(report(&out).contains("apps/31/package.json"));
}

#[cfg(unix)]
#[test]
fn workspace_validation_reports_unreadable_members_in_large_workspaces() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(root, "package.json", "{}");
    write_input(root, "pnpm-workspace.yaml", "packages: ['apps/*']");
    write_input(
        root,
        "pnpm-lock.yaml",
        "lockfileVersion: '9.0'\nimporters: {.: {}}\n",
    );
    for i in 0..32 {
        write_input(root, &format!("apps/{i:02}/package.json"), "{}");
    }
    let member = root.join("apps/00");
    let original = fs::metadata(&member).unwrap().permissions();
    fs::set_permissions(&member, fs::Permissions::from_mode(0o000)).unwrap();
    // Privileged processes can read mode-000 directories.
    let denied = fs::read_dir(&member).is_err();
    let out = Command::new(CLI)
        .current_dir(root)
        .args(["validate", "--workspace"])
        .output();
    fs::set_permissions(&member, original).unwrap();
    let out = out.unwrap();
    if denied {
        assert_eq!(out.status.code(), Some(2), "{}", report(&out));
        assert!(report(&out).contains("apps/00"), "{}", report(&out));
    } else {
        // A privileged process reads all the manifests and detects the
        // missing importers in the fixture lockfile instead.
        assert_eq!(out.status.code(), Some(1), "{}", report(&out));
        assert!(
            report(&out).contains("missing importer"),
            "{}",
            report(&out)
        );
    }
}

#[cfg(unix)]
#[test]
fn packed_workspace_commands_reject_unreadable_tracked_manifest_files() {
    use std::os::unix::fs::PermissionsExt;
    let repo = Repo::new();
    let root = repo.0.path();
    let mut lock = graph(&fs::read(root.join("pnpm-lock.yaml")).unwrap());
    for index in 0..32 {
        let id = format!("apps/{index:02}");
        repo.write(&format!("{id}/package.json"), "{}");
        lock["importers"][id] = json!({});
    }
    let manifest = "apps/00/package.json";
    age_file_before_staging(&root.join(manifest));
    repo.write("pnpm-lock.yaml", &lock.to_string());
    repo.commit("workspace members");
    repo.git(&["gc", "--quiet"]);
    let oid = repo.git(&["rev-parse", "HEAD:apps/00/package.json"]);
    assert_eq!(oid, repo.git(&["rev-parse", ":apps/00/package.json"]));
    assert_eq!(oid, repo.git(&["hash-object", "--no-filters", manifest]));

    let file = root.join(manifest);
    let original = fs::metadata(&file).unwrap().permissions();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
    assert!(fs::metadata(&file).unwrap().is_file());
    let unreadable = fs::read(&file).is_err();
    let results = [["validate", "--workspace"], ["converge", "HEAD"]]
        .map(|args| (args, repo.cmd(CLI, &args)));
    fs::set_permissions(&file, original).unwrap();
    for (args, result) in results {
        if unreadable {
            assert_eq!(
                result.status.code(),
                Some(2),
                "{args:?}: {}",
                report(&result)
            );
            assert!(
                report(&result).contains(manifest),
                "{args:?}: {}",
                report(&result)
            );
        } else {
            // A privileged process may still be able to open mode-000 files.
            assert!(result.status.success(), "{args:?}: {}", report(&result));
        }
    }
}

#[test]
fn validate_checks_recorded_range_links_for_the_releases_that_verify_them() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("lib")).unwrap();
    for (version, enabled, spec, target_version, code) in [
        ("12.18.0", true, "^1", "2.0.0", 0),
        ("12.19.0", true, "^1", "2.0.0", 1),
        ("12.19.0", true, "^1", "1.1.0", 0),
        ("12.19.0", true, "npm:lib@^1", "2.0.0", 1),
        ("12.19.0", true, "npm:^1", "1.1.0", 0),
        ("11.28.12", true, "npm:^1", "2.0.0", 1),
        ("12.19.0", false, "^1", "2.0.0", 0),
        ("12.19.0", true, "link:lib", "2.0.0", 0),
        ("11.27.1", true, "^1", "2.0.0", 0),
        ("11.28.0", true, "^1", "2.0.0", 1),
    ] {
        write_input(
            root,
            "lib/package.json",
            json!({"name":"lib","version":target_version}),
        );
        write_input(
            root,
            "package.json",
            json!({"packageManager":format!("pnpm@{version}"),"dependencies":{"lib":spec}}),
        );
        for members in ["lib", ""] {
            write_input(
                root,
                "pnpm-workspace.yaml",
                format!(
                    "packages: [{members}]\npmOnFail: ignore\nlinkWorkspacePackages: {enabled}\n"
                ),
            );
            let mut lock = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"lib":{"specifier":spec,"version":"link:lib"}}}}});
            if !members.is_empty() {
                lock["importers"][members] = json!({});
            }
            write_input(root, "pnpm-lock.yaml", &lock);
            check_workspace(root, code, (version, spec, members));
        }
    }
}
