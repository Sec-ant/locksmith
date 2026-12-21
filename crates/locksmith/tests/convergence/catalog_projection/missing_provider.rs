use super::super::{change, parse};
use locksmith::{ConvergeOptions, Lockfile, ValidateOptions, WorkspaceConfig, converge};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const BASE: &str = include_str!("../../fixtures/catalog-peer-closure/baseline.yaml");
const INSTALLED: &str = include_str!("../../fixtures/catalog-peer-closure/installed.yaml");

fn workspace(lock: &Lockfile) -> BTreeMap<String, Value> {
    lock.project().unwrap()["importers"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(id, entry)| {
            let mut manifest =
                json!({"name":id.rsplit('/').next().unwrap(),"version":"1.0.0","private":true});
            if id == "." {
                manifest["name"] = "root".into();
                manifest["packageManager"] = "pnpm@10.33.2".into();
            }
            if let Some(deps) = entry["dependencies"].as_object() {
                for (alias, pin) in deps {
                    manifest["dependencies"][alias] = pin["specifier"].clone();
                }
            }
            (id.clone(), manifest)
        })
        .collect()
}

fn resolve(base: &Lockfile, installed: &Lockfile, strict: bool) -> Lockfile {
    let manifests = [base, installed].map(workspace);
    let changes = manifests[0]
        .iter()
        .map(|(id, b)| change(id, b, &manifests[1][id]))
        .collect::<Vec<_>>();
    let config = |lock: &Lockfile| {
        let doc = lock.project().unwrap();
        let mut settings = json!({
            "autoInstallPeers": true,
            "dedupePeers": true,
            "linkWorkspacePackages": false,
            "catalog": {"note": doc["catalogs"]["default"]["note"]["specifier"]}
        });
        if let Some(material) = doc["overrides"].get("paint@1.0.0>material") {
            settings["catalog"]["material"] = material.clone();
            settings["overrides"] = json!({"paint@1.0.0>material": "catalog:"});
        }
        WorkspaceConfig::from_pnpm_version(&settings, &"10.33.2".parse().unwrap()).unwrap()
    };
    let [before, after] = [base, installed].map(config);
    let options = ConvergeOptions {
        configuration: Some(&after),
        baseline_configuration: Some(&before),
        no_orphans: strict,
        ..Default::default()
    };
    let result = converge(base, installed, &changes, options).unwrap();
    result
        .validate(ValidateOptions {
            no_orphans: strict,
            ..Default::default()
        })
        .unwrap();
    let second = converge(base, &result, &changes, options).unwrap();
    assert!(second.documents_equal(&result));
    result
}

fn tool_versions(graph: &Value) -> (&str, &str) {
    let tools = &graph["importers"]["projects/tools"]["dependencies"];
    let bundle = tools["bundle"]["version"].as_str().unwrap();
    let record = |name: &str, version: &str| &graph["snapshots"][format!("{name}@{version}")]["dependencies"];
    let reporter = record("reporter", tools["reporter"]["version"].as_str().unwrap());
    let nested = record("bundle", bundle);
    assert_eq!(reporter["runner"], nested["runner"]);
    let runner = record("runner", reporter["runner"].as_str().unwrap());
    (
        bundle,
        record("paint", runner["paint"].as_str().unwrap())["color"]
            .as_str()
            .unwrap(),
    )
}

#[test]
fn an_unrelated_catalog_update_does_not_depend_on_a_detached_reader() {
    let baseline = Lockfile::parse(BASE).unwrap();
    let installed = Lockfile::parse(INSTALLED).unwrap();
    let mut clean = baseline.project().unwrap().clone();
    for section in ["packages", "snapshots"] {
        clean[section]
            .as_object_mut()
            .unwrap()
            .remove("archive@1.0.0");
    }
    let clean = parse(clean);
    for (base, keep_archive) in [(&baseline, true), (&clean, false)] {
        for strict in [false, true] {
            let result = resolve(base, &installed, strict);
            let doc = result.project().unwrap();
            assert_eq!(tool_versions(doc), ("1.0.0", "1.0.0"));
            assert_eq!(
                doc["importers"]["projects/tools"]["dependencies"]["note"]["version"],
                "2.0.0"
            );
            assert_eq!(
                doc["snapshots"].get("archive@1.0.0").is_some(),
                keep_archive && !strict
            );
        }
    }
}

#[test]
fn an_unreachable_release_cannot_certify_a_missing_provider_closure() {
    let mut base = Lockfile::parse(BASE).unwrap().project().unwrap().clone();
    for section in ["packages", "snapshots"] {
        base[section]
            .as_object_mut()
            .unwrap()
            .remove("archive@1.0.0");
    }
    let base = parse(base);
    let mut candidate = Lockfile::parse(INSTALLED)
        .unwrap()
        .project()
        .unwrap()
        .clone();
    candidate["importers"]["projects/cache"]["dependencies"]
        .as_object_mut()
        .unwrap()
        .remove("color");
    // Both retained shapes are composed from actual baseline records. Their
    // only consumer used to be the cache workspace, which removed its color.
    for retained in ["none", "leaf", "closure"] {
        let mut input = candidate.clone();
        if retained == "none" {
            for group in ["packages", "snapshots"] {
                input[group].as_object_mut().unwrap().remove("color@1.0.0");
            }
        } else if retained == "closure" {
            let old = Lockfile::parse(BASE).unwrap();
            let native = old.project().unwrap();
            for key in [
                "archive@1.0.0",
                "runner@1.0.0(color@1.0.0)",
                "paint@1.0.0(color@1.0.0)",
            ] {
                let (package, _) = key.split_once('(').unwrap_or((key, ""));
                input["packages"][package] = native["packages"][package].clone();
                input["snapshots"][key] = native["snapshots"][key].clone();
            }
        }
        let installed = parse(input);
        for strict in [false, true] {
            let result = resolve(&base, &installed, strict);
            assert_eq!(
                tool_versions(result.project().unwrap()),
                ("2.0.0", "2.0.0"),
                "{retained} strict={strict}"
            );
        }
    }
}

#[test]
fn an_orphan_cannot_restore_an_assignment_replaced_by_a_catalog_override() {
    let baseline = Lockfile::parse(include_str!(
        "../../fixtures/catalog-peer-closure/overridden-baseline.yaml"
    ))
    .unwrap();
    let installed = Lockfile::parse(include_str!(
        "../../fixtures/catalog-peer-closure/overridden-installed.yaml"
    ))
    .unwrap();
    let key = "paint@1.0.0(color@1.0.0)";
    for strict in [false, true] {
        let result = resolve(&baseline, &installed, strict);
        let doc = result.project().unwrap();
        // The baseline archive still points to this exact paint instance. Its
        // old material@1 is incompatible with the final workspace override.
        assert_eq!(doc["snapshots"][key]["dependencies"]["material"], "2.0.0");
        assert!(doc["snapshots"].get("archive@1.0.0").is_none());
        assert_eq!(doc["overrides"]["paint@1.0.0>material"], "2.0.0");
    }
}

#[test]
fn replacing_a_parent_keeps_its_reachable_provider_available_to_the_new_reader() {
    let baseline = Lockfile::parse(include_str!(
        "../../fixtures/catalog-peer-closure/rewired-baseline.yaml"
    ))
    .unwrap();
    let installed = Lockfile::parse(include_str!(
        "../../fixtures/catalog-peer-closure/rewired-installed.yaml"
    ))
    .unwrap();
    fn versions(lock: &Lockfile) -> (&str, &str) {
        let doc = lock.project().unwrap();
        let deps = &doc["importers"]["projects/tools"]["dependencies"];
        let record = |name, pin: &Value| {
            &doc["snapshots"][format!("{name}@{}", pin.as_str().unwrap())]["dependencies"]
        };
        let facade = record("facade", &deps["facade"]["version"]);
        let view = record("view", &facade["view"]);
        let worker = record("worker", &view["worker"]);
        let runner = record("runner", &worker["runner"]);
        (
            worker["style"].as_str().unwrap(),
            runner["tone"].as_str().unwrap(),
        )
    }

    // The installed facade reaches tone 1 through style 1. Switching the
    // facade back to style 2 moves that same tone to its baseline reader.
    assert_eq!(versions(&installed), ("1.0.0", "1.0.0"));
    assert_eq!(versions(&baseline), ("2.0.0", "1.0.0"));
    for strict in [false, true] {
        assert_eq!(
            versions(&resolve(&baseline, &installed, strict)),
            versions(&baseline)
        );
    }
}
