use super::{change, parse};
use locksmith::{ConvergeOptions, Lockfile, WorkspaceConfig, converge};
use serde_json::{Value, json};

mod boundaries;

fn input(fresh: bool, peer_range: &str, extra_wrapper: bool) -> (Lockfile, Value) {
    let version = if fresh { "1.1.0" } else { "1.0.0" };
    let implementation = format!("{version}(renderer@2.0.0)");
    let wrapper = "1.0.0(renderer@2.0.0)";
    let manifest = json!({"engines":{"node":"^20.9.0 || >=22.0.0"},"devDependencies":{
        "adapter":"1.0.0","tools":version,"renderer":"2.0.0"
    }});
    let mut doc = json!({
        "lockfileVersion":"9.0",
        "importers":{".":{"devDependencies":{
            "adapter":{"specifier":"1.0.0","version":wrapper},
            "tools":{"specifier":version,"version":implementation},
            "renderer":{"specifier":"2.0.0","version":"2.0.0"}
        }}},
        "packages":{
            "adapter@1.0.0":{"resolution":{"integrity":"sha512-adapter"}},
            format!("tools@{version}"):{"resolution":{"integrity":format!("sha512-tools-{version}")},
                "engines":{"node":if fresh {"^18.20.5 || ^20.9.0 || >=22.0.0"}else{"^18.20.4 || ^20.9.0 || >=22.0.0"}},
                "peerDependencies":{"renderer":peer_range},"peerDependenciesMeta":{"renderer":{"optional":true}}},
            "renderer@2.0.0":{"resolution":{"integrity":"sha512-renderer"}}
        },
        "snapshots":{
            format!("adapter@{wrapper}"):{"dependencies":{"tools":implementation},"transitivePeerDependencies":["renderer"]},
            format!("tools@{implementation}"):{"dependencies":{"adapter":wrapper},"optionalDependencies":{"renderer":"2.0.0"}},
            "renderer@2.0.0":{}
        }
    });
    if extra_wrapper {
        doc["importers"]["other"] = json!({"dependencies":{
            "adapter":{"specifier":"1.0.0","version":wrapper}
        }});
    }
    (parse(doc), manifest)
}

fn resolved(
    baseline: &Lockfile,
    candidate: &Lockfile,
    before: &Value,
    after: &Value,
    prune: bool,
) -> Result<Lockfile, locksmith::LockfileError> {
    let options = ConvergeOptions {
        configuration: Some(&WorkspaceConfig::default()),
        no_orphans: prune,
        ..Default::default()
    };
    converge(baseline, candidate, &[change(".", before, after)], options)
}

#[test]
fn an_exact_upgrade_keeps_the_root_and_its_wrapper_on_the_same_implementation() {
    let (baseline, before) = input(false, "^1", false);
    let (candidate, after) = input(true, "^1 || ^2", false);
    for prune in [false, true] {
        let result = resolved(&baseline, &candidate, &before, &after, prune).unwrap();
        let doc = result.project().unwrap();
        let root = &doc["importers"]["."]["devDependencies"];
        let wrapper = format!("adapter@{}", root["adapter"]["version"].as_str().unwrap());
        let implementation = root["tools"]["version"].as_str().unwrap();
        assert_eq!(
            doc["snapshots"][&wrapper]["dependencies"]["tools"],
            implementation
        );
        assert_eq!(
            doc["snapshots"][format!("tools@{implementation}")]["dependencies"]["adapter"],
            root["adapter"]["version"]
        );
        let again = resolved(&baseline, &result, &before, &after, prune).unwrap();
        assert!(result.documents_equal(&again));
    }
}

#[test]
fn a_separately_installed_wrapper_cannot_take_another_projects_exact_upgrade() {
    let (baseline, before) = input(false, "^1", true);
    let (candidate, after) = input(true, "^1 || ^2", true);
    assert!(resolved(&baseline, &candidate, &before, &after, false).is_err());
}

#[test]
fn a_second_project_pinning_the_old_implementation_keeps_its_own_cycle_constraint() {
    let (baseline, before) = input(false, "^1", false);
    let (candidate, after) = input(true, "^1 || ^2", false);
    let [mut old, mut installed] = [&baseline, &candidate].map(|l| l.project().unwrap().clone());
    let old_key = "tools@1.0.0(renderer@2.0.0)";
    installed["packages"]["tools@1.0.0"] = old["packages"]["tools@1.0.0"].clone();
    installed["snapshots"][old_key] = old["snapshots"][old_key].clone();
    for doc in [&mut old, &mut installed] {
        doc["importers"]["legacy"] = json!({"dependencies":{
            "tools":{"specifier":"1.0.0","version":"1.0.0(renderer@2.0.0)"}
        }});
    }
    let old = parse(old);
    let installed = parse(installed);
    assert!(resolved(&old, &installed, &before, &after, false).is_err());
}

#[test]
fn a_rebound_cycle_cannot_witness_an_incompatible_installed_peer() {
    let (baseline, before) = input(false, "^2", false);
    let (candidate, after) = input(true, "^1", false);
    let out = resolved(&baseline, &candidate, &before, &after, false);
    if let Ok(out) = out {
        let doc = out.project().unwrap();
        assert_eq!(
            doc["snapshots"]["adapter@1.0.0(renderer@2.0.0)"]["dependencies"]["tools"],
            "1.0.0(renderer@2.0.0)"
        );
    }
}
