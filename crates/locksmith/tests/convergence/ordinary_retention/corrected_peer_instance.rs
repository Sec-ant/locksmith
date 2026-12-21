mod owners;

use super::{change, parse};
use locksmith::{ConvergeOptions, Lockfile, WorkspaceConfig, converge};
use serde_json::json;

mod eligibility;

const OLD: &str = "1.1.0(transport@1.0.0(runtime@2.0.0))";
const RENAMED: &str = "1.1.0(transport@1.0.0(runtime@1.0.0))";
const INSTALLED: &str = "1.2.0(transport@1.0.0(runtime@2.0.0))";

fn documents(anchor: bool, renamed: bool, local: bool) -> [Lockfile; 2] {
    [false,true].map(|fresh| {
        let old = if fresh && renamed { RENAMED } else { OLD };
        let side = if fresh {"1.0.1"} else {"1.0.0"};
        let root = json!({"specifier":"1.0.0","version":"1.0.0"});
        let mut doc=json!({
            "lockfileVersion":"9.0",
            "importers":{".":{},"stable":{"dependencies":{"parent":root}},"added":{},
                "other":{"dependencies":{"nightly":root}},"pinned":{}},
            "packages":{
                "parent@1.0.0":{"resolution":{"integrity":"sha512-parent"}},
                "nightly@1.0.0":{"resolution":{"integrity":"sha512-nightly"}},
                "transport@1.0.0":{"resolution":{"integrity":"sha512-transport"},"peerDependencies":{"runtime":">=1"},"peerDependenciesMeta":{"runtime":{"optional":true}}},
                format!("side@{side}"): {"resolution":{"integrity":format!("sha512-side-{side}")}}
            },
            "snapshots":{
                "parent@1.0.0":{"dependencies":{"helper":if fresh {INSTALLED} else {OLD},"side":side,"runtime":"1.0.0","transport":"1.0.0(runtime@1.0.0)"}},
                "nightly@1.0.0":{"dependencies":{"helper":old}},
                format!("side@{side}"):{}
            }
        });
        if fresh {doc["importers"]["added"]=json!({"dependencies":{"parent":root}});}
        if anchor {doc["importers"]["pinned"]=json!({"dependencies":{"new-helper":{"specifier":"npm:helper@1.2.0","version":format!("helper@{INSTALLED}")}}});}
        for (version,reference,runtime) in [("1.1.0",old,"1.0.0"),("1.2.0",INSTALLED,"2.0.0")] {
            doc["packages"][format!("helper@{version}")]=json!({"resolution":{"integrity":format!("sha512-helper-{version}")},"peerDependencies":{"transport":"^1"},"peerDependenciesMeta":{"transport":{"optional":true}}});
            doc["packages"][format!("runtime@{runtime}")]=json!({"resolution":{"integrity":format!("sha512-runtime-{runtime}")}});
            doc["snapshots"][format!("runtime@{runtime}")]=json!({});
            let t=format!("1.0.0(runtime@{runtime})");
            doc["snapshots"][format!("transport@{t}")]=json!({"optionalDependencies":{"runtime":runtime}});
            let mut body=json!({"optionalDependencies":{"transport":t}});
            if local {body["dependencies"]=json!({"runtime":runtime});}
            doc["snapshots"][format!("helper@{reference}")]=body;
        }
        parse(doc)
    })
}

fn project(a: &Lockfile, b: &Lockfile, prune: bool) -> Result<Lockfile, locksmith::LockfileError> {
    let old = json!({});
    let new = json!({"dependencies":{"parent":"1.0.0"}});
    let config = WorkspaceConfig::default();
    converge(
        a,
        b,
        &[change("added", &old, &new)],
        ConvergeOptions {
            no_orphans: prune,
            configuration: Some(&config),
            ..ConvergeOptions::default()
        },
    )
}

#[test]
fn retained_parent_uses_the_correctly_named_installed_child_and_restores_its_ordinary_sibling() {
    let [a, b] = documents(true, true, true);
    for prune in [false, true] {
        let result = project(&a, &b, prune).unwrap();
        let doc = result.project().unwrap();
        let body = &doc["snapshots"]["parent@1.0.0"]["dependencies"];
        assert_eq!(body["side"], "1.0.0");
        assert_eq!(body["helper"], INSTALLED);
        let inner = &doc["snapshots"][format!("helper@{INSTALLED}")];
        let raw = inner["optionalDependencies"]["transport"].as_str().unwrap();
        assert_eq!(
            doc["snapshots"][format!("transport@{raw}")]["optionalDependencies"]["runtime"],
            inner["dependencies"]["runtime"]
        );
        assert_ne!(inner["dependencies"]["runtime"], body["runtime"]);
        assert_eq!(
            doc["snapshots"]["nightly@1.0.0"]["dependencies"]["helper"],
            RENAMED
        );
        assert!(doc["snapshots"].get(format!("helper@{OLD}")).is_none());
        assert!(
            project(&a, &result, prune)
                .unwrap()
                .documents_equal(&result)
        );
    }
}

#[test]
fn incomplete_sources_do_not_authorize_a_different_concrete_peer() {
    for facts in [
        (false, true, true),
        (true, false, true),
        (true, true, false),
    ] {
        let [a, b] = documents(facts.0, facts.1, facts.2);
        assert!(project(&a, &b, false).is_err(), "witnesses={facts:?}");
    }
}

#[test]
fn an_unwitnessed_old_consumer_cannot_be_retargeted() {
    let [base, native] = documents(true, true, true);
    let mut doc = native.project().unwrap().clone();
    // The same source parent now selects the new release. It cannot witness
    // the corrected identity of the old release for the retained branch.
    doc["snapshots"]["nightly@1.0.0"]["dependencies"]["helper"] = json!(INSTALLED);
    assert!(project(&base, &parse(doc), false).is_err());
}

#[test]
fn a_direct_alias_keeps_its_older_release_with_the_recorded_concrete_provider() {
    let [base, native] = documents(true, true, true);
    let with_alias = |lock: &Lockfile, reference: &str| {
        let mut doc = lock.project().unwrap().clone();
        doc["importers"]["other"]["dependencies"]["legacy-helper"] = json!({
            "specifier":"npm:helper@1.1.0","version":format!("helper@{reference}")
        });
        parse(doc)
    };
    let baseline = with_alias(&base, OLD);
    let installed = with_alias(&native, RENAMED);
    for prune in [false, true] {
        let result = project(&baseline, &installed, prune).unwrap();
        assert_eq!(
            result.project().unwrap()["importers"]["other"]["dependencies"]["legacy-helper"],
            installed.project().unwrap()["importers"]["other"]["dependencies"]["legacy-helper"]
        );
        assert!(
            project(&baseline, &result, prune)
                .unwrap()
                .documents_equal(&result)
        );
    }
}

#[test]
fn a_recorded_old_identity_with_a_different_provider_cannot_be_renamed() {
    let [base, native] = documents(true, true, true);
    let mut doc = native.project().unwrap().clone();
    // The alias uses the original identity while the nightly package uses
    // the other transport and runtime at the same release.
    doc["snapshots"][format!("helper@{OLD}")] =
        doc["snapshots"][format!("helper@{INSTALLED}")].clone();
    doc["importers"]["other"]["dependencies"]["legacy-helper"] = json!({
        "specifier":"npm:helper@1.1.0","version":format!("helper@{OLD}")
    });
    assert!(project(&base, &parse(doc), false).is_err());
}
