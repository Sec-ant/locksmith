use super::{
    ConvergeOptions, Lockfile, change, converge, json, parse, proxy_registry, proxy_workspace,
};

fn workspace(before: bool, outside: bool) -> Lockfile {
    let agent = if before { "7.1.1" } else { "7.1.3" };
    let https = if before { "7.0.5" } else { "7.0.6" };
    let source = proxy_workspace(before, agent, "8.1.1");
    let mut doc = source.project().unwrap().clone();
    let row = |pin: &str| json!({"dependencies":{"agent-base":pin}});
    let root = |name: &str, v: &str| json!({"dependencies":{(name):{"specifier":v,"version":v}}});
    doc["importers"]["stable"] = root("proxy-agent", "6.4.0");
    if !before {
        doc["importers"]["api"] = root("jsdom", "26.1.0");
        doc["snapshots"]["jsdom@26.1.0"] =
            json!({"dependencies":{"http-proxy-agent":"7.0.2","https-proxy-agent":"7.0.6"}});
    }
    doc["snapshots"][format!("https-proxy-agent@{https}")] = row(agent);
    doc["snapshots"]["proxy-agent@6.4.0"] = json!({"dependencies":{"http-proxy-agent":"7.0.2","https-proxy-agent":https,"agent-base":agent,"socks-proxy-agent":"8.0.4"}});
    doc["snapshots"]["socks-proxy-agent@8.0.4"] = row(agent);
    // The native installs already contain the newer HTTPS implementation through another reader.
    doc["importers"]["archive"] = root("https-proxy-agent", "7.0.6");
    doc["snapshots"]["https-proxy-agent@7.0.6"] = row("7.1.3");
    doc["snapshots"]["agent-base@7.1.3"] = json!({});
    if outside {
        doc["importers"]["other"] = root("https-proxy-agent", "7.0.5");
        doc["snapshots"]["https-proxy-agent@7.0.5"] = row("7.1.1");
        doc["snapshots"]["agent-base@7.1.1"] = proxy_workspace(true, "7.1.1", "8.1.1")
            .project()
            .unwrap()["snapshots"]["agent-base@7.1.1"]
            .clone();
    }
    // The fixture uses published bodies with one integrity for each immutable release.
    let keys: Vec<_> = doc["snapshots"]
        .as_object()
        .unwrap()
        .keys()
        .map(|k| k.split('(').next().unwrap().to_owned())
        .collect();
    for k in keys {
        if doc["packages"].get(&k).is_none() {
            doc["packages"][&k] = json!({"resolution":{"integrity":"sha512-test"}});
        }
    }
    parse(doc)
}

#[test]
fn an_adopted_jsdom_and_a_retained_proxy_share_their_native_agent_classes() {
    let b = json!({});
    let a = json!({"dependencies":{"jsdom":"26.1.0"}});
    let change = [change("api", &b, &a)];
    let registry = proxy_registry();
    for outside in [false, true] {
        let old = workspace(true, outside);
        let installed = workspace(false, outside);
        for metadata in [None, Some(&registry)] {
            let options = ConvergeOptions {
                registry: metadata,
                ..Default::default()
            };
            let result = converge(&old, &installed, &change, options).unwrap_or_else(|e| {
                panic!("outside {outside} metadata {}: {e:?}", metadata.is_some())
            });
            let d = result.project().unwrap();
            let rows = &d["snapshots"];
            let http = &rows["http-proxy-agent@7.0.2"]["dependencies"]["agent-base"];
            let https = rows["jsdom@26.1.0"]["dependencies"]["https-proxy-agent"]
                .as_str()
                .unwrap();
            assert_eq!(
                http,
                &rows[format!("https-proxy-agent@{https}")]["dependencies"]["agent-base"]
            );
            assert_eq!(
                http,
                &rows["proxy-agent@6.4.0"]["dependencies"]["agent-base"]
            );
            assert_eq!(
                http,
                &rows["socks-proxy-agent@8.0.4"]["dependencies"]["agent-base"]
            );
            if outside {
                assert_eq!(
                    d["importers"]["other"],
                    old.project().unwrap()["importers"]["other"]
                );
                assert_eq!(
                    rows["https-proxy-agent@7.0.5"],
                    old.project().unwrap()["snapshots"]["https-proxy-agent@7.0.5"]
                );
            }
            assert!(
                converge(&old, &result, &change, options)
                    .unwrap()
                    .documents_equal(&result)
            );
        }
    }
}

#[test]
fn the_installed_component_cannot_change_a_separate_retained_sdk() {
    let separate = |before: bool| {
        let original = workspace(before, false);
        let mut d = original.project().unwrap().clone();
        d["packages"]["proxy-agent@6.5.0"] = json!({"resolution":{"integrity":"sha512-test"}});
        d["snapshots"]["proxy-agent@6.5.0"] = json!({"dependencies":{"http-proxy-agent":"7.0.2","agent-base":"7.1.3","https-proxy-agent":"7.0.6"}});
        d["importers"]["other"] = json!({"dependencies":{"external-transport":{
            "specifier":"npm:proxy-agent@^6.4.0","version":if before {"proxy-agent@6.4.0"}else{"proxy-agent@6.5.0"}
        }}});
        parse(d)
    };
    let (old, native) = (separate(true), separate(false));
    let registry = proxy_registry();
    let before = json!({});
    let after = json!({"dependencies":{"jsdom":"26.1.0"}});
    let changes = [change("api", &before, &after)];
    for metadata in [None, Some(&registry)] {
        let error = converge(
            &old,
            &native,
            &changes,
            ConvergeOptions {
                registry: metadata,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(
            matches!(error,locksmith::LockfileError::ResolutionRequired{path,..} if path==["snapshots","http-proxy-agent@7.0.2"])
        );
    }
}

#[test]
fn an_adopted_proxy_pair_requires_a_retained_witness_for_its_shared_agent() {
    let [base, installed] = [true, false].map(|before| {
        let mut doc = workspace(before, false).project().unwrap().clone();
        doc["snapshots"]["proxy-agent@6.4.0"]["dependencies"]
            .as_object_mut()
            .unwrap()
            .remove("agent-base");
        parse(doc)
    });
    let before = json!({});
    let after = json!({"dependencies":{"jsdom":"26.1.0"}});
    let registry = proxy_registry();
    let result = converge(
        &base,
        &installed,
        &[change("api", &before, &after)],
        ConvergeOptions {
            registry: Some(&registry),
            ..Default::default()
        },
    );
    assert!(
        matches!(&result, Err(locksmith::LockfileError::ResolutionRequired { path, .. })
        if path == &["snapshots","http-proxy-agent@7.0.2","dependencies","agent-base"]),
        "{result:?}"
    );
}

#[test]
fn a_linked_helper_cannot_certify_an_immutable_proxy_component() {
    let [base, native] = [true, false].map(|before| {
        let mut doc = workspace(before, false).project().unwrap().clone();
        doc["snapshots"]["proxy-agent@6.4.0"]["dependencies"]["helper"] = "link:../helper".into();
        parse(doc)
    });
    let before = json!({});
    let after = json!({"dependencies":{"jsdom":"26.1.0"}});
    let registry = proxy_registry();
    let result = converge(
        &base,
        &native,
        &[change("api", &before, &after)],
        ConvergeOptions {
            registry: Some(&registry),
            ..Default::default()
        },
    );
    assert!(
        matches!(&result, Err(locksmith::LockfileError::ResolutionRequired { path, .. })
        if path == &["snapshots","http-proxy-agent@7.0.2"]),
        "{result:?}"
    );
}
