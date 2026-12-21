use super::{documents, parse, run};
use locksmith::Lockfile;
use serde_json::json;

mod boundaries;

fn with_plugins(lock: &Lockfile, scoped: bool, closes: bool, separate_root: bool) -> Lockfile {
    let mut doc = lock.project().unwrap().clone();
    let plugin = if scoped {
        "1.0.0(theme@1.0.0)"
    } else {
        "1.0.0"
    };
    let config = "1.0.0(theme@1.0.0)";
    doc["importers"]["site"] =
        json!({"dependencies":{"config":{"specifier":"1.0.0","version":config}}});
    if separate_root {
        doc["importers"]["testing"] =
            json!({"dependencies":{"plugin":{"specifier":"1.0.0","version":plugin}}});
    }
    for name in ["config", "plugin", "runner", "theme"] {
        doc["packages"][format!("{name}@1.0.0")] =
            json!({"resolution":{"integrity":format!("sha512-{name}")}});
    }
    doc["packages"]["config@1.0.0"]["peerDependencies"] = json!({"theme":"1"});
    doc["packages"]["runner@1.0.0"]["peerDependencies"] = json!({"theme":"1"});
    doc["snapshots"][format!("config@{config}")] =
        json!({"dependencies":{"plugin":plugin,"theme":"1.0.0"}});
    doc["snapshots"][format!("plugin@{plugin}")] = json!({"dependencies":{"runner":config}});
    if scoped {
        doc["snapshots"][format!("plugin@{plugin}")]["transitivePeerDependencies"] =
            json!(["theme"]);
    }
    doc["snapshots"][format!("runner@{config}")] = json!({"dependencies":{"theme":"1.0.0"}});
    if closes {
        doc["snapshots"][format!("runner@{config}")]["dependencies"]["config"] = config.into();
    }
    doc["snapshots"]["theme@1.0.0"] = json!({});
    parse(doc)
}

#[test]
fn checked_install_reuses_an_isolated_cycle_when_only_its_inherited_suffix_was_written_differently()
{
    let [base, installed] = documents("16 || 18 || 20");
    for (closes, separate_root, expected) in [
        (true, false, "1.0.0"),
        (false, false, "1.0.0(theme@1.0.0)"),
        (true, true, "1.0.0(theme@1.0.0)"),
    ] {
        let old = with_plugins(&base, false, closes, separate_root);
        let native = with_plugins(&installed, true, closes, separate_root);
        let result = run([&old, &native], ">=18.18.0").unwrap();
        let graph = result.project().unwrap();
        assert_eq!(
            graph["snapshots"]["config@1.0.0(theme@1.0.0)"]["dependencies"]["plugin"], expected,
            "closes={closes}, separate_root={separate_root}"
        );
        assert_eq!(
            graph["snapshots"][format!("plugin@{expected}")]["dependencies"]["runner"],
            "1.0.0(theme@1.0.0)"
        );
        assert!(result.documents_equal(&run([&old, &result], ">=18.18.0").unwrap()));
    }
}

#[test]
fn read_package_witnesses_both_records_before_replacing_a_cycle() {
    use locksmith::{
        ConvergeOptions, FileRoots, RegistryMetadata, RegistryRequest, WorkspaceConfig,
        converge_in_with_read_package,
    };
    const INTEGRITY: &str = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let [old, current] = documents("16 || 18 || 20");
    let material = |lock: &Lockfile, scoped: bool, other_peer: bool| {
        let lock = with_plugins(lock, scoped, true, false);
        let mut doc = lock.project().unwrap().clone();
        for name in ["config", "plugin"] {
            doc["packages"][format!("{name}@1.0.0")]["resolution"]["integrity"] = INTEGRITY.into();
        }
        if other_peer {
            let plugin = if scoped {
                "plugin@1.0.0(theme@1.0.0)"
            } else {
                "plugin@1.0.0"
            };
            doc["packages"]["painter@1.0.0"] = json!({"resolution":{"integrity":INTEGRITY},"peerDependencies":{"ink":"*"},"peerDependenciesMeta":{"ink":{"optional":true}}});
            doc["snapshots"]["painter@1.0.0"] = json!({});
            doc["snapshots"]["runner@1.0.0(theme@1.0.0)"]["dependencies"]["painter"] =
                "1.0.0".into();
            for key in [
                plugin,
                "runner@1.0.0(theme@1.0.0)",
                "config@1.0.0(theme@1.0.0)",
            ] {
                let mut names = vec!["ink"];
                if scoped && key == plugin {
                    names.push("theme");
                }
                doc["snapshots"][key]["transitivePeerDependencies"] = json!(names);
            }
        }
        parse(doc)
    };
    let root = json!({"engines":{"node":">=18.18.0"}});
    let database =
        json!({"dependencies":{"sibling":"^1.0.0"},"optionalDependencies":{"driver":"1.0.0"}});
    let before = json!({"dependencies":{"suite":"1.0.0"}});
    let after = json!({"dependencies":{"suite":"2.0.0"}});
    let changes = [
        super::change(".", &root, &root),
        super::change("database", &database, &database),
        super::change("service", &before, &after),
    ];
    let config = WorkspaceConfig::default();
    for (other_peer, declarations, expected) in [
        (false, None, "1.0.0(theme@1.0.0)"),
        (false, Some(("1.0.0", "1.0.0")), "1.0.0"),
        (false, Some(("^2", "1.0.0")), "1.0.0(theme@1.0.0)"),
        (false, Some(("1.0.0", "^2")), "1.0.0(theme@1.0.0)"),
        (true, None, "1.0.0(theme@1.0.0)"),
        (true, Some(("1.0.0", "1.0.0")), "1.0.0(theme@1.0.0)"),
    ] {
        let base = material(&old, false, other_peer);
        let native = material(&current, true, other_peer);
        let mut registry = RegistryMetadata::for_pnpmfile();
        if let Some((plugin, runner)) = declarations {
            for (name, deps) in [
                ("config", json!({"plugin":plugin})),
                ("plugin", json!({"runner":runner})),
            ] {
                let mut manifest = json!({"name":name,"version":"1.0.0","dependencies":deps,"dist":{"integrity":INTEGRITY,"tarball":format!("https://registry.example/{name}/-/{name}-1.0.0.tgz")}});
                if name == "config" {
                    manifest["peerDependencies"] = json!({"theme":"1"});
                }
                registry
                    .insert(
                        &RegistryRequest::Manifest {
                            name: name.into(),
                            version: "1.0.0".into(),
                        },
                        manifest,
                        "https://registry.example/",
                        false,
                    )
                    .unwrap();
            }
        }
        // Even a caller prepared to load publications cannot witness an absent
        // peer identity. It need not fetch either manifest in that case.
        let registry = (declarations.is_some() || other_peer).then_some(&registry);
        let resolve = |installed: &Lockfile| {
            converge_in_with_read_package(
                FileRoots {
                    lockfile_dir: std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
                    home_dir: None,
                },
                &base,
                installed,
                &changes,
                ConvergeOptions {
                    configuration: Some(&config),
                    registry,
                    ..Default::default()
                },
            )
            .unwrap()
        };
        if expected == "1.0.0" {
            let equivalent = run([&base, &native], ">=18.18.0").unwrap();
            config
                .verify_converged_publications(&equivalent, &base, &native, registry)
                .unwrap();
        }
        let result = resolve(&native);
        assert_eq!(
            result.project().unwrap()["snapshots"]["config@1.0.0(theme@1.0.0)"]["dependencies"]["plugin"],
            expected,
            "{other_peer}, {declarations:?}"
        );
        config
            .verify_converged_publications(&result, &base, &native, registry)
            .unwrap();
        assert!(resolve(&result).documents_equal(&result));
    }
}
