use super::*;
use sha2::{Digest, Sha256};
mod native;

const PATCH: &str = "diff --git a/README.md b/README.md\n--- a/README.md\n+++ b/README.md\n@@ -1 +1 @@\n-old\n+new\n";
const REPORTER: &str = "1.0.0(runner@1.0.0)";

fn pin(spec: &str, version: &str) -> Value {
    json!({"specifier": spec, "version": version})
}

fn runner(runtime: &str) -> String {
    format!("1.0.0(runtime@{runtime})")
}

fn graph_for(install: bool) -> Value {
    let release = if install { "2.0.0" } else { "1.0.0" };
    let selected = runner(if install { "1.0.0" } else { "2.0.0" });
    let patch = if install {
        format!("{:x}", Sha256::digest(PATCH))
    } else {
        "f".repeat(64)
    };
    let patched = format!("1.0.0(patch_hash={patch})");
    let canary = format!("{release}(runtime@1.0.0)");
    let upstream = format!("{release}(reporter@1.0.0)");
    let mut doc = json!({
        "lockfileVersion":"9.0",
        "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false,"dedupePeers":true},
        "patchedDependencies":{"other@1.0.0":{"hash":patch,"path":"patches/other.patch"}},
        "importers":{
            ".":{},
            "stable":{"devDependencies":{"runner":pin("1.0.0",&selected),"reporter":pin("1.0.0",REPORTER)}},
            "app":{"devDependencies":{"runner":pin("1.0.0",&selected),"canary":pin(release,&canary),
                "upstream":pin(release,&upstream),"other":pin("1.0.0",&patched)}},
            "already-supported":{"devDependencies":{"runner":pin("1.0.0",&runner("2.0.0")),
                "reporter":pin("1.0.0",REPORTER)}}
        },
        "packages":{
            "runner@1.0.0":{"resolution":{"integrity":"sha512-runner"}},
            "engine@1.0.0":{"resolution":{"integrity":"sha512-engine"},"peerDependencies":{"runtime":"^2.0.0"},
                "peerDependenciesMeta":{"runtime":{"optional":true}}},
            "reporter@1.0.0":{"resolution":{"integrity":"sha512-reporter"},"peerDependencies":{"runner":"1"}},
            format!("canary@{release}"):{"resolution":{"integrity":"sha512-canary"},"peerDependencies":{"runtime":"1"}},
            format!("upstream@{release}"):{"resolution":{"integrity":"sha512-upstream"},"peerDependencies":{"reporter":"1"}},
            "other@1.0.0":{"resolution":{"integrity":"sha512-other"}}
        },
        "snapshots":{
            format!("reporter@{REPORTER}"):{"dependencies":{"runner":selected}},
            format!("canary@{canary}"):{"dependencies":{"runtime":"1.0.0"}},
            format!("upstream@{upstream}"):{"dependencies":{"reporter":REPORTER}},
            format!("other@{patched}"): {}
        }
    });
    for runtime in ["1.0.0", "2.0.0"] {
        let key = runner(runtime);
        doc["packages"][format!("runtime@{runtime}")] =
            json!({"resolution":{"integrity":format!("sha512-runtime-{runtime}")}});
        doc["snapshots"][format!("runtime@{runtime}")] = json!({});
        doc["snapshots"][format!("engine@{key}")] =
            json!({"optionalDependencies":{"runtime":runtime}});
        doc["snapshots"][format!("runner@{key}")] = json!({
            "dependencies":{"engine":key},"transitivePeerDependencies":["runtime"]
        });
    }
    doc
}

fn reconcile(adjust: impl Fn(&mut Value, &mut Value, bool)) -> Value {
    run("10.33.2", |install| {
        let mut doc = graph_for(install);
        let mut config = json!({"packages":["*"],"dedupePeers":true,
            "patchedDependencies":{"other@1.0.0":"patches/other.patch"}});
        adjust(&mut doc, &mut config, install);
        (doc.to_string(), config)
    })
}

fn run(version: &str, inputs: impl Fn(bool) -> (String, Value)) -> Value {
    let repo = Repo::new();
    repo.write("patches/other.patch", PATCH);
    for install in [false, true] {
        let (wire, config) = inputs(install);
        let lock = Lockfile::parse(&wire).unwrap();
        let doc = lock.project().unwrap();
        repo.write("pnpm-workspace.yaml", &config.to_string());
        repo.write(
            "package.json",
            &json!({"name":"example","private":true,"packageManager":format!("pnpm@{version}")})
                .to_string(),
        );
        for (id, importer) in doc["importers"].as_object().unwrap() {
            if id == "." {
                continue;
            }
            let mut manifest = json!({"name":id,"private":true});
            for (name, record) in importer["devDependencies"].as_object().unwrap() {
                manifest["devDependencies"][name] = record["specifier"].clone();
            }
            repo.write(&format!("{id}/package.json"), &manifest.to_string());
        }
        repo.write("pnpm-lock.yaml", &wire);
        if !install {
            repo.commit("record the previous installation");
        }
    }
    let result = repo.cmd(CLI, &["converge", "HEAD"]);
    assert!(result.status.success(), "{}", report(&result));
    let first = graph(&result.stdout);
    repo.write(
        "pnpm-lock.yaml",
        std::str::from_utf8(&result.stdout).unwrap(),
    );
    let again = repo.cmd(CLI, &["converge", "HEAD"]);
    assert!(again.status.success(), "{}", report(&again));
    assert_eq!(again.stdout, result.stdout);
    first
}

#[test]
fn a_catalog_release_kept_for_a_new_consumer_does_not_block_an_independent_peer_repair() {
    let result = run("12.29.0", |installed| {
        let mut doc = graph_for(installed);
        let hash = doc["patchedDependencies"]["other@1.0.0"]["hash"].clone();
        doc["patchedDependencies"]["other@1.0.0"] = hash;
        let version = if installed { "1.1.1" } else { "1.1.0" };
        let config = json!({"packages":["*"],"dedupePeers":true,"catalog":{"tool":"^1"},
            "patchedDependencies":{"other@1.0.0":"patches/other.patch"}});
        doc["catalogs"] = json!({"default":{"tool":pin("^1",version)}});
        for release in ["1.1.0", "1.1.1"] {
            let key = format!("tool@{release}");
            doc["packages"][&key] = json!({"resolution":{"integrity":"sha512-tool"}});
            doc["snapshots"][&key] = json!({});
        }
        doc["importers"]["stable"]["devDependencies"]["tool"] = pin("catalog:", version);
        if installed {
            doc["importers"]["exporter"] =
                json!({"devDependencies":{"tool":pin("catalog:",version)}});
        }
        (with_recorded_manager("12.29.0", &doc.to_string()), config)
    });
    assert_eq!(result["catalogs"]["default"]["tool"]["version"], "1.1.1");
    for id in ["stable", "exporter"] {
        assert_eq!(
            result["importers"][id]["devDependencies"]["tool"]["version"],
            "1.1.1"
        );
    }
    assert_eq!(
        result["importers"]["stable"]["devDependencies"]["runner"]["version"],
        runner("2.0.0")
    );
    assert_eq!(
        result["snapshots"][format!("reporter@{REPORTER}")]["dependencies"]["runner"],
        runner("2.0.0")
    );
}

#[test]
fn a_supported_runner_and_its_shared_reporter_survive_an_independent_upgrade() {
    // The install corrects an unrelated stale patch hash. Its new canary needs
    // runtime 1, while the test runner still loads an engine requiring runtime 2.
    let doc = reconcile(|_, _, _| {});
    for id in ["stable", "app", "already-supported"] {
        assert_eq!(
            doc["importers"][id]["devDependencies"]["runner"]["version"],
            runner("2.0.0")
        );
    }
    let snapshots = &doc["snapshots"];
    assert_eq!(
        snapshots[format!("reporter@{REPORTER}")]["dependencies"]["runner"],
        runner("2.0.0")
    );
    let engine = snapshots[format!("runner@{}", runner("2.0.0"))]["dependencies"]["engine"]
        .as_str()
        .unwrap();
    assert_eq!(
        snapshots[format!("engine@{engine}")]["optionalDependencies"]["runtime"],
        "2.0.0"
    );
    let canary = doc["importers"]["app"]["devDependencies"]["canary"]["version"]
        .as_str()
        .unwrap();
    assert_eq!(
        snapshots[format!("canary@{canary}")]["dependencies"]["runtime"],
        "1.0.0"
    );
}

#[test]
fn an_unwitnessed_owner_or_runtime_keeps_the_installed_peer_group() {
    enum Control {
        NewRoot,
        NewReporterOwner,
        AllowedRuntime,
        BothUnsupported,
        ChangedReporter,
        OrdinaryConsumer,
    }
    for control in [
        Control::NewRoot,
        Control::NewReporterOwner,
        Control::AllowedRuntime,
        Control::BothUnsupported,
        Control::ChangedReporter,
        Control::OrdinaryConsumer,
    ] {
        let doc = reconcile(|doc, config, installed| match control {
            Control::NewRoot if installed => {
                doc["importers"]["new-consumer"] =
                    json!({"devDependencies":{"runner":pin("1.0.0",&runner("1.0.0"))}});
            }
            Control::NewReporterOwner if installed => {
                doc["importers"]["new-consumer"] =
                    json!({"devDependencies":{"reporter":pin("1.0.0",REPORTER)}});
            }
            Control::AllowedRuntime => {
                config["peerDependencyRules"] = json!({"allowedVersions":{"engine>runtime":"1"}});
            }
            Control::BothUnsupported => {
                doc["packages"]["engine@1.0.0"]["peerDependencies"]["runtime"] = json!("^3.0.0");
            }
            Control::ChangedReporter if installed => {
                doc["packages"]["enhancement@1.0.0"] =
                    json!({"resolution":{"integrity":"sha512-enhancement"}});
                doc["snapshots"]["enhancement@1.0.0"] = json!({});
                doc["snapshots"][format!("reporter@{REPORTER}")]["dependencies"]["enhancement"] =
                    json!("1.0.0");
            }
            Control::OrdinaryConsumer => {
                doc["packages"]["reader@1.0.0"] =
                    json!({"resolution":{"integrity":"sha512-reader"}});
                let version = if installed { "1.0.0" } else { "2.0.0" };
                doc["snapshots"]["reader@1.0.0"] =
                    json!({"dependencies":{"runner":runner(version)}});
                doc["importers"]["stable"]["devDependencies"]["reader"] = pin("1.0.0", "1.0.0");
            }
            _ => {}
        });
        for id in ["stable", "app"] {
            assert_eq!(
                doc["importers"][id]["devDependencies"]["runner"]["version"],
                runner("1.0.0")
            );
        }
        assert_eq!(
            doc["snapshots"][format!("reporter@{REPORTER}")]["dependencies"]["runner"],
            runner("1.0.0")
        );
        if matches!(control, Control::ChangedReporter) {
            assert_eq!(
                doc["snapshots"][format!("reporter@{REPORTER}")]["dependencies"]["enhancement"],
                "1.0.0"
            );
        }
    }
}

#[test]
fn independently_scoped_children_survive_the_runner_peer_repair() {
    let doc = reconcile(|doc, _, _| {
        doc["packages"]["helper@1.0.0"] = json!({"resolution":{"integrity":"sha512-helper"}});
        doc["snapshots"]["helper@1.0.0"] = json!({});
        doc["importers"]["extra"] = json!({"devDependencies":{}});
        let good = format!("engine@{}", runner("2.0.0"));
        let bad = format!("engine@{}", runner("1.0.0"));
        doc["snapshots"][&good]["dependencies"] =
            json!({"common":"helper@1.0.0","local":"helper@1.0.0","only-here":"helper@1.0.0"});
        doc["snapshots"][&bad]["dependencies"] =
            json!({"common":"helper@1.0.0","local":"link:extra"});
    });
    assert_eq!(
        doc["importers"]["stable"]["devDependencies"]["runner"]["version"],
        runner("2.0.0")
    );
    let engine = &doc["snapshots"][format!("engine@{}", runner("2.0.0"))];
    assert_eq!(engine["optionalDependencies"]["runtime"], "2.0.0");
    assert_eq!(engine["dependencies"]["local"], "helper@1.0.0");
    assert_eq!(engine["dependencies"]["only-here"], "helper@1.0.0");
}

#[test]
fn an_unidentified_tarball_cannot_authorize_changing_a_shared_importer_provider() {
    let url = "https://registry.example/opaque.tgz";
    let doc = reconcile(|doc, _, _| {
        doc["packages"]["engine@1.0.0"]["peerDependencies"]["runtime"] = json!("*");
        doc["packages"][url] = json!({"resolution":{"tarball":url,"integrity":"sha512-opaque"},
            "peerDependencies":{"x":"1"}});
        for (version, runtime) in [("1.0.0", "2.0.0"), ("2.0.0", "1.0.0")] {
            let x = format!("x@{version}");
            let remote = format!("{url}({x})");
            doc["packages"][&x] = json!({"resolution":{"integrity":format!("sha512-x-{version}")}});
            doc["snapshots"][&x] = json!({});
            doc["snapshots"][&remote] = json!({"dependencies":{"x":version}});
            doc["snapshots"][format!("engine@{}", runner(runtime))]["dependencies"] =
                json!({"remote":remote});
        }
    });
    assert_eq!(
        doc["importers"]["stable"]["devDependencies"]["runner"]["version"],
        runner("1.0.0")
    );
    let remote = &doc["snapshots"][format!("engine@{}", runner("1.0.0"))]["dependencies"]["remote"];
    assert_eq!(
        doc["snapshots"][remote.as_str().unwrap()]["dependencies"]["x"],
        "2.0.0"
    );
}

#[test]
fn a_read_package_installation_needs_evidence_for_the_changed_reporter_record() {
    use locksmith::{
        ConvergeOptions, FileRoots, Lockfile, ManifestChange, WorkspaceConfig,
        converge_in_with_read_package,
    };

    let [base, installed] = [false, true].map(graph_for);
    let app_manifest = |lock: &Value| {
        let mut manifest = json!({});
        for (name, pin) in lock["importers"]["app"]["devDependencies"]
            .as_object()
            .unwrap()
        {
            manifest["devDependencies"][name] = pin["specifier"].clone();
        }
        manifest
    };
    let (before, after) = (app_manifest(&base), app_manifest(&installed));
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"dedupePeers":true,"patchedDependencies":{"other@1.0.0":"patches/other.patch"}}),
        &"10.33.2".parse().unwrap(),
    )
    .unwrap();
    let contents = std::collections::BTreeMap::from([("patches/other.patch".into(), PATCH.into())]);
    let result = converge_in_with_read_package(
        FileRoots {
            lockfile_dir: Path::new(env!("CARGO_MANIFEST_DIR")),
            home_dir: None,
        },
        &Lockfile::parse(&base.to_string()).unwrap(),
        &Lockfile::parse(&installed.to_string()).unwrap(),
        &[ManifestChange {
            importer: "app",
            before: Some(&before),
            after: Some(&after),
        }],
        ConvergeOptions {
            configuration: Some(&config),
            patches: Some(&contents),
            ..Default::default()
        },
    )
    .unwrap();
    let graph = result.project().unwrap();
    assert_eq!(
        graph["importers"]["stable"]["devDependencies"]["runner"]["version"],
        runner("1.0.0")
    );
    assert_eq!(
        graph["snapshots"][format!("reporter@{REPORTER}")]["dependencies"]["runner"],
        runner("1.0.0")
    );
}
