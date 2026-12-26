use super::*;
use locksmith::{ConvergeStrategy, Convergence, LockfileError};

#[test]
fn an_explicit_update_preserves_the_provider_and_rebinds_its_consumers_only() {
    let make = |host: &str, drift: &str| {
        let instance = format!("1.0.0(host@{host})");
        let mut lock = lock(
            json!({"app":{"dependencies":{
                "host":{"specifier":"^1","version":host},
                "plugin":{"specifier":"1.0.0","version":instance},
                "leaf":{"specifier":"^1","version":drift}
            }}}),
            json!({
                format!("host@{host}"): {},
                format!("leaf@{drift}"): {},
                format!("plugin@{instance}"): {"dependencies":{"host":host}}
            }),
        )
        .project()
        .unwrap()
        .clone();
        lock["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"host":"*"});
        parse(lock)
    };
    let baseline = make("1.0.0", "1.0.0");
    let candidate = make("1.1.0", "1.2.0");
    let manifest = json!({"dependencies":{"host":"^1","plugin":"1.0.0","leaf":"^1"}});
    let changes = [change("app", &manifest, &manifest)];
    let request = || Convergence::new(&baseline, &candidate, &changes, Default::default());
    assert!(request().resolve().unwrap().documents_equal(&baseline));
    for strategy in [ConvergeStrategy::Installed, ConvergeStrategy::Stable] {
        let plan = request()
            .strategy(strategy)
            .keep_installed("app", "host")
            .plan()
            .unwrap();
        let output = plan.lockfile;
        assert!(output.documents_equal(&make("1.1.0", "1.0.0")));
        let replay = Convergence::new(&baseline, &output, &changes, Default::default())
            .strategy(strategy)
            .keep_installed("app", "host")
            .resolve()
            .unwrap();
        assert!(replay.documents_equal(&output));
    }
    // Keeping only the consumer cannot silently replace its installed host
    // when the unprotected provider is restored to its baseline.
    assert!(matches!(request().keep_installed("app","plugin").resolve(),
        Err(LockfileError::ResolutionRequired{path,..}) if path.last().is_some_and(|s|s=="plugin")));
    for (id, dep) in [("missing", "host"), ("app", "typo")] {
        let error = request().keep_installed(id, dep).resolve().unwrap_err();
        assert!(matches!(error, LockfileError::ManifestMismatch { .. }));
    }
}

#[test]
fn a_runner_migration_keeps_only_the_requested_update_and_its_peer_consumers() {
    let [earlier, current] = ["11.7.0", "11.28.5"].map(|v| {
        locksmith::WorkspaceConfig::from_pnpm_version(&json!({}), &v.parse().unwrap()).unwrap()
    });
    let options = locksmith::ConvergeOptions {
        baseline_configuration: Some(&earlier),
        configuration: Some(&current),
        no_orphans: true,
        ..Default::default()
    };
    for owner in ["app", "."] {
        let make = |host: &str, drift: &str| {
            let mut importers = json!({".":{},"app":{},"other":{}});
            let mut snapshots = json!({});
            for (id, provider, pin) in [("app", owner, host), ("other", "other", drift)] {
                let instance = format!("1.0.0(host@{pin})");
                importers[provider]["dependencies"]["host"] =
                    json!({"specifier":"^1","version":pin});
                importers[id]["dependencies"]["plugin"] =
                    json!({"specifier":"1.0.0","version":instance});
                snapshots[format!("host@{pin}")] = json!({});
                snapshots[format!("plugin@{instance}")] = json!({"dependencies":{"host":pin}});
            }
            importers[owner]["dependencies"]["leaf"] = json!({"specifier":"^1","version":drift});
            snapshots[format!("leaf@{drift}")] = json!({});
            let mut doc = lock(importers, snapshots).project().unwrap().clone();
            doc["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"host":"*"});
            parse(doc)
        };
        let (base, candidate) = (make("1.0.0", "1.0.0"), make("1.1.0", "1.2.0"));
        let mut root = json!({});
        let mut app = json!({"dependencies":{"plugin":"1.0.0"}});
        let project = if owner == "app" { &mut app } else { &mut root };
        project["dependencies"]["host"] = "^1".into();
        project["dependencies"]["leaf"] = "^1".into();
        let [before, after] = ["11.7.0", "11.28.5"].map(|v| {
            let mut manifest = root.clone();
            manifest["packageManager"] = format!("pnpm@{v}").into();
            manifest
        });
        let other = json!({"dependencies":{"host":"^1","plugin":"1.0.0"}});
        let edits = [
            change(".", &before, &after),
            change("app", &app, &app),
            change("other", &other, &other),
        ];
        let request = || Convergence::new(&base, &candidate, &edits, options);
        let original = request().resolve().unwrap();
        assert_eq!(
            original.project().unwrap()["importers"],
            base.project().unwrap()["importers"]
        );
        for strategy in [ConvergeStrategy::Installed, ConvergeStrategy::Stable] {
            let plan = request()
                .strategy(strategy)
                .keep_installed(owner, "host")
                .plan()
                .unwrap();
            let selected = plan.lockfile;
            let expected = make("1.1.0", "1.0.0");
            for table in ["importers", "packages", "snapshots"] {
                assert_eq!(
                    selected.project().unwrap()[table],
                    expected.project().unwrap()[table],
                    "{owner}, {strategy:?}, {table}"
                );
            }
            let again = Convergence::new(&base, &selected, &edits, options)
                .strategy(strategy)
                .keep_installed(owner, "host")
                .resolve()
                .unwrap();
            assert!(selected.documents_equal(&again));
        }
    }
}

#[test]
fn a_format_migration_splits_shared_peer_chains_only_for_the_requested_project() {
    fn graph(compact: bool, host: &str) -> Lockfile {
        let member = json!({"dependencies":{
            "host":{"specifier":"^1.0.0","version":host},
            "wrapper":"1.0.0"
        }});
        let mut projects = json!({".":{},"a":member,"b":member});
        if compact {
            return parse(json!({
                "lockfileVersion":"13.0",
                "settings":{"autoDedupe":false,"autoInstallPeers":true,
                    "dedupeInjectedDeps":true,"dedupePeerDependents":true,
                    "excludeLinksFromLockfile":false,"linkWorkspacePackages":false},
                "projects":projects,
                "packages":{
                    format!("host@{host}"):{"integrity":"sha512-test"},
                    "plugin@1.0.0":{"integrity":"sha512-test",
                        "peerDependencies":{"host":{"specifier":"*","version":host}}},
                    "wrapper@1.0.0":{"integrity":"sha512-test","dependencies":{"plugin":"1.0.0"},
                        "peerDependencies":{"host":{"version":host,"below":true}}}
                }
            }));
        }
        let context = format!("1.0.0(host@{host})");
        for id in ["a", "b"] {
            projects[id]["dependencies"]["wrapper"] =
                json!({"specifier":"1.0.0","version":context});
        }
        let mut doc = lock(projects,json!({
            format!("host@{host}"):{},
            format!("wrapper@{context}"):{"dependencies":{"plugin":context},"transitivePeerDependencies":["host"]},
            format!("plugin@{context}"):{"dependencies":{"host":host}}
        })).project().unwrap().clone();
        doc["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"host":"*"});
        parse(doc)
    }
    let config = locksmith::WorkspaceConfig::default();
    let options = locksmith::ConvergeOptions {
        baseline_configuration: Some(&config),
        configuration: Some(&config),
        no_orphans: true,
        ..Default::default()
    };
    let root = json!({});
    let member = json!({"dependencies":{"host":"^1.0.0","wrapper":"1.0.0"}});
    let edits = [
        change(".", &root, &root),
        change("a", &member, &member),
        change("b", &member, &member),
    ];
    for compact in [true, false] {
        let base = graph(!compact, "1.0.0");
        let installed = graph(compact, "1.1.0");
        let result = Convergence::new(&base, &installed, &edits, options)
            .keep_installed("a", "host")
            .resolve()
            .unwrap();
        let parsed = Lockfile::parse(&result.to_yaml(Default::default()).unwrap()).unwrap();
        assert!(parsed.documents_equal(&result));
        let doc = parsed.project().unwrap();
        assert_eq!(
            doc["lockfileVersion"],
            installed.project().unwrap()["lockfileVersion"]
        );
        for (id, version) in [("a", "1.1.0"), ("b", "1.0.0")] {
            let edges = &doc["importers"][id]["dependencies"];
            let wrapper = edges["wrapper"]["version"].as_str().unwrap();
            let plugin = doc["snapshots"][format!("wrapper@{wrapper}")]["dependencies"]["plugin"]
                .as_str()
                .unwrap();
            assert_eq!(edges["host"]["version"], version);
            assert_eq!(
                doc["snapshots"][format!("plugin@{plugin}")]["dependencies"]["host"],
                version
            );
        }
    }
}

#[test]
fn explicit_updates_keep_their_catalog_release_and_only_couple_consumers_that_require_it() {
    use locksmith::{ConvergeOptions, WorkspaceConfig};
    for (runner, alias, shared) in [
        ("11.28.5", false, true),
        ("11.28.5", true, false),
        ("12.30.1", true, true),
        ("12.30.1", false, true),
    ] {
        let target = if alias { "@scope/real" } else { "tool" };
        let range = if alias { "npm:@scope/real@^1" } else { "^1" };
        let config = WorkspaceConfig::from_pnpm_version(
            &json!({"catalog":{"tool":range},"catalogs":{"independent":{"tool":range}}}),
            &runner.parse().unwrap(),
        )
        .unwrap();
        let options = ConvergeOptions {
            baseline_configuration: Some(&config),
            configuration: Some(&config),
            no_orphans: true,
            ..Default::default()
        };
        let shared_manifest = json!({"dependencies":{"tool":"catalog:"}});
        let other_manifest = json!({"devDependencies":{"tool":"catalog:independent"}});
        let changes = [
            change(".", &shared_manifest, &shared_manifest),
            change("app", &shared_manifest, &shared_manifest),
            change("other", &other_manifest, &other_manifest),
        ];
        let pin = |v: &str| {
            if alias {
                format!("{target}@{v}")
            } else {
                v.into()
            }
        };
        let make = |version: &str| {
            let record = json!({"specifier":range,"version":version});
            let consumer = json!({"specifier":"catalog:","version":pin(version)});
            parse(json!({
                "lockfileVersion":"9.0",
                "catalogs":{"default":{"tool":record},"independent":{"tool":record}},
                "importers":{
                    ".":{"dependencies":{"tool":consumer}},
                    "app":{"dependencies":{"tool":consumer}},
                    "other":{"devDependencies":{"tool":{"specifier":"catalog:independent","version":pin(version)}}}
                },
                "packages":{format!("{target}@{version}"):{"resolution":{"integrity":format!("sha512-{version}")}}},
                "snapshots":{format!("{target}@{version}"):{}}
            }))
        };
        let base = make("1.0.0");
        let installed = make("1.1.0");
        let solve = |input: &Lockfile| {
            Convergence::new(&base, input, &changes, options)
                .keep_installed(".", "tool")
                .resolve()
                .unwrap()
        };
        let normal = Convergence::new(&base, &installed, &changes, options)
            .resolve()
            .unwrap();
        assert_eq!(
            normal.project().unwrap()["catalogs"],
            base.project().unwrap()["catalogs"]
        );
        let plan = Convergence::new(&base, &installed, &changes, options)
            .keep_installed(".", "tool")
            .plan()
            .unwrap();
        assert_eq!(plan.report.converged.catalog_changes, 1);
        assert!(
            plan.report
                .groups
                .iter()
                .flat_map(|group| &group.decisions)
                .any(|d| d.path == ["catalogs", "default", "tool", "version"]
                    && d.kind == locksmith::DecisionKind::Choice)
        );
        let chosen = plan.lockfile;

        let doc = chosen.project().unwrap();
        assert_eq!(
            doc["importers"]["."]["dependencies"]["tool"]["version"],
            pin("1.1.0")
        );
        assert_eq!(
            doc["catalogs"]["default"]["tool"]["version"], "1.1.0",
            "{runner} {range}"
        );
        let sibling = if shared { "1.1.0" } else { "1.0.0" };
        assert_eq!(
            doc["importers"]["app"]["dependencies"]["tool"]["version"],
            pin(sibling),
            "{runner} {range}"
        );
        assert_eq!(doc["catalogs"]["independent"]["tool"]["version"], "1.0.0");
        assert_eq!(
            doc["importers"]["other"]["devDependencies"]["tool"]["version"],
            pin("1.0.0")
        );
        assert!(solve(&chosen).documents_equal(&chosen));
    }
}
