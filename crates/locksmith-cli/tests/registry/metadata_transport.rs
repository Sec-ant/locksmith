use super::*;

#[test]
fn a_missing_package_is_requested_once_for_multiple_selectors() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let registry = Registry::serve(BTreeMap::new());
    let config = json!({"registry":registry.base});
    write(
        root,
        "ctx",
        &json!({"target":"ours", "manifests":{".":{"dependencies":{"missing":"1","alias":"npm:missing@2"}}},
        "configuration":config,"configurations":[config,config,config],"patches":{}}),
    );
    write(
        root,
        "lock",
        &json!({"lockfileVersion":"9.0","importers":{".":{}}}),
    );
    let out = run(
        root,
        CLI,
        &[
            "merge",
            "lock",
            "lock",
            "lock",
            "--context",
            "ctx",
            "--allow-network",
        ],
    );
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("404"));
    let paths: Vec<_> = registry.finish().into_iter().map(|r| r.path).collect();
    assert_eq!(paths, ["/missing"]);
}

#[test]
fn merge_retries_a_throttled_prefetch_after_the_batch() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let mut throttled = false;
    let registry = Registry::serve_with_throttle(
        BTreeMap::from([
            ("one", json!({"name":"one", "versions":{"1.0.0":{}}})),
            ("two", json!({"name":"two", "versions":{"1.0.0":{}}})),
        ]),
        move |name| name == "two" && !std::mem::replace(&mut throttled, true),
    );
    let config = json!({"registry": registry.base});
    write(
        root,
        "ctx",
        &json!({"target":"ours", "manifests":{".":{"dependencies":{"one":"1.0.0","two":"1.0.0"}}},
            "configuration":config,"configurations":[config,config,config],"patches":{}}),
    );
    write(
        root,
        "lock",
        &json!({"lockfileVersion": "9.0", "importers": {".": {}}}),
    );
    let result = run(
        root,
        CLI,
        &[
            "merge",
            "lock",
            "lock",
            "lock",
            "--context",
            "ctx",
            "--allow-network",
            "--verbose",
        ],
    );
    let paths: Vec<_> = registry.finish().into_iter().map(|r| r.path).collect();
    assert!(
        paths == ["/one", "/two", "/two"] || paths == ["/two", "/one", "/two"],
        "{paths:?}"
    );
    assert!(
        String::from_utf8_lossy(&result.stderr)
            .contains("prefetching registry metadata for 2 packages")
    );
    let graph = output(result);
    assert_eq!(
        graph["importers"]["."]["dependencies"]["one"]["version"],
        "1.0.0"
    );
    assert_eq!(
        graph["importers"]["."]["dependencies"]["two"]["version"],
        "1.0.0"
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn registry_prefetch_reports_progress_on_a_terminal() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let registry = Registry::serve(BTreeMap::from([
        ("one", json!({"name":"one", "versions":{"1.0.0":{}}})),
        ("two", json!({"name":"two", "versions":{"1.0.0":{}}})),
    ]));
    let config = json!({"registry": registry.base});
    write(
        root,
        "ctx",
        &json!({"target":"ours", "manifests":{".":{"dependencies":{"one":"1.0.0","two":"1.0.0"}}},
            "configuration":config,"configurations":[config,config,config],"patches":{}}),
    );
    write(
        root,
        "lock",
        &json!({"lockfileVersion":"9.0", "importers":{".":{}}}),
    );
    let mut command = command(root, "script");
    command.env("TERM", "xterm");
    if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
        command.env("LLVM_PROFILE_FILE", profile);
    }
    #[cfg(target_os = "linux")]
    command.args([
        "-q",
        "-e",
        "-c",
        &format!(
            "'{}' merge lock lock lock --context ctx --allow-network",
            CLI.replace('\'', "'\\''")
        ),
        "/dev/null",
    ]);
    #[cfg(target_os = "macos")]
    command.args([
        "-q",
        "/dev/null",
        CLI,
        "merge",
        "lock",
        "lock",
        "lock",
        "--context",
        "ctx",
        "--allow-network",
    ]);
    let result = command.stdin(std::process::Stdio::null()).output().unwrap();
    let terminal = String::from_utf8_lossy(&result.stdout);
    let paths: std::collections::BTreeSet<_> =
        registry.finish().into_iter().map(|r| r.path).collect();
    assert_eq!(paths, ["/one".to_owned(), "/two".to_owned()].into());
    assert!(result.status.success(), "{terminal}");
    assert!(
        terminal.contains("Fetching registry metadata (2/2)"),
        "{terminal}"
    );
}

#[test]
fn git_driver_resolves_a_missing_release_and_keeps_git_stages_on_registry_failure() {
    let registry = Registry::serve(BTreeMap::from([(
        "left",
        json!({"name":"left","versions":{"2.0.0":{}}}),
    )]));
    for (release, clean) in [("2.0.0", true), ("3.0.0", false)] {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let git = |args: &[&str]| {
            let p = run(root, "git", args);
            assert!(p.status.success(), "{}", String::from_utf8_lossy(&p.stderr));
            p.stdout
        };
        let lock = |left: &str, right: &str| json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"left":{"specifier":"^1","version":left},"right":{"specifier":"^1","version":right}}}},"packages":{format!("left@{left}"):{"resolution":{"integrity":INTEGRITY}},format!("right@{right}"):{"resolution":{"integrity":INTEGRITY}}},"snapshots":{format!("left@{left}"): {},format!("right@{right}"): {}}});
        git(&["init", "-qb", "main"]);
        git(&["config", "user.name", "test"]);
        git(&["config", "user.email", "test@example.org"]);
        let setup = run(
            root,
            CLI,
            &[
                "driver",
                "setup",
                "--apply",
                "--allow-network",
                "--bin",
                CLI,
            ],
        );
        assert!(
            setup.status.success(),
            "{}",
            String::from_utf8_lossy(&setup.stderr)
        );
        fs::write(
            root.join(".gitattributes"),
            "/pnpm-lock.yaml merge=locksmith\n",
        )
        .unwrap();
        fs::write(
            root.join(".npmrc"),
            format!("registry={}/repo/\n", registry.base),
        )
        .unwrap();
        write(
            root,
            "package.json",
            &json!({"dependencies":{"left":"^1","right":"^1"}}),
        );
        write(root, "pnpm-lock.yaml", &lock("1.0.0", "1.0.0"));
        git(&["add", "."]);
        git(&["commit", "-qm", "base"]);
        git(&["branch", "topic"]);
        write(
            root,
            "package.json",
            &json!({"dependencies":{"left":release,"right":"^1"}}),
        );
        write(root, "pnpm-lock.yaml", &lock("1.1.0", "1.0.0"));
        git(&["commit", "-qam", "main"]);
        git(&["checkout", "-q", "topic"]);
        write(root, "pnpm-lock.yaml", &lock("1.0.0", "1.1.0"));
        git(&["commit", "-qam", "topic"]);
        git(&["checkout", "-q", "main"]);
        let result = run(root, "git", &["merge", "--no-edit", "topic"]);
        assert_eq!(
            result.status.success(),
            clean,
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let content = fs::read_to_string(root.join("pnpm-lock.yaml")).unwrap();
        if clean {
            let graph: Value = serde_saphyr::from_str(&content).unwrap();
            assert_eq!(
                graph["importers"]["."]["dependencies"]["left"]["version"],
                release
            );
            assert!(git(&["ls-files", "-u"]).is_empty());
        } else {
            assert!(content.contains("<<<<<<<"));
            assert_eq!(
                String::from_utf8(git(&["ls-files", "-u", "pnpm-lock.yaml"]))
                    .unwrap()
                    .lines()
                    .count(),
                3
            );
        }
    }
    let requests = registry.finish();
    assert_eq!(requests.len(), 2);
    assert!(requests.iter().all(|r| r.path == "/repo/left"));
}
