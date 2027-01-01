use super::*;

fn commit_registry_fixture(root: &Path) {
    for args in [
        &["init", "-q"][..],
        &["add", "."],
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "Registry fixture",
        ],
    ] {
        assert!(run(root, "git", args).status.success());
    }
}

#[test]
fn revision_repair_uses_the_installed_runners_default_registry_sources() {
    let doc = json!({"name":"leaf","dist-tags":{"latest":"1.0.0"},
        "time":{"1.0.0":"2020-01-01T00:00:00Z"},"versions":{"1.0.0":{}}});
    let registry = Registry::serve(BTreeMap::from([("leaf", doc)]));
    let cases = [
        ("10.33.2", None, "npmrc"),
        ("10.33.2", Some("npm_config_registry"), "env"),
        ("10.33.2", Some("pnpm_config_registry"), "npmrc"),
        ("11.9.0", None, "npmrc"),
        ("11.10.0", None, "workspace"),
        ("12.29.0", Some("npm_config_registry"), "workspace"),
        ("12.29.0", Some("pnpm_config_registry"), "env"),
    ];
    for (runner, variable, _) in cases {
        let dir = tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            "package.json",
            &json!({"packageManager":format!("pnpm@{runner}"),"dependencies":{"leaf":"1.0.0"}}),
        );
        write(
            root,
            "pnpm-workspace.yaml",
            &json!({"packages":[],"registry":format!("{}/workspace/",registry.base),"minimumReleaseAge":0,"pmOnFail":"ignore"}),
        );
        fs::write(
            root.join(".npmrc"),
            format!("registry={}/npmrc/\n", registry.base),
        )
        .unwrap();
        write(
            root,
            "pnpm-lock.yaml",
            &json!({"lockfileVersion":"9.0","importers":{".":{}}}),
        );
        commit_registry_fixture(root);
        let mut cmd = command(root, CLI);
        if let Some(variable) = variable {
            cmd.env(variable, format!("{}/env/", registry.base));
        }
        let result = cmd.args(["repair", "--allow-network"]).output().unwrap();
        assert!(
            result.status.success(),
            "{runner}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let routes = registry
        .finish()
        .into_iter()
        .map(|request| request.path)
        .collect::<Vec<_>>();
    assert_eq!(
        routes,
        cases.map(|(_, _, wanted)| format!("/{wanted}/leaf"))
    );
}

#[test]
fn an_unversioned_project_requests_a_registry_decision_only_for_ambiguous_lookups() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let registry = Registry::serve(BTreeMap::from([(
        "leaf",
        json!({
            "name":"leaf","dist-tags":{"latest":"1.0.0"},"versions":{"1.0.0":{}}
        }),
    )]));
    let manifest = json!({"private":true,"dependencies":{"leaf":"1.0.0"}});
    let settings = json!({"packages":[],"registry":format!("{}/workspace/",registry.base),"minimumReleaseAge":0});
    write(root, "package.json", &manifest);
    write(root, "pnpm-workspace.yaml", &settings);
    fs::write(
        root.join(".npmrc"),
        format!("registry={}/project/\n", registry.base),
    )
    .unwrap();
    write(
        root,
        "pnpm-lock.yaml",
        &json!({"lockfileVersion":"9.0","importers":{".":{}}}),
    );
    commit_registry_fixture(root);
    let automatic = run(root, CLI, &["repair", "--allow-network"]);
    assert!(!automatic.status.success());
    assert!(automatic.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&automatic.stderr)
            .contains("pnpm version is required to choose the default registry")
    );
    write(
        root,
        "context.json",
        &json!({"configuration":settings,"manifests":{".":manifest}}),
    );
    let args = [
        "repair",
        "pnpm-lock.yaml",
        "--context",
        "context.json",
        "--allow-network",
    ];
    let explicit = run(root, CLI, &args);
    assert!(
        explicit.status.success(),
        "{}",
        String::from_utf8_lossy(&explicit.stderr)
    );
    for configuration in [
        settings,
        json!({"registries":{"default":format!("{}/workspace/", registry.base)},"minimumReleaseAge":0}),
    ] {
        write(
            root,
            "context.json",
            &json!({"configuration": configuration,"manifests":{".":manifest}}),
        );
        let environment = command(root, CLI)
            .args(args)
            .env(
                "pnpm_config_registry",
                format!("{}/environment/", registry.base),
            )
            .output()
            .unwrap();
        assert!(
            environment.status.success(),
            "{}",
            String::from_utf8_lossy(&environment.stderr)
        );
    }
    fs::write(root.join("pnpm-lock.yaml"), &explicit.stdout).unwrap();
    assert!(
        run(
            root,
            "git",
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-qam",
                "Complete lock"
            ]
        )
        .status
        .success()
    );
    let healthy = run(root, CLI, &["repair", "--allow-network"]);
    assert!(healthy.status.success());
    assert_eq!(healthy.stdout, explicit.stdout);
    let paths: Vec<_> = registry
        .finish()
        .into_iter()
        .map(|request| request.path)
        .collect();
    assert_eq!(
        paths,
        ["/workspace/leaf", "/environment/leaf", "/environment/leaf"]
    );
}

#[test]
fn unversioned_revision_repair_uses_the_inherited_default_registry() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let registry = Registry::serve(BTreeMap::from([(
        "leaf",
        json!({"name":"leaf",
        "dist-tags":{"latest":"1.0.0"},"versions":{"1.0.0":{}}}),
    )]));
    write(
        root,
        "package.json",
        &json!({"private":true,"dependencies":{"leaf":"1.0.0"}}),
    );
    write(
        root,
        "pnpm-workspace.yaml",
        &json!({"packages":[],"minimumReleaseAge":0}),
    );
    write(
        root,
        "pnpm-lock.yaml",
        &json!({"lockfileVersion":"9.0","importers":{".":{}}}),
    );
    commit_registry_fixture(root);
    let global = root.join("global");
    fs::create_dir_all(global.join("pnpm")).unwrap();
    for settings in [
        json!({"registry":format!("{}/scalar/",registry.base)}),
        json!({"registries":{"default":format!("{}/mapped/",registry.base)}}),
    ] {
        write(&global, "pnpm/config.yaml", &settings);
        let result = command(root, CLI)
            .env("XDG_CONFIG_HOME", &global)
            .args(["repair", "--allow-network"])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let routes: Vec<_> = registry
        .finish()
        .into_iter()
        .map(|request| request.path)
        .collect();
    assert_eq!(routes, ["/scalar/leaf", "/mapped/leaf"]);
}

#[test]
fn conflicting_global_and_workspace_registries_require_the_runner_version() {
    let registry = Registry::serve(BTreeMap::from([(
        "leaf",
        json!({"name":"leaf","dist-tags":{"latest":"1.0.0"},"versions":{"1.0.0":{}}}),
    )]));
    for runner in [None, Some("11.9.0"), Some("11.10.0")] {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let global = root.join("global");
        fs::create_dir_all(global.join("pnpm")).unwrap();
        write(
            &global,
            "pnpm/config.yaml",
            &json!({"registry":format!("{}/global/",registry.base)}),
        );
        let mut manifest = json!({"private":true,"dependencies":{"leaf":"1.0.0"}});
        if let Some(runner) = runner {
            manifest["packageManager"] = json!(format!("pnpm@{runner}"));
        }
        write(root, "package.json", &manifest);
        write(
            root,
            "pnpm-workspace.yaml",
            &json!({"packages":[],"registry":format!("{}/workspace/",registry.base),"minimumReleaseAge":0,"pmOnFail":"ignore"}),
        );
        write(
            root,
            "pnpm-lock.yaml",
            &json!({"lockfileVersion":"9.0","importers":{".":{}}}),
        );
        commit_registry_fixture(root);
        let result = command(root, CLI)
            .env("XDG_CONFIG_HOME", &global)
            .args(["repair", "--allow-network"])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert_eq!(
            result.status.success(),
            runner.is_some(),
            "{runner:?}: {stderr}"
        );
        if runner.is_none() {
            assert!(stderr.contains("pnpm version is required"), "{stderr}");
        }
    }
    let paths: Vec<_> = registry
        .finish()
        .into_iter()
        .map(|request| request.path)
        .collect();
    assert_eq!(paths, ["/global/leaf", "/workspace/leaf"]);
}

#[test]
fn equivalent_default_registry_urls_keep_the_unversioned_project_usable() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let registry = Registry::serve(BTreeMap::from([(
        "leaf",
        json!({"name":"leaf",
        "dist-tags":{"latest":"1.0.0"},"versions":{"1.0.0":{}}}),
    )]));
    write(
        root,
        "package.json",
        &json!({"private":true,"dependencies":{"leaf":"1.0.0"}}),
    );
    write(
        root,
        "pnpm-lock.yaml",
        &json!({"lockfileVersion":"9.0","importers":{".":{}}}),
    );
    let endpoint = registry.base.replace("127.0.0.1", "localhost");
    for (project, workspace, succeeds) in [
        (
            format!("{endpoint}/Case"),
            format!("{}/Case/", endpoint.to_ascii_uppercase()),
            true,
        ),
        (
            format!("{endpoint}/Case"),
            format!("{endpoint}/case"),
            false,
        ),
        (
            "http://127.0.0.1:80/Case".into(),
            "https://127.0.0.1:443/Case".into(),
            false,
        ),
    ] {
        fs::write(root.join(".npmrc"), format!("registry={project}\n")).unwrap();
        write(
            root,
            "pnpm-workspace.yaml",
            &json!({"packages":[],"registry":workspace,"minimumReleaseAge":0}),
        );
        commit_registry_fixture(root);
        let result = command(root, CLI)
            .env("NO_PROXY", "localhost,127.0.0.1")
            .args(["repair", "--allow-network"])
            .output()
            .unwrap();
        assert_eq!(
            result.status.success(),
            succeeds,
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        if !succeeds {
            assert!(result.stdout.is_empty());
            assert!(String::from_utf8_lossy(&result.stderr).contains("pnpm version is required"));
        }
    }
    let paths: Vec<_> = registry
        .finish()
        .into_iter()
        .map(|request| request.path)
        .collect();
    assert_eq!(paths, ["/Case/leaf"]);
}

#[test]
fn registry_selection_uses_scope_auth_release_age_and_a_single_metadata_request() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let doc = json!({"name":"@org/lib","dist-tags":{"latest":"1.2.0"},"time":{"1.0.0":"2020-01-01T00:00:00Z","1.1.0":"2020-01-02T00:00:00Z","1.2.0":"2099-01-01T00:00:00Z"},"versions":{"1.0.0":{},"1.1.0":{},"1.2.0":{}}});
    let registry = Registry::serve(BTreeMap::from([("@org/lib", doc)]));
    let address = registry.base.trim_start_matches("http:");
    fs::write(
        root.join("ci-auth.ini"),
        format!("{address}/private/:@org:_authToken=${{CI_REGISTRY_TOKEN}}\n{address}/:_authToken=other\n"),
    )
    .unwrap();
    let cfg = json!({"minimumReleaseAge":1440, "registries":{format!("{}/private/", registry.base):{"scopes":["@org"]}, format!("{}/public/",registry.base):{"scopes":["@"]}}});
    let ctx = json!({"target":"ours","manifests":{".":{"dependencies":{"a":"npm:@org/lib@^1","b":"npm:@org/lib@1.0.0"}}},"patches":{},"configurations":[cfg,cfg,cfg],"configuration":cfg});
    write(root, "ctx", &ctx);
    write(
        root,
        "lock",
        &json!({"lockfileVersion":"9.0","importers":{".":{}}}),
    );
    let mut args = vec!["merge", "lock", "lock", "lock", "--context", "ctx"];
    let offline = run(root, CLI, &args);
    assert_eq!(offline.status.code(), Some(1));
    assert!(offline.stdout.is_empty());
    args.push("--allow-network");
    let graph = output(
        command(root, CLI)
            .args(args)
            .env(
                "pnpm_config_registry",
                format!("{}/environment/", registry.base),
            )
            .env("PNPM_CONFIG_NPMRC_AUTH_FILE", "ci-auth.ini")
            .env("CI_REGISTRY_TOKEN", "scoped")
            .output()
            .unwrap(),
    );
    assert_eq!(
        graph["importers"]["."]["dependencies"]["a"]["version"],
        "@org/lib@1.1.0"
    );
    assert_eq!(
        graph["importers"]["."]["dependencies"]["b"]["version"],
        "@org/lib@1.0.0"
    );
    assert!(!root.join("node_modules").exists());
    let requests = registry.finish();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].path, "/private/@org/lib");
    assert_eq!(requests[0].auth.as_deref(), Some("Bearer scoped"));
}

#[test]
fn merge_resolves_partial_upper_bounds_with_boolean_deprecation_metadata() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let registry = Registry::serve(BTreeMap::from([(
        "widget",
        json!({"name":"widget","dist-tags":{"latest":"28.0.0"},
            "versions":{"27.2.0":{"deprecated":false},"28.0.0":{}}}),
    )]));
    let config = json!({"registry":registry.base});
    write(
        root,
        "ctx",
        &json!({"target":"ours","manifests":{".":{"dependencies":{"widget":"<=27"}}},
            "configuration":config,"configurations":[config,config,config],"patches":{}}),
    );
    write(
        root,
        "lock",
        &json!({"lockfileVersion":"9.0","importers":{".":{}}}),
    );
    let graph = output(run(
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
    ));
    assert_eq!(
        graph["importers"]["."]["dependencies"]["widget"]["version"],
        "27.2.0"
    );
    assert!(
        graph["packages"]["widget@27.2.0"]
            .get("deprecated")
            .is_none()
    );
    assert_eq!(registry.finish().len(), 1);
}

#[test]
fn registry_release_ranges_follow_the_active_runner_grammar() {
    // Native pnpm 10.34.9 and 11.28.12 resolve this npm-spaced range
    // to leaf@1.2.0 on a local registry; native pnpm 12.21.0 rejects it.
    let dir = tempdir().unwrap();
    let root = dir.path();
    let registry = Registry::serve(BTreeMap::from([(
        "leaf",
        json!({"name":"leaf","dist-tags":{"latest":"1.2.0"},
            "versions":{"0.9.0":{},"1.2.0":{}}}),
    )]));
    let config = json!({"registry":registry.base,"minimumReleaseAge":0,"pmOnFail":"ignore"});
    write(
        root,
        "lock",
        &json!({"lockfileVersion":"9.0","importers":{".":{}}}),
    );
    for runner in ["9.15.9", "10.34.9", "11.28.12", "12.21.0"] {
        write(
            root,
            "ctx",
            &json!({"target":"ours",
            "manifests":{".":{"packageManager":format!("pnpm@{runner}"),"dependencies":{"leaf":"> =1.0.0"}}},
            "configuration":config,"configurations":[config,config,config],"patches":{}}),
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
            ],
        );
        if runner.starts_with("12.") {
            assert_eq!(result.status.code(), Some(1));
            assert!(result.stdout.is_empty());
        } else {
            let graph = output(result);
            assert_eq!(
                graph["importers"]["."]["dependencies"]["leaf"],
                json!({"specifier":"> =1.0.0","version":"1.2.0"}),
                "{runner}"
            );
        }
    }
    let requests = registry.finish();
    assert_eq!(requests.len(), 4);
    assert!(requests.iter().all(|request| request.path == "/leaf"));
}

#[test]
fn existing_catalog_entries_follow_the_active_runners_npm_range_semantics() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        "lock",
        &json!({"lockfileVersion":"9.0","importers":{".":{}},
        "catalogs":{"default":{"pkg":{"specifier":"npm:1","version":"3.0.0"}}},
        "packages":{"1@3.0.0":{"resolution":{}},"pkg@1.2.0":{"resolution":{}}},
        "snapshots":{"1@3.0.0":{},"pkg@1.2.0":{}}}),
    );
    let config = json!({"catalog":{"pkg":"npm:1"},"pmOnFail":"ignore"});
    for (runner, version, pin) in [
        ("11.0.9", "3.0.0", "1@3.0.0"),
        ("12.21.0", "1.2.0", "1.2.0"),
    ] {
        write(
            root,
            "ctx",
            &json!({"target":"ours","manifests":{".":{"packageManager":format!("pnpm@{runner}"),"dependencies":{"pkg":"catalog:"}}},"configuration":config,"configurations":[config,config,config],"patches":{}}),
        );
        let graph = output(run(
            root,
            CLI,
            &["merge", "lock", "lock", "lock", "--context", "ctx"],
        ));
        assert_eq!(
            graph["catalogs"]["default"]["pkg"],
            json!({"specifier":"npm:1","version":version}),
            "{runner}"
        );
        assert_eq!(
            graph["importers"]["."]["dependencies"]["pkg"]["version"], pin,
            "{runner}"
        );
    }
}

#[test]
fn npm_ranges_select_the_package_named_by_the_runner_and_keep_the_written_specifier() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let registry = Registry::serve(BTreeMap::from([
        ("pkg", json!({"name":"pkg","versions":{"1.2.0":{}}})),
        ("1", json!({"name":"1","versions":{"3.0.0":{}}})),
    ]));
    let config = json!({"registry":registry.base,"minimumReleaseAge":0,"pmOnFail":"ignore"});
    write(
        root,
        "lock",
        &json!({"lockfileVersion":"9.0","importers":{".":{}}}),
    );
    for (runner, specifier, pin) in [
        ("12.0.0", "npm:^1", "1.2.0"),
        ("11.1.0", "npm:1", "1.2.0"),
        ("11.0.9", "npm:1", "1@3.0.0"),
        ("12.0.0", "catalog:", "1.2.0"),
    ] {
        let mut config = config.clone();
        if specifier == "catalog:" {
            config["catalog"] = json!({"pkg":"npm:^1"});
        }
        write(
            root,
            "ctx",
            &json!({"target":"ours",
            "manifests":{".":{"packageManager":format!("pnpm@{runner}"),"dependencies":{"pkg":specifier}}},
            "configuration":config,"configurations":[config,config,config],"patches":{}}),
        );
        let graph = output(run(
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
        ));
        assert_eq!(
            graph["importers"]["."]["dependencies"]["pkg"],
            json!({"specifier":specifier,"version":pin}),
            "{runner}"
        );
        write(root, "populated", &graph);
        let offline = output(run(
            root,
            CLI,
            &[
                "merge",
                "populated",
                "populated",
                "populated",
                "--context",
                "ctx",
            ],
        ));
        assert_eq!(offline, graph, "{runner}");
    }
    let paths: Vec<_> = registry.finish().into_iter().map(|r| r.path).collect();
    assert_eq!(paths, ["/pkg", "/pkg", "/1", "/pkg"]);
}

#[test]
fn a_published_alias_can_supply_its_parents_auto_installed_peer() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let registry = Registry::serve(BTreeMap::from([
        (
            "parent",
            json!({"name":"parent","versions":{"1.0.0":{
                "dependencies":{"alias":"npm:p@1.0.0"}, "peerDependencies":{"p":"^1.0.0"}
            }}}),
        ),
        (
            "p",
            json!({"name":"p","dist-tags":{"latest":"1.1.0"},"versions":{"1.0.0":{},"1.1.0":{}}}),
        ),
    ]));
    let config = json!({"registry":registry.base, "minimumReleaseAge":0,
        "trustPolicy":"no-downgrade", "trustPolicyExclude":["parent@1.0.0","p@1.0.0"]});
    let mut context = json!({"target":"ours","manifests":{".":{"dependencies":{"parent":"1.0.0"}}},
        "configuration":config,"configurations":[config,config,config],"patches":{}});
    write(root, "ctx", &context);
    write(
        root,
        "lock",
        &json!({"lockfileVersion":"9.0","importers":{".":{}}}),
    );
    let merge = || {
        run(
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
        )
    };
    let graph = output(merge());
    let pin = graph["importers"]["."]["dependencies"]["parent"]["version"]
        .as_str()
        .unwrap();
    let deps = &graph["snapshots"][format!("parent@{pin}")]["dependencies"];
    assert_eq!(deps["alias"], "p@1.0.0");
    assert_eq!(deps["p"], "1.0.0");
    assert!(graph["packages"].get("p@1.1.0").is_none());
    context["configuration"]["trustPolicyExclude"] = json!(["parent@1.0.0"]);
    write(root, "ctx", &context);
    let rejected = merge();
    assert!(!rejected.status.success());
    assert!(
        String::from_utf8_lossy(&rejected.stderr)
            .contains("p@1.0.0 requires publication trust evidence")
    );
    assert_eq!(registry.finish().len(), 4);
}

#[test]
fn lowest_direct_mode_separates_direct_and_transitive_attempts() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let registry = Registry::serve(BTreeMap::from([
        (
            "wrapper",
            json!({"name": "wrapper", "dist-tags": {"latest": "1.0.0"}, "versions": {"1.0.0": {"dependencies": {"dep": "^1"}}}}),
        ),
        (
            "dep",
            json!({"name": "dep", "dist-tags": {"latest": "1.2.0"}, "versions": {"1.0.0": {}, "1.2.0": {}}}),
        ),
    ]));
    let config = json!({"registry": registry.base, "minimumReleaseAge": 0, "resolutionMode": "lowest-direct"});
    write(
        root,
        "ctx",
        &json!({
            "target": "ours",
            "manifests": {".": {"dependencies": {"wrapper": "1.0.0", "dep": "^1"}}},
            "configuration": config,
            "configurations": [config, config, config],
            "patches": {}
        }),
    );
    write(
        root,
        "lock",
        &json!({"lockfileVersion": "9.0", "importers": {".": {}}}),
    );
    let graph = output(run(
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
    ));
    assert_eq!(
        graph["importers"]["."]["dependencies"]["dep"]["version"],
        "1.0.0"
    );
    assert_eq!(
        graph["snapshots"]["wrapper@1.0.0"]["dependencies"]["dep"],
        "1.2.0"
    );
    let _ = registry.finish();
}

fn resolve_with_release_age(
    root: &Path,
    registry: &Registry,
    runner: &str,
    selector: &str,
    tolerate: Option<bool>,
) -> Output {
    resolve_with_age_mode(root, registry, runner, selector, tolerate, "highest")
}

fn resolve_with_age_mode(
    root: &Path,
    registry: &Registry,
    runner: &str,
    selector: &str,
    tolerate: Option<bool>,
    mode: &str,
) -> Output {
    write(
        root,
        "lock",
        &json!({"lockfileVersion":"9.0","importers":{".":{}}}),
    );
    let mut cfg = json!({"registry":registry.base,"minimumReleaseAge":1440,
        "referenceTime":"2024-01-15T12:00:00Z","pmOnFail":"ignore","resolutionMode":mode});
    if let Some(flag) = tolerate {
        cfg["minimumReleaseAgeIgnoreMissingTime"] = flag.into();
    }
    write(
        root,
        "ctx",
        &json!({"target":"ours","manifests":{".":{
        "packageManager":format!("pnpm@{runner}"),"dependencies":{"tool":selector}}},
        "configuration":cfg,"configurations":[cfg,cfg,cfg]}),
    );
    run(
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
    )
}

#[test]
fn partial_publication_dates_apply_to_the_selected_release() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let registry = Registry::serve(BTreeMap::from([(
        "tool",
        json!({"name":"tool","dist-tags":{"latest":"1.2.0","preview":"1.2.0","next":"2.0.0-beta.1"},
            "versions":{"1.0.0":{},"1.1.0":{},"1.2.0":{},"1.2.1":{},"2.0.0-beta.1":{},"2.0.0":{}},
            "time":{"1.1.0":"2024-01-01T00:00:00Z","1.2.0":"2024-01-15T09:00:00Z",
                "1.2.1":"2024-01-03T00:00:00Z","2.0.0-beta.1":"2024-01-15T09:00:00Z",
                "2.0.0":"2024-01-03T00:00:00Z"}}),
    )]));
    for (runner, selector, tolerate, expected, warn) in [
        ("12.31.0", "^1", None, Some("1.1.0"), false),
        ("12.31.0", "^1", Some(false), Some("1.1.0"), false),
        ("12.31.0", "latest", None, Some("1.1.0"), false),
        ("12.31.0", "preview", None, Some("1.1.0"), false),
        ("12.31.0", "next", None, None, false),
        ("12.31.0", "*", None, Some("1.1.0"), false),
        ("12.31.0", "^2", None, Some("2.0.0"), false),
        ("12.31.0", "1.0.0", None, Some("1.0.0"), true),
        ("12.31.0", "1.0.0", Some(true), Some("1.0.0"), true),
        ("12.31.0", "1.0.0", Some(false), None, false),
        // Native 12.30.1 retries without the cutoff for this partial time map.
        // Locksmith applies 12.31's per-release policy on older runners too.
        ("12.30.1", "^1", None, Some("1.1.0"), false),
        ("12.30.1", "1.0.0", None, Some("1.0.0"), true),
        ("12.30.1", "^1", Some(false), Some("1.1.0"), false),
        ("12.30.1", "1.0.0", Some(false), None, false),
    ] {
        let result = resolve_with_release_age(root, &registry, runner, selector, tolerate);
        let stderr = String::from_utf8_lossy(&result.stderr);
        if let Some(expected) = expected {
            assert_eq!(stderr.contains("tool@1.0.0"), warn, "{stderr}");
            let graph = output(result);
            assert_eq!(
                graph["importers"]["."]["dependencies"]["tool"]["version"],
                expected
            );
        } else {
            let diagnostic = if selector == "next" {
                "no eligible registry version of tool satisfies next"
            } else {
                "missing publish time for tool@1.0.0"
            };
            assert!(
                !result.status.success() && stderr.contains(diagnostic),
                "{stderr}"
            );
            assert!(result.stdout.is_empty());
        }
    }
    registry.finish();
}

#[test]
fn wildcard_ignores_an_invalid_tag_before_reading_its_date() {
    let dir = tempdir().unwrap();
    for bad_time in [None, Some("not-a-date")] {
        let mut doc = json!({"name":"tool","dist-tags":{"latest":"not-a-version"},
            "versions":{"1.0.0":{},"not-a-version":{}},
            "time":{"1.0.0":"2024-01-01T00:00:00Z"}});
        if let Some(time) = bad_time {
            doc["time"]["not-a-version"] = time.into();
        }
        let registry = Registry::serve(BTreeMap::from([("tool", doc)]));
        for runner in ["12.30.1", "12.31.0"] {
            let result = resolve_with_release_age(dir.path(), &registry, runner, "*", Some(false));
            assert!(!String::from_utf8_lossy(&result.stderr).contains("not-a-version"));
            assert_eq!(
                output(result)["importers"]["."]["dependencies"]["tool"]["version"],
                "1.0.0"
            );
        }
        registry.finish();
    }
}

#[test]
fn explicit_tags_ignore_version_keys_spelled_like_the_tag() {
    let dir = tempdir().unwrap();
    let registry = Registry::serve(BTreeMap::from([(
        "tool",
        json!({"name":"tool","dist-tags":{"nightly":"1.0.0","latest":"2.0.0"},
            "versions":{"nightly":{},"latest":{},"1.0.0":{},"2.0.0":{}},
            "time":{"nightly":"not-a-date","1.0.0":"2024-01-01T00:00:00Z",
                "2.0.0":"2024-01-02T00:00:00Z"}}),
    )]));
    for runner in ["12.30.1", "12.31.0"] {
        for (tag, expected) in [("nightly", "1.0.0"), ("latest", "2.0.0")] {
            let result = resolve_with_release_age(dir.path(), &registry, runner, tag, Some(false));
            let graph = output(result);
            assert_eq!(
                graph["importers"]["."]["dependencies"]["tool"]["version"],
                expected
            );
        }
    }
    registry.finish();
}

#[test]
fn the_manifest_must_identify_the_release_that_passed_the_age_check() {
    let dir = tempdir().unwrap();
    let registry = Registry::serve(BTreeMap::from([(
        "tool",
        json!({"name":"tool","dist-tags":{"latest":"1.0.0"},
            "versions":{"1.0.0":{"version":"1.1.0"},"1.1.0":{}},
            "time":{"1.0.0":"2024-01-01T00:00:00Z","1.1.0":"2024-01-15T09:00:00Z"}}),
    )]));
    for selector in ["^1", "latest"] {
        let result = resolve_with_release_age(dir.path(), &registry, "12.31.0", selector, None);
        assert!(
            !result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stdout)
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(
            stderr.contains("version mismatch for tool@1.0.0"),
            "{stderr}"
        );
        assert!(result.stdout.is_empty());
    }
    registry.finish();
}

#[test]
fn empty_publish_times_are_missing_but_invalid_dates_are_errors() {
    let dir = tempdir().unwrap();
    for time in [Value::Null, json!(""), json!("unparseable"), json!(false)] {
        let registry = Registry::serve(BTreeMap::from([(
            "tool",
            json!({"name":"tool","dist-tags":{"latest":"1.0.0"},
                "versions":{"1.0.0":{}},"time":{"1.0.0":time}}),
        )]));
        for ignore in [None, Some(true), Some(false)] {
            let result =
                resolve_with_release_age(dir.path(), &registry, "12.31.0", "1.0.0", ignore);
            let accepted = (time.is_null() || time == "") && ignore != Some(false);
            let stderr = String::from_utf8_lossy(&result.stderr);
            assert_eq!(
                result.status.success(),
                accepted,
                "{time}, {ignore:?}: {stderr}"
            );
            assert_eq!(
                stderr.contains("skipping minimumReleaseAge"),
                accepted,
                "{stderr}"
            );
            assert_eq!(result.stdout.is_empty(), !accepted);
        }
        registry.finish();
    }
}

#[test]
fn unrelated_missing_dates_do_not_block_an_eligible_range() {
    let dir = tempdir().unwrap();
    for latest in ["2.0.0", "1.1.0"] {
        let registry = Registry::serve(BTreeMap::from([(
            "tool",
            json!({"name":"tool","dist-tags":{"latest":latest},
                "versions":{"0.9.0":{},"1.0.0":{},"1.1.0":{},"2.0.0":{}},
                "time":{"1.0.0":"2024-01-01T00:00:00Z","1.1.0":"2024-01-15T09:00:00Z"}}),
        )]));
        for runner in ["12.30.1", "12.31.0"] {
            let graph = output(resolve_with_release_age(
                dir.path(),
                &registry,
                runner,
                "^1",
                Some(false),
            ));
            assert_eq!(
                graph["importers"]["."]["dependencies"]["tool"]["version"],
                "1.0.0"
            );
        }
        registry.finish();
    }
}

#[test]
fn fresh_wildcards_prefer_stable_releases_and_explicit_tags_follow_the_registry() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let tagged = |name: &str| {
        json!({"name":name,"dist-tags":{"latest":"2.0.0-beta.1"},
        "versions":{"0.9.0-beta.1":{},"1.0.0":{},"2.0.0-beta.1":{}}})
    };
    let registry = Registry::serve(BTreeMap::from([
        ("plain", tagged("plain")),
        ("aliased", tagged("aliased")),
        ("child", tagged("child")),
        ("tagged", tagged("tagged")),
        (
            "malformed",
            json!({"name":"malformed","dist-tags":{"latest":"not-a-version"},
                "versions":{"1.0.0":{},"not-a-version":{}}}),
        ),
        (
            "parent",
            json!({"name":"parent","versions":{"1.0.0":{"dependencies":{"child":"*","plain":"*"}}}}),
        ),
    ]));
    write(
        root,
        "lock",
        &json!({"lockfileVersion":"9.0","importers":{".":{}}}),
    );
    // pnpm 10.28.1 picks the beta for '*' and rejects its own frozen install.
    for (runner, mode) in [
        ("9.15.9", "highest"),
        ("10.28.1", "highest"),
        ("11.0.0", "highest"),
        ("12.31.0", "highest"),
        ("10.28.1", "lowest-direct"),
        ("12.31.0", "lowest-direct"),
    ] {
        let cfg = json!({"registry":registry.base,"minimumReleaseAge":0,"pmOnFail":"ignore","resolutionMode":mode});
        write(
            root,
            "ctx",
            &json!({"target":"ours","manifests":{".":{
            "packageManager":format!("pnpm@{runner}"),"dependencies":{
                "alias":"npm:aliased@*","parent":"1.0.0","plain":"*","tagged":"latest",
                "malformed":"*"}}},
            "configuration":cfg,"configurations":[cfg,cfg,cfg]}),
        );
        let graph = output(run(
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
        ));
        let direct = &graph["importers"]["."]["dependencies"];
        assert_eq!(direct["plain"]["version"], "1.0.0", "{runner}");
        assert_eq!(direct["alias"]["version"], "aliased@1.0.0", "{runner}");
        assert_eq!(direct["tagged"]["version"], "2.0.0-beta.1", "{runner}");
        assert_eq!(direct["malformed"]["version"], "1.0.0", "{runner}");
        let children = &graph["snapshots"]["parent@1.0.0"]["dependencies"];
        assert_eq!(children["child"], "1.0.0", "{runner}");
        assert_eq!(children["plain"], "1.0.0", "{runner}");
    }
    registry.finish();
}

#[test]
fn a_prerelease_only_wildcard_must_survive_the_runners_frozen_check() {
    let dir = tempdir().unwrap();
    let registry = Registry::serve(BTreeMap::from([(
        "tool",
        json!({"name":"tool","dist-tags":{"latest":"2.0.0-beta.1"},
            "versions":{"2.0.0-beta.1":{}},
            "time":{"2.0.0-beta.1":"2024-01-01T00:00:00Z"}}),
    )]));
    for (runner, accepted) in [
        ("10.14.0", true),
        ("10.15.0", false),
        ("11.28.10", false),
        ("11.28.11", true),
        ("12.17.0", false),
        ("12.18.0", true),
    ] {
        let result = resolve_with_release_age(dir.path(), &registry, runner, "*", None);
        assert_eq!(
            result.status.success(),
            accepted,
            "{runner}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        if accepted {
            assert_eq!(
                output(result)["importers"]["."]["dependencies"]["tool"]["version"],
                "2.0.0-beta.1"
            );
        } else {
            assert!(result.stdout.is_empty());
            assert!(String::from_utf8_lossy(&result.stderr).contains("tool"));
        }
    }
    registry.finish();
}

#[test]
fn tag_ranking_reads_the_runners_parsed_release_components() {
    for version in ["11.28.11", "12.31.0"] {
        let version = version.parse().unwrap();
        let runner = locksmith::RunnerSemantics::for_version(Some(&version));
        for (raw, prerelease) in [
            ("9007199254740991.0.0-beta.1", true),
            ("9007199254740991.0.0+build", false),
        ] {
            let release = locksmith::DependencyVersion::parse(raw, runner).unwrap();
            assert_eq!(release.major(), 9_007_199_254_740_991);
            assert_eq!(release.is_prerelease(), prerelease);
        }
    }
}

#[test]
fn filtered_tags_rank_the_same_version_domain_as_ranges() {
    let dir = tempdir().unwrap();
    // Both pnpm 12.30.1 and 12.31.0 select and accept these in frozen installs.
    // Exercise wide components on either side of the fallback comparison.
    for (target, expected) in [
        ("1.0.9007199254740991", "1.0.9007199254740990"),
        ("1.1.0", "1.0.9007199254740991"),
    ] {
        let registry = Registry::serve(BTreeMap::from([(
            "tool",
            json!({"name":"tool","dist-tags":{"latest":target,"nightly":target},
                "versions":{"1.0.0":{},(expected):{},(target):{},"1.0.9007199254740992":{}},
                "time":{"1.0.0":"2024-01-01T00:00:00Z",(expected):"2024-01-01T00:00:00Z",
                    (target):"2024-01-15T09:00:00Z","1.0.9007199254740992":"invalid"}}),
        )]));
        for runner in ["12.30.1", "12.31.0"] {
            for selector in ["latest", "nightly", "^1", "*"] {
                let graph = output(resolve_with_release_age(
                    dir.path(),
                    &registry,
                    runner,
                    selector,
                    Some(false),
                ));
                assert_eq!(
                    graph["importers"]["."]["dependencies"]["tool"]["version"], expected,
                    "{runner} {selector} -> {target}"
                );
            }
        }
        registry.finish();
    }
}

#[test]
fn wildcard_only_consults_prerelease_dates_when_needed() {
    let dir = tempdir().unwrap();
    for mode in ["highest", "lowest-direct"] {
        for stable in [true, false] {
            let mut doc = json!({"name":"tool","dist-tags":{"latest":"0.9.0-beta.1"},
                "versions":{"0.9.0-beta.1":{}},"time":{"0.9.0-beta.1":"not-a-date"}});
            if stable {
                doc["versions"]["1.0.0"] = json!({});
                doc["time"]["1.0.0"] = "2024-01-01T00:00:00Z".into();
            }
            let registry = Registry::serve(BTreeMap::from([("tool", doc)]));
            for runner in ["11.28.11", "12.31.0"] {
                let result =
                    resolve_with_age_mode(dir.path(), &registry, runner, "*", Some(false), mode);
                if stable {
                    assert_eq!(
                        output(result)["importers"]["."]["dependencies"]["tool"]["version"],
                        "1.0.0",
                        "{runner} {mode}"
                    );
                } else {
                    assert!(!result.status.success(), "{runner} {mode}");
                    assert!(result.stdout.is_empty());
                }
            }
            registry.finish();
        }
    }
}

#[test]
fn a_repointed_wildcard_keeps_stable_matches_when_prerelease_dates_are_bad() {
    let dir = tempdir().unwrap();
    let old = "2024-01-01T00:00:00Z";
    let young = "2024-01-15T09:00:00Z";
    // A mature same-major beta displaces the earlier major as the tag target.
    // The wildcard then prefers the best stable release over the beta.
    for (beta, expected) in [(old, "3.0.0"), (young, "1.0.0"), ("invalid", "1.0.0")] {
        let registry = Registry::serve(BTreeMap::from([(
            "tool",
            json!({"name":"tool","dist-tags":{"latest":"2.0.0"},
                "versions":{"1.0.0":{},"2.0.0-beta.1":{},"2.0.0":{},"3.0.0":{}},
                "time":{"1.0.0":old,"2.0.0-beta.1":beta,"2.0.0":young,"3.0.0":old}}),
        )]));
        let graph = output(resolve_with_release_age(
            dir.path(),
            &registry,
            "12.31.0",
            "*",
            Some(false),
        ));
        assert_eq!(
            graph["importers"]["."]["dependencies"]["tool"]["version"],
            expected
        );
        registry.finish();
    }
    let registry = Registry::serve(BTreeMap::from([(
        "tool",
        json!({"name":"tool","dist-tags":{"latest":"2.0.0"},
            "versions":{"2.0.0-beta.1":{},"2.0.0":{}},
            "time":{"2.0.0-beta.1":false,"2.0.0":young}}),
    )]));
    for selector in ["*", "latest"] {
        let result =
            resolve_with_release_age(dir.path(), &registry, "12.31.0", selector, Some(false));
        assert!(!result.status.success());
        assert!(
            String::from_utf8_lossy(&result.stderr)
                .contains("invalid publish time for tool@2.0.0-beta.1")
        );
    }
    registry.finish();
}

#[test]
fn filtered_tags_respect_the_original_target_and_release_channel() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let cases = [
        ("latest", &["1.2.1", "2.0.0"][..], None),
        ("^1", &["1.2.1", "2.0.0"], Some("1.2.1")),
        ("latest", &["0.9.0", "2.0.0"], Some("0.9.0")),
        ("preview", &["0.9.0", "2.0.0"], None),
        ("latest", &["0.9.0", "1.2.0-beta.1"], Some("1.2.0-beta.1")),
        ("latest", &["1.1.0", "1.2.0-beta.1"], Some("1.1.0")),
        ("*", &["1.2.0-beta.1", "2.0.0"], Some("2.0.0")),
        ("*", &["1.2.0-beta.1"], Some("1.2.0-beta.1")),
    ];
    for (selector, mature, expected) in cases {
        let mut doc = json!({"name":"tool","dist-tags":{"latest":"1.2.0","preview":"1.2.0"},
            "versions":{"1.2.0":{},"invalid":{}},
            "time":{"1.2.0":"2024-01-15T09:00:00Z","invalid":"2024-01-01T00:00:00Z"}});
        for &version in mature {
            doc["versions"][version] = json!({});
            doc["time"][version] = "2024-01-01T00:00:00Z".into();
        }
        let registry = Registry::serve(BTreeMap::from([("tool", doc)]));
        let result = resolve_with_release_age(root, &registry, "12.31.0", selector, None);
        if let Some(version) = expected {
            assert_eq!(
                output(result)["importers"]["."]["dependencies"]["tool"]["version"],
                version,
                "{selector} with {mature:?}"
            );
        } else {
            assert!(!result.status.success());
            assert!(
                String::from_utf8_lossy(&result.stderr).contains("no eligible registry version")
            );
        }
        registry.finish();
    }
}

#[test]
fn a_deprecated_tag_fallback_can_be_replaced_only_within_the_requested_range() {
    let dir = tempdir().unwrap();
    let registry = Registry::serve(BTreeMap::from([(
        "tool",
        json!({"name":"tool","dist-tags":{"latest":"1.2.0"},
            "versions":{"1.1.0":{"deprecated":"obsolete"},"1.2.0":{},"2.0.0":{}},
            "time":{"1.1.0":"2024-01-01T00:00:00Z","1.2.0":"2024-01-15T09:00:00Z",
                "2.0.0":"2024-01-02T00:00:00Z"}}),
    )]));
    for (selector, expected) in [("latest", "1.1.0"), ("^1", "1.1.0"), ("*", "2.0.0")] {
        let result = resolve_with_release_age(dir.path(), &registry, "12.31.0", selector, None);
        assert_eq!(
            output(result)["importers"]["."]["dependencies"]["tool"]["version"],
            expected,
            "{selector}"
        );
    }
    registry.finish();
}

#[test]
fn project_rc_exclusion_and_missing_time_settings_apply_during_lookup() {
    for (excluded, ignore_missing_time) in [(true, false), (false, true), (false, false)] {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let registry = Registry::serve(BTreeMap::from([(
            "123",
            json!({"name": "123", "dist-tags": {"latest": "1.0.0"}, "versions": {"1.0.0": {}}}),
        )]));
        fs::write(
        root.join(".npmrc"),
        format!(
            "registry={}\nminimum-release-age=1440\nminimum-release-age-exclude={}\nminimum-release-age-ignore-missing-time={ignore_missing_time}\ntrust-policy=no-downgrade\ntrust-policy-exclude=123\n",
            registry.base, if excluded { "123" } else { "other" }
        ),
    )
    .unwrap();
        write(
            root,
            "package.json",
            &json!({"dependencies": {"123": "1.0.0"}}),
        );
        write(
            root,
            "pnpm-lock.yaml",
            &json!({"lockfileVersion": "9.0", "importers": {".": {}}}),
        );
        for args in [
            vec!["init", "-q"],
            vec!["add", "."],
            vec![
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.org",
                "commit",
                "-qm",
                "base",
            ],
        ] {
            assert!(run(root, "git", &args).status.success());
        }
        let result = run(root, CLI, &["repair", "HEAD", "--allow-network"]);
        let requests = registry.finish();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].path, "/123");
        if excluded || ignore_missing_time {
            let graph = output(result);
            assert_eq!(
                graph["importers"]["."]["dependencies"]["123"]["version"],
                "1.0.0"
            );
        } else {
            assert_eq!(result.status.code(), Some(1));
            assert!(
                String::from_utf8_lossy(&result.stderr)
                    .contains("missing publish time for 123@1.0.0")
            );
        }
    }
}

#[test]
fn duplicate_scope_routes_must_agree_in_either_declaration_order() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let registry = Registry::serve(BTreeMap::from([(
        "@org/lib",
        json!({"name":"@org/lib", "versions":{"1.0.0":{}}}),
    )]));
    let scoped = format!("{}/scoped/", registry.base);
    let legacy = format!("{}/legacy/", registry.base);
    write(
        root,
        "lock",
        &json!({"lockfileVersion":"9.0","importers":{".":{}}}),
    );
    for (expanded, shorthand, compatible) in [
        (json!({"scopes":["@org"]}), scoped.as_str(), true),
        (
            json!({"scopes":["@org"]}),
            scoped.trim_end_matches('/'),
            true,
        ),
        (json!({"scopes":["@org"]}), &legacy, false),
        (
            json!({"scopes":["@org"],"prefix":"internal"}),
            &scoped,
            false,
        ),
    ] {
        for registries in [
            json!({&scoped: &expanded, "@org": shorthand}),
            json!({"@org": shorthand, &scoped: &expanded}),
        ] {
            let config = json!({"registries":registries});
            write(
                root,
                "ctx",
                &json!({
                    "target":"ours", "manifests":{".":{"dependencies":{"lib":"npm:@org/lib@^1"}}},
                    "configurations":[config,config,config], "configuration":config
                }),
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
            if compatible {
                assert_eq!(
                    output(out)["importers"]["."]["dependencies"]["lib"]["version"],
                    "@org/lib@1.0.0"
                );
            } else {
                assert_eq!(out.status.code(), Some(1));
                let stderr = String::from_utf8(out.stderr).unwrap();
                assert!(
                    stderr.contains("multiple registries configured for @org"),
                    "{stderr}"
                );
            }
        }
    }
    let paths: Vec<_> = registry.finish().into_iter().map(|r| r.path).collect();
    assert_eq!(paths, ["/scoped/@org/lib"; 4]);
}

#[test]
fn unversioned_registry_lookup_preserves_exact_npm_release_identity() {
    // Without a specified runner, the native grammar remains the default,
    // while exact npm release evidence can exceed its component domain.
    let dir = tempdir().unwrap();
    let root = dir.path();
    let exact = "1.0.900719925474100";
    let missing = "1.0.900719925474101";
    let registry = Registry::serve(BTreeMap::from([(
        "leaf",
        json!({"name":"leaf","dist-tags":{"latest":"1.2.0",exact:"1.2.0",missing:"1.2.0"},
            "versions":{"1.2.0":{},exact:{}}}),
    )]));
    let config = json!({"registry":registry.base,"minimumReleaseAge":0});
    write(
        root,
        "lock",
        &json!({"lockfileVersion":"9.0","importers":{".":{}}}),
    );
    let resolve = |selector: &str| {
        write(
            root,
            "ctx",
            &json!({"target":"ours",
            "manifests":{".":{"dependencies":{"leaf":selector}}},
            "configuration":config,"configurations":[config,config,config],"patches":{}}),
        );
        run(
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
        )
    };
    let graph = output(resolve(exact));
    assert_eq!(
        graph["importers"]["."]["dependencies"]["leaf"],
        json!({"specifier":exact,"version":exact})
    );
    assert!(graph["packages"].get(format!("leaf@{exact}")).is_some());
    let rejected = resolve(missing);
    let stderr = String::from_utf8_lossy(&rejected.stderr);
    assert!(!rejected.status.success() && rejected.stdout.is_empty());
    assert!(
        stderr.contains(&format!(
            "no eligible registry version of leaf satisfies {missing}"
        )),
        "{stderr}"
    );
    assert_eq!(registry.finish().len(), 2);
}

#[test]
fn selects_exact_legacy_optional_override_before_distribution_tag() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let huge = "1.0.900719925474100";
    let registry = Registry::serve(BTreeMap::from([
        (
            "consumer",
            json!({"name":"consumer","dist-tags":{"latest":"1.0.0"},
            "time":{"1.0.0":"2020-01-01T00:00:00Z"},
            "versions":{"1.0.0":{"optionalDependencies":{"leaf":"1.2.0"}}}}),
        ),
        (
            "leaf",
            json!({"name":"leaf","dist-tags":{"latest":"2.0.0","stable":"1.2.0",huge:"2.0.0"},
            "time":{"1.2.0":"2020-01-01T00:00:00Z","2.0.0":"2020-01-01T00:00:00Z",huge:"2099-01-01T00:00:00Z"},
            "versions":{"1.2.0":{},"2.0.0":{},huge:{}}}),
        ),
    ]));
    write(
        root,
        "lock",
        &json!({"lockfileVersion":"9.0","importers":{".":{}}}),
    );
    for (age, strict) in [(0, false), (1440, false), (1440, true)] {
        let config = json!({"registry":registry.base,"minimumReleaseAge":age,
            "minimumReleaseAgeStrict":strict,"overrides":{"consumer>leaf":huge}});
        write(
            root,
            "ctx",
            &json!({"target":"ours","manifests":{".":{"packageManager":"pnpm@11.28.12",
            "dependencies":{"consumer":"1.0.0","exact":"npm:leaf@1.2.0","tag":"npm:leaf@stable"}}},
            "configuration":config,"configurations":[config,config,config],"patches":{}}),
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
            ],
        );
        if strict {
            assert_eq!(result.status.code(), Some(1));
            let stderr = String::from_utf8(result.stderr).unwrap();
            assert!(stderr.contains("no eligible registry version"), "{stderr}");
            continue;
        }
        let graph = output(result);
        assert_eq!(
            graph["snapshots"]["consumer@1.0.0"]["optionalDependencies"]["leaf"],
            huge
        );
        assert_eq!(
            graph["importers"]["."]["dependencies"]["exact"]["version"],
            "leaf@1.2.0"
        );
        assert_eq!(
            graph["importers"]["."]["dependencies"]["tag"]["version"],
            "leaf@1.2.0"
        );
    }
    assert_eq!(registry.finish().len(), 6);
}

#[test]
fn reference_time_preserves_historical_release_selection() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    // Global config does not define a project's reference time.
    fs::create_dir_all(root.join("config/pnpm")).unwrap();
    write(
        root,
        "config/pnpm/config.yaml",
        &json!({"referenceTime":"not-a-time"}),
    );
    let registry = Registry::serve(BTreeMap::from([(
        "lib",
        json!({"name":"lib","dist-tags":{"latest":"1.1.0"},
           "time":{"1.0.0":"2024-01-01T00:00:00Z","1.1.0":"2024-01-15T00:00:00Z"},
           "versions":{"1.0.0":{},"1.1.0":{}}}),
    )]));
    write(
        root,
        "lock",
        &json!({"lockfileVersion":"9.0","importers":{".":{}}}),
    );
    for (version, reference, env_time, expected) in [
        ("12.23.0", Some("2024-01-15T12:00:00Z"), None, "1.0.0"),
        (
            "12.23.0",
            Some("2024-01-15T12:00:00Z"),
            Some("2024-01-17T00:00:00Z"),
            "1.1.0",
        ),
        (
            "12.24.0",
            Some("2024-01-15T12:00:00Z"),
            Some("not-a-time"),
            "1.0.0",
        ),
        ("12.24.0", None, None, "1.1.0"),
        ("12.21.0", Some("2024-01-15T12:00:00Z"), None, "1.1.0"),
    ] {
        let mut config =
            json!({"registry":registry.base,"minimumReleaseAge":1440,"pmOnFail":"ignore"});
        if let Some(reference) = reference {
            config["referenceTime"] = reference.into();
        }
        write(
            root,
            "ctx",
            &json!({"target":"ours","manifests":{".":{
            "packageManager":format!("pnpm@{version}"),"dependencies":{"lib":"^1"}}},
            "configuration":config,"configurations":[config,config,config]}),
        );
        let mut process = command(root, CLI);
        process.args([
            "merge",
            "lock",
            "lock",
            "lock",
            "--context",
            "ctx",
            "--allow-network",
        ]);
        if let Some(time) = env_time {
            process.env("PNPM_CONFIG_REFERENCE_TIME", time);
        } else {
            process.env_remove("PNPM_CONFIG_REFERENCE_TIME");
            process.env_remove("pnpm_config_reference_time");
        }
        let result = process.output().unwrap();
        if env_time == Some("not-a-time") {
            assert!(
                String::from_utf8_lossy(&result.stderr)
                    .contains("ignoring PNPM_CONFIG_REFERENCE_TIME")
            );
        }
        let graph = output(result);
        assert_eq!(
            graph["importers"]["."]["dependencies"]["lib"]["version"],
            expected
        );
    }
    let config = json!({"registry":registry.base,"minimumReleaseAge":1440,"pmOnFail":"ignore","referenceTime":"not-a-time"});
    write(
        root,
        "ctx",
        &json!({"target":"ours","manifests":{".":{
        "packageManager":"pnpm@12.24.0","dependencies":{"lib":"^1"}}},
        "configuration":config,"configurations":[config,config,config]}),
    );
    let invalid = run(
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
    assert!(!invalid.status.success());
    assert!(
        String::from_utf8_lossy(&invalid.stderr)
            .contains("referenceTime must be an RFC 3339 timestamp")
    );
    assert_eq!(registry.finish().len(), 5);
}

#[test]
fn minimum_release_age_preserves_fractional_publication_cutoffs() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let registry = Registry::serve(BTreeMap::from([
        (
            "lib",
            json!({"name":"lib","dist-tags":{"latest":"1.1.0"},
            "time":{"1.0.0":"2024-01-14T23:59:00.100Z","1.1.0":"2024-01-14T23:59:00.900Z"},
            "versions":{"1.0.0":{},"1.1.0":{}}}),
        ),
        (
            "numeric",
            json!({"name":"numeric","dist-tags":{"latest":"1.1.0"},
            "time":{"1.0.0":1705276740_i64,"1.1.0":1705276740900_i64},
            "versions":{"1.0.0":{},"1.1.0":{}}}),
        ),
    ]));
    write(
        root,
        "lock",
        &json!({"lockfileVersion":"9.0","importers":{".":{}}}),
    );
    for (reference, expected) in [
        ("2024-01-15T00:00:00.100Z", "1.0.0"),
        ("2024-01-15T00:00:00.900Z", "1.1.0"),
    ] {
        let config = json!({"registry":registry.base,"minimumReleaseAge":1,
            "minimumReleaseAgeStrict":true,"pmOnFail":"ignore","referenceTime":reference});
        write(
            root,
            "ctx",
            &json!({"target":"ours","manifests":{".":{
            "packageManager":"pnpm@12.23.0","dependencies":{"lib":"^1","numeric":"^1"}}},
            "configuration":config,"configurations":[config,config,config]}),
        );
        let mut process = command(root, CLI);
        process.args([
            "merge",
            "lock",
            "lock",
            "lock",
            "--context",
            "ctx",
            "--allow-network",
        ]);
        process.env_remove("PNPM_CONFIG_REFERENCE_TIME");
        process.env_remove("pnpm_config_reference_time");
        let graph = output(process.output().unwrap());
        for name in ["lib", "numeric"] {
            assert_eq!(
                graph["importers"]["."]["dependencies"][name]["version"],
                expected
            );
        }
    }
    assert_eq!(registry.finish().len(), 4);
}
