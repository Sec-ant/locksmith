use super::{change, lock, parse};
use locksmith::{Lockfile, LockfileError, converge};
use serde_json::{Value, json};

mod installed_evidence;

fn fixture(host: &str, suite: &str, receiver_host: &str, unrelated: &str) -> (Lockfile, Value) {
    let adapter = |host| format!("1.0.0(host@{host})");
    let supplied = adapter(host);
    let received = adapter(receiver_host);
    let reader = format!("1.0.0(adapter@{received})");
    let suite_pin = format!("{suite}(host@{host})");
    let manifest =
        json!({"dependencies":{"host":host,"suite":"^1","adapter":"1","unrelated":"^1"}});
    let declaration =
        |specifier: &str, version: &str| json!({"specifier":specifier,"version":version});
    let importers = json!({".":{},"app":{"dependencies":{
        "host":declaration(host,host),"suite":declaration("^1",&suite_pin),
        "adapter":declaration("1",&supplied),"unrelated":declaration("^1",unrelated)
    }}});
    let mut snapshots = json!({
        format!("host@{host}"):{}, format!("unrelated@{unrelated}"): {},
        format!("adapter@{supplied}"):{"dependencies":{"host":host}},
        format!("reader@{reader}"):{"dependencies":{"adapter":received}},
        format!("suite@{suite_pin}"):{"dependencies":{"adapter":supplied,"reader":reader,"host":host}}
    });
    if host != receiver_host {
        snapshots[format!("host@{receiver_host}")] = json!({});
        snapshots[format!("adapter@{received}")] = json!({"dependencies":{"host":receiver_host}});
    }
    let mut doc = lock(importers, snapshots).project().unwrap().clone();
    doc["packages"]["reader@1.0.0"]["peerDependencies"] = json!({"adapter":"1"});
    doc["packages"]["adapter@1.0.0"]["peerDependencies"] = json!({"host":"*"});
    doc["packages"][format!("suite@{suite}")]["peerDependencies"] = json!({"host":"*"});
    (parse(doc), manifest)
}

#[test]
fn an_installed_root_keeps_its_sibling_peer_assignment_on_repeated_convergence() {
    let (base, before) = fixture("1.0.0", "1.0.0", "1.0.0", "1.0.0");
    let (candidate, after) = fixture("2.0.0", "1.1.0", "2.0.0", "1.1.0");
    let (expected, _) = fixture("2.0.0", "1.1.0", "2.0.0", "1.0.0");
    let changes = [change("app", &before, &after)];
    let out = converge(&base, &candidate, &changes, Default::default()).unwrap();
    out.validate(Default::default()).unwrap();
    assert!(out.documents_equal(&expected), "{}", out.project().unwrap());
    let again = converge(&base, &out, &changes, Default::default()).unwrap();
    assert!(again.documents_equal(&out));
}

#[test]
fn the_installed_root_can_use_a_peer_with_a_shortened_reference_back_to_its_consumer() {
    let with_cycle = |host, suite, unrelated| {
        let (source, manifest) = fixture(host, suite, host, unrelated);
        let mut doc = source.project().unwrap().clone();
        let reader = format!("1.0.0(adapter@1.0.0(host@{host}))");
        let adapter = format!("1.0.0(host@{host})");
        let utility = format!("1.0.0(adapter@{adapter})(host@{host})(reader@1.0.0)");
        doc["packages"]["utility@1.0.0"] = json!({
            "resolution":{"integrity":"sha512-utility"},
            "peerDependencies":{"adapter":"^1","host":"*","reader":"^1"},
            "peerDependenciesMeta":{"reader":{"optional":true}}
        });
        doc["snapshots"][format!("reader@{reader}")]["dependencies"]["utility"] = json!(utility);
        doc["snapshots"][format!("utility@{utility}")] = json!({"dependencies":{"adapter":adapter,"host":host},"optionalDependencies":{"reader":reader}});
        (parse(doc), manifest)
    };
    let (baseline, before) = with_cycle("1.0.0", "1.0.0", "1.0.0");
    let (installed, after) = with_cycle("2.0.0", "1.1.0", "1.1.0");
    let (expected, _) = with_cycle("2.0.0", "1.1.0", "1.0.0");
    let changes = [change("app", &before, &after)];
    let out = converge(&baseline, &installed, &changes, Default::default()).unwrap();
    assert!(out.documents_equal(&expected));
    assert!(
        converge(&baseline, &out, &changes, Default::default())
            .unwrap()
            .documents_equal(&out)
    );
}

#[test]
fn an_installed_release_with_a_stale_sibling_peer_is_not_an_assignment_witness() {
    let (base, before) = fixture("1.0.0", "1.0.0", "1.0.0", "1.0.0");
    let (candidate, after) = fixture("2.0.0", "1.1.0", "1.0.0", "1.1.0");
    let out = converge(
        &base,
        &candidate,
        &[change("app", &before, &after)],
        Default::default(),
    );
    assert!(
        matches!(out, Err(LockfileError::ResolutionRequired { .. })),
        "{out:?}"
    );
}

#[test]
fn an_installed_suite_cannot_replace_the_retained_provider_of_an_aliased_peer() {
    use sha2::{Digest, Sha256};

    let aliased = |host, suite, unrelated| {
        let (lock, manifest) = fixture(host, suite, host, unrelated);
        let mut doc = lock.project().unwrap().clone();
        let previous = format!("suite@{suite}(host@{host})");
        let snapshots = doc["snapshots"].as_object_mut().unwrap();
        let mut record = snapshots.remove(&previous).unwrap();
        record["dependencies"]["compat"] = format!("unrelated@{unrelated}").into();
        let suffix = format!(
            "{:x}",
            Sha256::digest(format!("host@{host})(unrelated@{unrelated}"))
        );
        let reference = format!("{suite}({})", &suffix[..32]);
        snapshots.insert(format!("suite@{reference}"), record);
        doc["importers"]["app"]["dependencies"]["suite"]["version"] = reference.into();
        doc["packages"][format!("suite@{suite}")]["peerDependencies"]["compat"] =
            "npm:unrelated@^1".into();
        (parse(doc), manifest)
    };
    let (base, before) = aliased("1.0.0", "1.0.0", "1.0.0");
    let (compatible, after) = aliased("2.0.0", "1.1.0", "1.0.0");
    let changes = [change("app", &before, &after)];
    assert!(
        converge(&base, &compatible, &changes, Default::default())
            .unwrap()
            .documents_equal(&compatible)
    );
    let (installed, _) = aliased("2.0.0", "1.1.0", "1.1.0");
    installed.validate(Default::default()).unwrap();
    assert!(matches!(
        converge(&base, &installed, &changes, Default::default()),
        Err(LockfileError::ResolutionRequired { .. })
    ));
}

#[test]
fn the_installed_root_keeps_its_v13_direct_peer_selection() {
    let fixture = |host: &str, suite: &str| {
        let manifest = json!({"dependencies":{"host":host,"suite":"^1","adapter":"1.0.0"}});
        let lock = parse(json!({
            "lockfileVersion":"13.0","projects":{".":{},"app":{"dependencies":{
                "host":host,"suite":{"specifier":"^1","version":suite},"adapter":"1.0.0"
            }}},
            "packages":{
                format!("host@{host}"):{"integrity":"sha512-host"},
                "adapter@1.0.0":{"integrity":"sha512-adapter","peerDependencies":{"host":{"specifier":"*","version":host}}},
                "reader@1.0.0":{"integrity":"sha512-reader","peerDependencies":{"adapter":{"specifier":"1","version":"1.0.0"}}},
                format!("suite@{suite}"):{"integrity":format!("sha512-{suite}"),"dependencies":{"adapter":"1.0.0","reader":"1.0.0"},
                    "peerDependencies":{"host":{"specifier":"*","version":host}}}
            }
        }));
        (lock, manifest)
    };
    let (base, before) = fixture("1.0.0", "1.0.0");
    let (installed, after) = fixture("2.0.0", "1.1.0");
    let changes = [change("app", &before, &after)];
    let out = converge(&base, &installed, &changes, Default::default()).unwrap();
    assert!(out.documents_equal(&installed));
    let parsed = Lockfile::parse(&out.to_yaml(Default::default()).unwrap()).unwrap();
    assert!(parsed.documents_equal(&installed));
    assert!(
        converge(&base, &parsed, &changes, Default::default())
            .unwrap()
            .documents_equal(&parsed)
    );
}
