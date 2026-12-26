use super::*;

#[test]
fn explanations_preserve_the_yaml_check_and_write_contracts() {
    let repo = Repo::new();
    let clean = repo.cmd(CLI, &["converge", "HEAD", "--explain", "--check"]);
    assert!(clean.status.success() && clean.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&clean.stderr).contains("Required"));
    repo.side("ours");
    pin_right(&repo, "1.5.0");
    let args = ["converge", "HEAD"];
    let expected = repo.cmd(CLI, &args);
    let text = repo.cmd(
        CLI,
        &["converge", "HEAD", "--explain", "--report", "plan.json"],
    );
    assert!(text.status.success(), "{}", report(&text));
    assert_eq!(text.stdout, expected.stdout);
    let summary = String::from_utf8(text.stderr).unwrap();
    assert!(
        summary.contains("right") && summary.contains("Restored"),
        "{summary}"
    );
    let path = repo.0.path().join("plan.json");
    let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["schemaVersion"], 1);
    assert_eq!(saved["strategy"], "installed");
    assert_eq!(saved["installed"]["packagesAdded"], 2);
    assert_eq!(saved["converged"]["packagesAdded"], 1);
    let check = repo.cmd(
        CLI,
        &["converge", "HEAD", "--check", "--report", "plan.json"],
    );
    assert_eq!(check.status.code(), Some(1));
    assert!(check.stdout.is_empty());
    let plan = repo.cmd(CLI, &["converge", "HEAD", "--json"]);
    assert!(plan.status.success(), "{}", report(&plan));
    let both: Value = serde_json::from_slice(&plan.stdout).unwrap();
    assert_eq!(both["report"], saved);
    assert_eq!(both["yaml"].as_str().unwrap().as_bytes(), expected.stdout);
    let update = repo.cmd(
        CLI,
        &[
            "converge",
            "HEAD",
            "--keep-installed",
            "apps/web:right",
            "--strategy",
            "stable",
            "--write",
            "--report",
            "plan.json",
        ],
    );
    assert!(update.status.success(), "{}", report(&update));
    let lock = graph(&fs::read(repo.0.path().join("pnpm-lock.yaml")).unwrap());
    assert_eq!(
        lock["importers"]["apps/web"]["devDependencies"]["right"]["version"],
        "1.5.0"
    );
    let pinned: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(pinned["strategy"], "stable");
    assert_eq!(pinned["converged"]["packagesAdded"], 2);
}

#[test]
fn reports_cannot_overwrite_the_input_or_another_output() {
    let repo = Repo::new();
    let original = fs::read(repo.0.path().join("pnpm-lock.yaml")).unwrap();
    for invalid in [
        &["--report", "./pnpm-lock.yaml"][..],
        &["--output", "out.yaml", "--report", "apps/../out.yaml"],
        &["--keep-installed", "host"],
        &["--json", "--write"],
    ] {
        let out = repo.cmd(CLI, &[&["converge", "HEAD"][..], invalid].concat());
        assert_eq!(out.status.code(), Some(2), "{}", report(&out));
    }
    assert_eq!(
        fs::read(repo.0.path().join("pnpm-lock.yaml")).unwrap(),
        original
    );
    assert!(!repo.0.path().join("out.yaml").exists());
}

#[test]
fn an_unsatisfied_update_produces_a_diagnostic_without_writing_a_lock() {
    let repo = Repo::new();
    let original = fs::read(repo.0.path().join("pnpm-lock.yaml")).unwrap();
    let out = repo.cmd(
        CLI,
        &[
            "converge",
            "HEAD",
            "--keep-installed",
            "apps/web:absent",
            "--write",
            "--report",
            "reason.json",
        ],
    );
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    assert_eq!(
        fs::read(repo.0.path().join("pnpm-lock.yaml")).unwrap(),
        original
    );
    let failure: Value =
        serde_json::from_slice(&fs::read(repo.0.path().join("reason.json")).unwrap()).unwrap();
    assert_eq!(failure["error"]["kind"], "unresolved");
    assert_eq!(failure["error"]["code"], "MANIFEST_MISMATCH");
}

#[test]
fn a_required_upgrade_can_offer_a_choice_even_when_the_installed_diff_is_empty() {
    let repo = Repo::new();
    let wrapper = "forwarding-wrapper-".repeat(6);
    let install = |selected: &str| {
        let mut graph = json!({"lockfileVersion":"9.0",
            "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "importers":{".":{}},"packages":{},"snapshots":{}});
        for (id, pin) in [
            ("apps/web", selected),
            ("apps/b", "1.0.0"),
            ("apps/c", "1.1.0"),
        ] {
            let spec = if id == "apps/web" && pin != "0.9.0" {
                "^1.0.0"
            } else {
                pin
            };
            repo.write(
                &format!("{id}/package.json"),
                &json!({"dependencies":{"host":spec,(wrapper.clone()):"1.0.0"}}).to_string(),
            );
            let context = format!("1.0.0(host@{pin})");
            graph["importers"][id] = json!({"dependencies":{"host":{"specifier":spec,"version":pin},(wrapper.clone()):{"specifier":"1.0.0","version":context}}});
            for package in [
                format!("host@{pin}"),
                format!("{wrapper}@1.0.0"),
                "plugin@1.0.0".into(),
            ] {
                graph["packages"][&package] =
                    json!({"resolution":{"integrity":format!("sha512-{package}")}});
            }
            graph["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"host":"*"});
            graph["snapshots"][format!("host@{pin}")] = json!({});
            graph["snapshots"][format!("{wrapper}@{context}")] =
                json!({"dependencies":{"plugin":context},"transitivePeerDependencies":["host"]});
            graph["snapshots"][format!("plugin@{context}")] = json!({"dependencies":{"host":pin}});
        }
        repo.write("pnpm-lock.yaml", &graph.to_string());
    };
    install("0.9.0");
    repo.commit("before host upgrade");
    install("1.0.0");
    let original = repo.cmd(CLI, &["converge", "HEAD", "--canonical", "--write"]);
    assert!(original.status.success(), "{}", report(&original));
    let explain = repo.cmd(
        CLI,
        &["converge", "HEAD", "--diff", "--canonical", "--explain"],
    );
    assert!(
        explain.status.success() && explain.stdout.is_empty(),
        "{}",
        report(&explain)
    );
    let reasons = String::from_utf8(explain.stderr).unwrap();
    assert!(
        reasons.contains("Required") && reasons.contains("Choice") && reasons.contains("1.1.0"),
        "{reasons}"
    );
    let stable = || {
        let output = repo.cmd(
            CLI,
            &[
                "converge",
                "HEAD",
                "--strategy",
                "stable",
                "--canonical",
                "--no-orphans",
            ],
        );
        assert!(output.status.success(), "{}", report(&output));
        output.stdout
    };
    let first = stable();
    install("1.1.0");
    let second = stable();
    assert_eq!(first, second);
    let selected = graph(&first);
    assert_eq!(
        selected["importers"]["apps/web"]["dependencies"]["host"]["version"],
        "1.1.0"
    );
    assert_eq!(
        selected["importers"]["apps/b"]["dependencies"]["host"]["version"],
        "1.0.0"
    );
}

#[test]
fn a_missing_platform_witness_names_the_requested_optional_dependency() {
    let repo = Repo::new();
    repo.write(
        "pnpm-workspace.yaml",
        r#"{"packages":[],"pmOnFail":"ignore","supportedArchitectures":{"resolve":["linux-x64"]}}"#,
    );
    repo.write("package.json", r#"{"packageManager":"pnpm@12.30.1"}"#);
    repo.write("pnpm-lock.yaml",r#"{"lockfileVersion":"9.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false,"resolvePlatforms":["linux-x64"]},"importers":{".":{}}}"#);
    repo.commit("linux only");
    repo.write(
        "package.json",
        r#"{"packageManager":"pnpm@12.30.1","optionalDependencies":{"tool":"1.0.0"}}"#,
    );
    let err = repo.cmd(CLI, &["converge", "HEAD", "--report", "resolution.json"]);
    assert_eq!(err.status.code(), Some(1), "{}", report(&err));
    assert!(err.stdout.is_empty());
    let f: Value =
        serde_json::from_slice(&fs::read(repo.0.path().join("resolution.json")).unwrap()).unwrap();
    assert_eq!(f["error"]["code"], "RESOLUTION_REQUIRED");
    assert_eq!(
        f["error"]["path"],
        json!(["importers", ".", "optionalDependencies", "tool"])
    );
    assert_eq!(f["error"]["request"]["name"], "tool");
    let failed_report = repo.cmd(
        CLI,
        &["converge", "HEAD", "--report", "missing/report.json"],
    );
    assert_eq!(
        failed_report.status.code(),
        Some(1),
        "{}",
        report(&failed_report)
    );
    assert!(failed_report.stdout.is_empty());
    let diagnostics = String::from_utf8(failed_report.stderr).unwrap();
    assert!(
        diagnostics.contains("missing/report.json")
            && diagnostics.contains("optionalDependencies")
            && diagnostics.contains("tool"),
        "{diagnostics}"
    );
}

#[test]
fn a_shared_release_with_conflicting_integrity_stops_before_writing() {
    let r = Repo::new();
    let set = |v: &str, integrity: &str| {
        r.write(
            "apps/web/package.json",
            &json!({"dependencies":{"left":"1.0.0","right":v}}).to_string(),
        );
        let mut lock = graph(&fs::read(r.0.path().join("pnpm-lock.yaml")).unwrap());
        lock["importers"]["apps/web"] = json!({"dependencies":{
            "left":{"specifier":"1.0.0","version":"1.0.0"},
            "right":{"specifier":v,"version":v}
        }});
        lock["packages"] = json!({
            "left@1.0.0":{"resolution":{"integrity":"sha512-left"}},
            format!("right@{v}"):{"resolution":{"integrity":"sha512-right"}},
            "shared@1.0.0":{"resolution":{"integrity":integrity}}
        });
        lock["snapshots"] = json!({"left@1.0.0":{"dependencies":{"shared":"1.0.0"}},
            format!("right@{v}"):{"dependencies":{"shared":"1.0.0"}},"shared@1.0.0":{}});
        r.write("pnpm-lock.yaml", &lock.to_string());
    };
    set("1.0.0", "sha512-first");
    r.commit("shared child");
    set("2.0.0", "sha512-second");
    let err = r.cmd(
        CLI,
        &[
            "converge",
            "HEAD",
            "--report",
            "failure.json",
            "-o",
            "out.yaml",
        ],
    );
    assert_eq!(err.status.code(), Some(1), "{}", report(&err));
    assert!(!r.0.path().join("out.yaml").exists());
    let failure: Value =
        serde_json::from_slice(&fs::read(r.0.path().join("failure.json")).unwrap()).unwrap();
    assert_eq!(failure["error"]["code"], "CONFLICTS");
    assert_eq!(
        failure["error"]["path"],
        json!(["packages", "shared@1.0.0"])
    );
}

#[test]
fn a_large_install_has_a_bounded_summary_and_a_complete_report() {
    let r = Repo::new();
    let prefix = "package-with-a-long-name-".repeat(4);
    let install = |version: &str| {
        let mut deps = json!({});
        let mut doc = graph(&fs::read(r.0.path().join("pnpm-lock.yaml")).unwrap());
        doc["importers"]["apps/web"] = json!({});
        doc["packages"] = json!({});
        doc["snapshots"] = json!({});
        for i in 0..14 {
            let parent = format!("suite-{i:02}");
            let mut children = json!({});
            for j in 0..8 {
                let child = format!("{prefix}{i}-{j}");
                children[&child] = version.into();
                doc["packages"][format!("{child}@{version}")] =
                    json!({"resolution":{"integrity":"sha512-leaf"}});
                doc["snapshots"][format!("{child}@{version}")] = json!({});
            }
            doc["packages"][format!("{parent}@{version}")] =
                json!({"resolution":{"integrity":"sha512-suite"}});
            doc["snapshots"][format!("{parent}@{version}")] = json!({"dependencies":children});
            deps[&parent] = version.into();
            doc["importers"]["apps/web"]["dependencies"][&parent] =
                json!({"specifier":version,"version":version});
        }
        r.write(
            "apps/web/package.json",
            &json!({"dependencies":deps}).to_string(),
        );
        r.write("pnpm-lock.yaml", &doc.to_string());
    };
    install("1.0.0");
    r.commit("initial dependency tree");
    install("2.0.0");
    let out = r.cmd(
        CLI,
        &["converge", "HEAD", "--explain", "--report", "all.json"],
    );
    assert!(out.status.success(), "{}", report(&out));
    let summary = String::from_utf8(out.stderr).unwrap();
    let raw = fs::read_to_string(r.0.path().join("all.json")).unwrap();
    let full: Value = serde_json::from_str(&raw).unwrap();
    assert!(full["groups"].as_array().unwrap().len() >= 14);
    assert!(summary.contains("--report") && summary.len() < raw.len());
}

#[test]
fn diagnostics_do_not_copy_urls_into_report_files() {
    let r = Repo::new();
    let out = r.cmd(
        CLI,
        &[
            "converge",
            "HEAD",
            "--keep-installed",
            "https://user:private@registry.invalid/path:lib",
            "--report",
            "failure.json",
        ],
    );
    assert!(!out.status.success());
    let raw = fs::read_to_string(r.0.path().join("failure.json")).unwrap();
    assert!(!raw.contains("private"));
    let err = r.cmd(
        CLI,
        &["converge", "missing-ref", "--report", "failure.json"],
    );
    assert!(!err.status.success());
    let failure: Value =
        serde_json::from_slice(&fs::read(r.0.path().join("failure.json")).unwrap()).unwrap();
    assert_eq!(failure["error"]["code"], "CLI_FAILED");
}

#[test]
fn unresolved_peer_evidence_reports_the_importer_and_the_competing_provider() {
    let r = Repo::new();
    let fixture = |host: &str, suite: &str| {
        let consumer = format!("{suite}(host@{host})");
        let supplied = format!("1.0.0(host@{host})");
        let reader = "1.0.0(adapter@1.0.0(host@1.0.0))";
        r.write(
            "apps/web/package.json",
            &json!({"dependencies":{"suite":"^1","adapter":"1","host":host}}).to_string(),
        );
        let mut doc = json!({"lockfileVersion":"9.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "importers":{".":{},"apps/web":{"dependencies":{
                "host":{"specifier":host,"version":host},"adapter":{"specifier":"1","version":supplied},
                "suite":{"specifier":"^1","version":consumer}}}},
            "packages":{"host@1.0.0":{"resolution":{"integrity":"sha512-host1"}},
                "adapter@1.0.0":{"resolution":{"integrity":"sha512-adapter"},"peerDependencies":{"host":"*"}},
                "reader@1.0.0":{"resolution":{"integrity":"sha512-reader"},"peerDependencies":{"adapter":"1"}},
                format!("suite@{suite}"):{"resolution":{"integrity":"sha512-suite"},"peerDependencies":{"host":"*"}}},
            "snapshots":{"host@1.0.0":{},"adapter@1.0.0(host@1.0.0)":{"dependencies":{"host":"1.0.0"}},
                format!("reader@{reader}"):{"dependencies":{"adapter":"1.0.0(host@1.0.0)"}},
                format!("suite@{consumer}"):{"dependencies":{"adapter":supplied,"reader":reader,"host":host}}}});
        if host != "1.0.0" {
            doc["packages"][format!("host@{host}")] =
                json!({"resolution":{"integrity":"sha512-host2"}});
            doc["snapshots"][format!("host@{host}")] = json!({});
            doc["snapshots"][format!("adapter@{supplied}")] = json!({"dependencies":{"host":host}});
        }
        r.write("pnpm-lock.yaml", &doc.to_string());
    };
    fixture("1.0.0", "1.0.0");
    r.commit("reader matches adapter");
    fixture("2.0.0", "1.1.0");
    let out = r.cmd(
        CLI,
        &["converge", "HEAD", "--report", "failure.json", "--explain"],
    );
    assert_eq!(out.status.code(), Some(1), "{}", report(&out));
    let failure: Value =
        serde_json::from_slice(&fs::read(r.0.path().join("failure.json")).unwrap()).unwrap();
    assert_eq!(
        failure["error"]["path"],
        json!(["importers", "apps/web", "dependencies", "suite"])
    );
    assert!(
        failure["error"]["reason"]
            .as_str()
            .unwrap()
            .contains("host")
    );
}

#[test]
fn a_report_can_accompany_a_distinct_yaml_output() {
    let r = Repo::new();
    r.side("ours");
    let expected = r.cmd(CLI, &["converge", "HEAD"]);
    r.write("selected.yaml", "previous output");
    r.write("plan.json", "previous report");
    let out = r.cmd(
        CLI,
        &[
            "converge",
            "HEAD",
            "-o",
            "selected.yaml",
            "--report",
            "plan.json",
        ],
    );
    assert!(out.status.success(), "{}", report(&out));
    assert!(out.stdout.is_empty());
    assert_eq!(
        fs::read(r.0.path().join("selected.yaml")).unwrap(),
        expected.stdout
    );
    assert!(
        serde_json::from_slice::<Value>(&fs::read(r.0.path().join("plan.json")).unwrap()).unwrap()
            ["groups"]
            .is_array()
    );
}

#[cfg(unix)]
#[test]
fn report_aliases_do_not_replace_the_worktree_lock_or_the_selected_output() {
    use std::os::unix::fs::symlink;
    let r = Repo::new();
    let dir = r.0.path();
    let lock = dir.join("pnpm-lock.yaml");
    let bytes = fs::read(&lock).unwrap();
    symlink("/", dir.join("directory")).unwrap();
    let invalid = r.cmd(
        CLI,
        &["converge", "HEAD", "--check", "--report", "directory"],
    );
    assert_eq!(invalid.status.code(), Some(2));
    assert!(invalid.stdout.is_empty());
    fs::rename(&lock, dir.join("réel.yaml")).unwrap();
    symlink("réel.yaml", &lock).unwrap();
    for alias in ["réel.yaml", "re\u{301}el.yaml"] {
        if dir.join(alias).exists() {
            let output = r.cmd(CLI, &["converge", "HEAD", "--report", alias]);
            assert_eq!(output.status.code(), Some(2));
            assert_eq!(fs::read(&lock).unwrap(), bytes);
        }
    }
}

#[test]
fn paired_outputs_use_the_filesystems_own_case_and_normalization_rules() {
    let r = Repo::new();
    let dir = r.0.path();
    let expected = r.cmd(CLI, &["converge", "HEAD"]).stdout;
    for (yaml, report_name) in [
        ("RESULT", "result"),
        ("ü.json", "Ü.json"),
        ("ré.json", "re\u{301}.json"),
    ] {
        // Probe this specific volume; the host OS does not determine its rules.
        r.write(yaml, "probe");
        let alias = dir.join(report_name).exists();
        fs::remove_file(dir.join(yaml)).unwrap();
        let output = r.cmd(
            CLI,
            &["converge", "HEAD", "-o", yaml, "--report", report_name],
        );
        if alias {
            assert_eq!(output.status.code(), Some(2));
            assert!(!dir.join(yaml).exists());
            assert!(!dir.join(report_name).exists());
        } else {
            assert!(output.status.success(), "{}", report(&output));
            assert_eq!(fs::read(dir.join(yaml)).unwrap(), expected);
            let separate: Value =
                serde_json::from_slice(&fs::read(dir.join(report_name)).unwrap()).unwrap();
            assert_eq!(separate["schemaVersion"], 1);
        }
    }
}

#[test]
fn distinct_directories_allow_the_same_basename_and_leave_no_staging_files() {
    let r = Repo::new();
    let dir = r.0.path();
    fs::create_dir(dir.join("out")).unwrap();
    fs::create_dir(dir.join("reports")).unwrap();
    let out = r.cmd(
        CLI,
        &[
            "converge",
            "HEAD",
            "-o",
            "out/pnpm-lock.yaml",
            "--report",
            "reports/pnpm-lock.yaml",
        ],
    );
    assert!(out.status.success(), "{}", report(&out));
    let expected = r.cmd(CLI, &["converge", "HEAD"]).stdout;
    assert_eq!(fs::read(dir.join("out/pnpm-lock.yaml")).unwrap(), expected);
    for name in ["out", "reports"] {
        assert_eq!(fs::read_dir(dir.join(name)).unwrap().count(), 1);
    }
    let collision = r.cmd(
        CLI,
        &["converge", "HEAD", "-o", "out/new", "--report", "out/./new"],
    );
    assert_eq!(collision.status.code(), Some(2));
    assert_eq!(fs::read_dir(dir.join("out")).unwrap().count(), 1);
}

#[cfg(windows)]
#[test]
fn published_report_and_yaml_are_not_temporary_files() {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_TEMPORARY: u32 = 0x100;
    let r = Repo::new();
    let out = r.cmd(
        CLI,
        &[
            "converge",
            "HEAD",
            "-o",
            "out.yaml",
            "--report",
            "report.json",
        ],
    );
    assert!(out.status.success(), "{}", report(&out));
    for file in ["out.yaml", "report.json"] {
        assert_eq!(
            fs::metadata(r.0.path().join(file))
                .unwrap()
                .file_attributes()
                & FILE_ATTRIBUTE_TEMPORARY,
            0
        );
    }
}
