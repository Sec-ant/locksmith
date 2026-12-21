use super::super::change;
use locksmith::{ConvergeOptions, Lockfile, WorkspaceConfig, converge};
use serde_json::{Value, json};

const SDK: &str = "@supabase/supabase-js";
const ADAPTER: &str = "@supabase-labs/y-supabase";

fn source(installed: bool) -> Value {
    let bytes = if installed {
        include_str!("../../fixtures/catalog-sdk-wrapper/installed.yaml")
    } else {
        include_str!("../../fixtures/catalog-sdk-wrapper/base.yaml")
    };
    Lockfile::parse(bytes).unwrap().project().unwrap().clone()
}

fn sdk(lock: &Lockfile, importer: &str) -> (String, String) {
    let doc = lock.project().unwrap();
    let root = &doc["importers"][importer];
    let adapter = root["dependencies"][ADAPTER]["version"].as_str().unwrap();
    let direct = root["devDependencies"][SDK]["version"].as_str().unwrap();
    let nested = doc["snapshots"][format!("{ADAPTER}@{adapter}")]["dependencies"][SDK]
        .as_str()
        .unwrap();
    (direct.to_owned(), nested.to_owned())
}

fn run(old: Value, new: Value, prior: &str, final_spec: &str, other: bool) -> Lockfile {
    let root = json!({"dependencies":{ADAPTER:"0.1.0"},"devDependencies":{SDK:"catalog:"}});
    run_with_roots([old, new], [prior, final_spec], [&root, &root], other)
}

fn run_with_roots(
    [old, new]: [Value; 2],
    [prior, final_spec]: [&str; 2],
    [old_root, new_root]: [&Value; 2],
    other: bool,
) -> Lockfile {
    let config = |range: &str| {
        WorkspaceConfig::from_pnpm_version(
            &json!({"catalog":{SDK:range}}),
            &"11.13.1".parse().unwrap(),
        )
        .unwrap()
    };
    let before = config(prior);
    let after = config(final_spec);
    let stable = json!({"dependencies":{ADAPTER:"0.1.0"},"devDependencies":{SDK:"2.110.9"}});
    let mut changes = vec![change(".", old_root, new_root)];
    if other {
        changes.push(change("legacy", &stable, &stable));
    }
    let base = Lockfile::parse(&old.to_string()).unwrap();
    let installed = Lockfile::parse(&new.to_string()).unwrap();
    let options = ConvergeOptions {
        configuration: Some(&after),
        baseline_configuration: Some(&before),
        no_orphans: true,
        ..Default::default()
    };
    let result = converge(&base, &installed, &changes, options).unwrap();
    assert!(
        converge(&base, &result, &changes, options)
            .unwrap()
            .documents_equal(&result)
    );
    result
}

#[test]
fn an_exact_catalog_upgrade_keeps_the_apps_sdk_shared_with_its_adapter() {
    let new = source(true);
    let reference = new["importers"]["."]["devDependencies"][SDK]["version"]
        .as_str()
        .unwrap()
        .to_owned();
    let result = run(source(false), new, "2.110.9", "2.112.3", false);
    assert_eq!(sdk(&result, "."), (reference.clone(), reference));
}

#[test]
fn moving_the_adapter_between_dependency_groups_keeps_its_sdk_and_its_new_group() {
    let grouped = |installed: bool, group: &str| {
        let mut doc = source(installed);
        let root = &doc["importers"]["."];
        let mut entries = json!({"devDependencies": root["devDependencies"]});
        entries[group][ADAPTER] = root["dependencies"][ADAPTER].clone();
        doc["importers"]["."] = entries;
        let mut manifest = json!({"devDependencies":{SDK:"catalog:"}});
        manifest[group][ADAPTER] = "0.1.0".into();
        (doc, manifest)
    };
    for (prior, target) in [
        ("dependencies", "devDependencies"),
        ("dependencies", "optionalDependencies"),
        ("devDependencies", "dependencies"),
    ] {
        let (baseline, before) = grouped(false, prior);
        let (installed, after) = grouped(true, target);
        let expected = installed["importers"]["."].clone();
        let result = run_with_roots(
            [baseline, installed],
            ["2.110.9", "2.112.3"],
            [&before, &after],
            false,
        );
        let doc = result.project().unwrap();
        assert_eq!(doc["importers"]["."], expected);
        let adapter = expected[target][ADAPTER]["version"].as_str().unwrap();
        assert_eq!(
            doc["snapshots"][format!("{ADAPTER}@{adapter}")]["dependencies"][SDK],
            expected["devDependencies"][SDK]["version"]
        );
    }
}

#[test]
fn a_catalog_range_that_still_accepts_the_previous_sdk_preserves_its_shared_instance() {
    for earlier in ["^2", "2.110.9"] {
        let mut old = source(false);
        let mut new = source(true);
        old["catalogs"]["default"][SDK]["specifier"] = earlier.into();
        new["catalogs"]["default"][SDK]["specifier"] = "^2".into();
        let result = run(old, new, earlier, "^2", false);
        assert_eq!(
            sdk(&result, "."),
            ("2.110.9".to_owned(), "2.110.9".to_owned())
        );
    }
}

#[test]
fn upgrading_one_catalog_consumer_keeps_the_other_importers_older_sdk_instance() {
    let mut old = source(false);
    let mut new = source(true);
    let mut retained = old["importers"]["."].clone();
    retained["devDependencies"][SDK]["specifier"] = "2.110.9".into();
    old["importers"]["legacy"] = retained.clone();
    new["importers"]["legacy"] = retained;
    for section in ["packages", "snapshots"] {
        for (key, value) in old[section].as_object().unwrap() {
            new[section]
                .as_object_mut()
                .unwrap()
                .entry(key)
                .or_insert_with(|| value.clone());
        }
    }
    let selected = new["importers"]["."]["devDependencies"][SDK]["version"]
        .as_str()
        .unwrap()
        .to_owned();
    let result = run(old, new, "2.110.9", "2.112.3", true);
    assert_eq!(sdk(&result, "."), (selected.clone(), selected));
    assert_eq!(
        sdk(&result, "legacy"),
        ("2.110.9".to_owned(), "2.110.9".to_owned())
    );
}

#[test]
fn the_sdk_upgrade_does_not_adopt_an_unrelated_helpers_new_peer_context() {
    let manifest = json!({"dependencies":{"adapter":"1","sdk":"catalog:"}});
    let config = |spec: &str| {
        WorkspaceConfig::from_pnpm_version(
            &json!({"catalog":{"sdk":spec}}),
            &"11.13.1".parse().unwrap(),
        )
        .unwrap()
    };
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use sha2::{Digest, Sha512};
    let tarball = include_bytes!("../../fixtures/catalog-sdk-wrapper/adapter-1.0.0.tgz");
    let integrity = format!("sha512-{}", STANDARD.encode(Sha512::digest(tarball)));
    let published: Value = serde_json::from_str(include_str!(
        "../../fixtures/catalog-sdk-wrapper/adapter-manifest.json"
    ))
    .unwrap();
    let mut registry = locksmith::RegistryMetadata::default();
    registry
        .insert(
            &locksmith::RegistryRequest::Manifest {
                name: "adapter".into(),
                version: "1.0.0".into(),
            },
            published,
            "https://registry.example/",
            false,
        )
        .unwrap();
    for (new_helper_has_trace, sdk_has_trace, final_spec) in [
        (true, false, "2.0.0"),
        (true, true, "2.0.0"),
        (false, false, "2.0.0"),
        (true, false, "latest"),
    ] {
        let make = |new: bool| {
            let v = if new { "2.0.0" } else { "1.0.0" };
            let helper_has_trace = new == new_helper_has_trace;
            let wrapper = if helper_has_trace {
                "1.0.0(trace@1.0.0)"
            } else {
                "1.0.0"
            };
            let helper = if helper_has_trace {
                format!("{v}(trace@1.0.0)")
            } else {
                v.to_owned()
            };
            let sdk = if new && sdk_has_trace {
                "2.0.0(trace@2.0.0)"
            } else {
                v
            };
            let nodes = json!({
                format!("adapter@{wrapper}"):{"dependencies":{"sdk":sdk,"helper":helper}},
                format!("sdk@{sdk}"): {},format!("helper@{helper}"): {}
            });
            let importers = json!({".":{"dependencies":{"adapter":{"specifier":"1","version":wrapper},"sdk":{"specifier":"catalog:","version":sdk}}}});
            let mut doc = super::super::lock(importers, nodes)
                .project()
                .unwrap()
                .clone();
            doc["packages"]["adapter@1.0.0"]["resolution"]["integrity"] = integrity.clone().into();
            doc["catalogs"] =
                json!({"default":{"sdk":{"specifier":if new {final_spec}else{v},"version":v}}});
            if helper_has_trace {
                doc["snapshots"][format!("adapter@{wrapper}")]["transitivePeerDependencies"] =
                    json!(["trace"]);
                doc["packages"]["trace@1.0.0"] = json!({"resolution":{"integrity":"sha512-first"}});
                doc["snapshots"]["trace@1.0.0"] = json!({});
                doc["packages"][format!("helper@{v}")]["peerDependencies"] = json!({"trace":"1"});
                doc["snapshots"][format!("helper@{helper}")]["dependencies"] =
                    json!({"trace":"1.0.0"});
                if sdk_has_trace {
                    doc["packages"]["trace@2.0.0"] =
                        json!({"resolution":{"integrity":"sha512-second"}});
                    doc["snapshots"]["trace@2.0.0"] = json!({});
                    doc["packages"]["sdk@2.0.0"]["peerDependencies"] = json!({"trace":"2"});
                    doc["snapshots"][format!("sdk@{sdk}")]["dependencies"] =
                        json!({"trace":"2.0.0"});
                }
            }
            let lock = super::super::parse(doc);
            lock.validate(Default::default()).unwrap();
            lock
        };
        let base = make(false);
        let native = make(true);
        let before = config("1.0.0");
        let after = config(final_spec);
        let out = converge(
            &base,
            &native,
            &[change(".", &manifest, &manifest)],
            ConvergeOptions {
                configuration: Some(&after),
                baseline_configuration: Some(&before),
                no_orphans: true,
                registry: Some(&registry),
                ..Default::default()
            },
        )
        .unwrap();
        let doc = out.project().unwrap();
        let adapter = doc["importers"]["."]["dependencies"]["adapter"]["version"]
            .as_str()
            .unwrap();
        let old = base.project().unwrap();
        let old_adapter = old["importers"]["."]["dependencies"]["adapter"]["version"]
            .as_str()
            .unwrap();
        assert_eq!(
            doc["snapshots"][format!("adapter@{adapter}")]["dependencies"]["helper"],
            old["snapshots"][format!("adapter@{old_adapter}")]["dependencies"]["helper"]
        );
        assert_eq!(
            doc["importers"]["."]["dependencies"]["sdk"]["version"],
            native.project().unwrap()["importers"]["."]["dependencies"]["sdk"]["version"]
        );
    }
}

#[test]
fn a_hashed_installed_adapter_still_records_the_sdk_provider_that_it_forwards() {
    use sha2::{Digest, Sha256};
    let mut new = source(true);
    let pin = new["importers"]["."]["dependencies"][ADAPTER]["version"]
        .as_str()
        .unwrap()
        .to_owned();
    let (version, context) = pin.split_once('(').unwrap();
    let digest = format!("{:x}", Sha256::digest(context.strip_suffix(')').unwrap()));
    let hashed = format!("{version}({})", &digest[..32]);
    let body = new["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove(&format!("{ADAPTER}@{pin}"))
        .unwrap();
    new["snapshots"][format!("{ADAPTER}@{hashed}")] = body;
    new["importers"]["."]["dependencies"][ADAPTER]["version"] = hashed.into();
    let wanted = new["importers"]["."]["devDependencies"][SDK]["version"]
        .as_str()
        .unwrap()
        .to_owned();
    let out = run(source(false), new, "2.110.9", "2.112.3", false);
    assert_eq!(sdk(&out, "."), (wanted.clone(), wanted));
}

#[test]
fn moving_a_direct_sdk_to_a_named_catalog_needs_its_workspace_declaration() {
    let mut old = source(false);
    old["importers"]["."]["devDependencies"][SDK]["specifier"] = "2.110.9".into();
    old.as_object_mut().unwrap().remove("catalogs");
    let mut new = source(true);
    let entry = new["catalogs"]
        .as_object_mut()
        .unwrap()
        .remove("default")
        .unwrap();
    new["catalogs"]["after"] = entry;
    new["importers"]["."]["devDependencies"][SDK]["specifier"] = "catalog:after".into();
    let expected = new["importers"]["."]["devDependencies"][SDK]["version"]
        .as_str()
        .unwrap()
        .to_owned();
    let before = json!({"dependencies":{ADAPTER:"0.1.0"},"devDependencies":{SDK:"2.110.9"}});
    let after = json!({"dependencies":{ADAPTER:"0.1.0"},"devDependencies":{SDK:"catalog:after"}});
    let changes = [change(".", &before, &after)];
    let base = Lockfile::parse(&old.to_string()).unwrap();
    let installed = Lockfile::parse(&new.to_string()).unwrap();
    let resolve = |settings| {
        let config =
            WorkspaceConfig::from_pnpm_version(&settings, &"11.13.1".parse().unwrap()).unwrap();
        converge(
            &base,
            &installed,
            &changes,
            ConvergeOptions {
                configuration: Some(&config),
                no_orphans: true,
                ..Default::default()
            },
        )
    };
    let error = resolve(json!({})).unwrap_err();
    assert!(
        matches!(error,locksmith::LockfileError::InvalidGraph(issues)
        if issues.iter().any(|issue|issue.path==["importers",".","devDependencies",SDK]
            && issue.message.contains("catalogs/after/")))
    );
    let result = resolve(json!({"catalogs":{"after":{SDK:"2.112.3"}}})).unwrap();
    assert_eq!(sdk(&result, "."), (expected.clone(), expected));
}
