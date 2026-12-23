use super::{change, parse};
use locksmith::{ConvergeOptions, Lockfile, WorkspaceConfig, converge};
use serde_json::{Value, json};

mod boundaries;

fn input(fresh: bool, peer_range: &str, extra_wrapper: bool) -> (Lockfile, Value) {
    input_with_renderer(fresh, peer_range, extra_wrapper, "2.0.0")
}

fn input_with_renderer(
    fresh: bool,
    peer_range: &str,
    extra_wrapper: bool,
    renderer: &str,
) -> (Lockfile, Value) {
    let version = if fresh { "1.1.0" } else { "1.0.0" };
    let implementation = format!("{version}(renderer@{renderer})");
    let wrapper = format!("1.0.0(renderer@{renderer})");
    let manifest = json!({"engines":{"node":"^20.9.0 || >=22.0.0"},"devDependencies":{
        "adapter":"1.0.0","tools":version,"renderer":renderer
    }});
    let mut doc = json!({
        "lockfileVersion":"9.0",
        "importers":{".":{"devDependencies":{
            "adapter":{"specifier":"1.0.0","version":wrapper},
            "tools":{"specifier":version,"version":implementation},
            "renderer":{"specifier":renderer,"version":renderer}
        }}},
        "packages":{
            "adapter@1.0.0":{"resolution":{"integrity":"sha512-adapter"}},
            format!("tools@{version}"):{"resolution":{"integrity":format!("sha512-tools-{version}")},
                "engines":{"node":if fresh {"^18.20.5 || ^20.9.0 || >=22.0.0"}else{"^18.20.4 || ^20.9.0 || >=22.0.0"}},
                "peerDependencies":{"renderer":peer_range},"peerDependenciesMeta":{"renderer":{"optional":true}}},
            format!("renderer@{renderer}"):{"resolution":{"integrity":"sha512-renderer"}}
        },
        "snapshots":{
            format!("adapter@{wrapper}"):{"dependencies":{"tools":implementation},"transitivePeerDependencies":["renderer"]},
            format!("tools@{implementation}"):{"dependencies":{"adapter":wrapper},"optionalDependencies":{"renderer":renderer}},
            format!("renderer@{renderer}"):{}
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
fn a_wide_peer_range_can_reuse_the_same_prerelease_as_an_ordinary_range() {
    let renderer = "2.0.0-rc.1";
    let config =
        WorkspaceConfig::from_pnpm_version(&json!({}), &"12.30.1".parse().unwrap()).unwrap();
    let (baseline, before) = input_with_renderer(false, "^1", false, renderer);
    for range in [">=2.0.0 <3.0.0", ">=2.0.0 <2.0.9007199254740991"] {
        let (candidate, after) = input_with_renderer(true, range, false, renderer);
        let result = converge(
            &baseline,
            &candidate,
            &[change(".", &before, &after)],
            ConvergeOptions {
                configuration: Some(&config),
                ..Default::default()
            },
        )
        .unwrap();
        let doc = result.project().unwrap();
        let root = &doc["importers"]["."]["devDependencies"];
        let adapter = format!("adapter@{}", root["adapter"]["version"].as_str().unwrap());
        assert_eq!(
            doc["snapshots"][adapter]["dependencies"]["tools"], root["tools"]["version"],
            "{range}"
        );
        let report = locksmith::inspect(&result, &config.peer_rules, None).unwrap();
        assert!(
            report
                .peers
                .iter()
                .any(|group| group.requirement.peer == "renderer"
                    && group.requirement.status == locksmith::PeerStatus::OutOfRange)
        );
    }
}

#[test]
fn a_wide_explicit_prerelease_bound_rejects_earlier_peer_instances() {
    let renderer = "2.0.0-rc.1";
    let config =
        WorkspaceConfig::from_pnpm_version(&json!({}), &"12.30.1".parse().unwrap()).unwrap();
    let (baseline, before) = input_with_renderer(false, "^1", false, renderer);
    for space in [" ", "\u{feff}"] {
        let range = format!(">=2.0.0-rc.2{space}<2.0.9007199254740991");
        let (candidate, after) = input_with_renderer(true, &range, false, renderer);
        let result = converge(
            &baseline,
            &candidate,
            &[change(".", &before, &after)],
            ConvergeOptions {
                configuration: Some(&config),
                ..Default::default()
            },
        );
        assert!(
            matches!(result, Err(locksmith::LockfileError::Conflicts(_))),
            "{range:?}"
        );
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
