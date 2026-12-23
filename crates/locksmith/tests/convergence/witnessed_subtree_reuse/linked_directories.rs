use super::{ADDED, BASE, ValidateOptions, installed_graph, json, lock, parse, pin};

#[test]
fn a_retained_renderer_can_load_the_same_linked_engine_as_its_suites_ordinary_override() {
    use locksmith::{ConvergeOptions, WorkspaceConfig, converge};
    let graph = |added: bool| {
        let mut projects = json!({".":{},"vendor/a":{},"vendor/b":{},"apps/feature":{},
            "apps/archive":{"dependencies":{"host":pin(BASE,BASE),"engine":pin("link:../../vendor/a","link:../../vendor/a")}},
            "apps/tools":{"dependencies":{"engine":pin("link:../../vendor/b","link:../../vendor/b")}}});
        let mut states = json!({});
        for (id, host, dir) in [("apps/archive", BASE, "a"), ("apps/feature", ADDED, "b")] {
            if id == "apps/feature" && !added {
                continue;
            }
            let renderer = format!("{BASE}(engine@vendor+{dir})");
            let plugin = format!("{BASE}(host@{host})");
            let suite = format!("{plugin}(renderer@{BASE})");
            projects[id]["dependencies"]["suite"] = pin(BASE, &suite);
            if id == "apps/archive" {
                projects[id]["dependencies"]["renderer"] = pin(BASE, &renderer);
            }
            states[format!("host@{host}")] = json!({});
            states[format!("plugin@{plugin}")] = json!({"dependencies":{"host":host}});
            states[format!("renderer@{renderer}")] =
                json!({"dependencies":{"engine":format!("link:vendor/{dir}")}});
            states[format!("suite@{suite}")] = json!({"dependencies":{"engine":"link:vendor/a","plugin":plugin,"renderer":renderer},"transitivePeerDependencies":["host"]});
        }
        let mut doc = lock(projects, states).project().unwrap().clone();
        doc["settings"] =
            json!({"dedupePeers":true,"autoInstallPeers":true,"excludeLinksFromLockfile":false});
        doc["overrides"] = json!({"suite>engine":"link:vendor/a"});
        for (package, peer) in [
            ("suite", "renderer"),
            ("plugin", "host"),
            ("renderer", "engine"),
        ] {
            doc["packages"][format!("{package}@{BASE}")]["peerDependencies"] = json!({peer:"*"});
        }
        parse(doc)
    };
    let target = graph(false);
    let input = graph(true);
    let cfg = WorkspaceConfig::from_pnpm(
        &json!({"dedupePeers":true,"overrides":{"suite>engine":"link:vendor/a"}}),
    )
    .unwrap();
    let (empty, after) = (json!({}), json!({"dependencies":{"suite":BASE}}));
    let a = json!({"name":"engine","version":BASE});
    let b = json!({"name":"engine","version":ADDED});
    let changes = [
        crate::change("apps/feature", &empty, &after),
        crate::change("vendor/a", &a, &a),
        crate::change("vendor/b", &b, &b),
    ];
    let options = ConvergeOptions {
        configuration: Some(&cfg),
        no_orphans: true,
        ..Default::default()
    };
    let output = converge(&target, &input, &changes, options).unwrap();
    for (case, link) in [(&input, "link:vendor/b"), (&output, "link:vendor/a")] {
        case.validate(ValidateOptions {
            no_orphans: true,
            ..Default::default()
        })
        .unwrap();
        let doc = case.project().unwrap();
        let suite = doc["importers"]["apps/feature"]["dependencies"]["suite"]["version"]
            .as_str()
            .unwrap();
        let edges = &doc["snapshots"][format!("suite@{suite}")]["dependencies"];
        assert_eq!(edges["engine"], "link:vendor/a");
        let renderer = edges["renderer"].as_str().unwrap();
        assert_eq!(
            doc["snapshots"][format!("renderer@{renderer}")]["dependencies"]["engine"],
            link
        );
    }
    assert!(
        converge(&target, &output, &changes, options)
            .unwrap()
            .documents_equal(&output)
    );
}

#[test]
fn parent_specific_overrides_keep_distinct_linked_directories_with_the_same_peer_token() {
    let stable_dir = "vendor/adapter(x+y)";
    for feature_dir in [stable_dir, "vendor/adapter(x/y)"] {
        let branch = |added: bool| {
            let mut importers = json!({".":{},"feature":{},(stable_dir):{},(feature_dir):{}});
            let mut snapshots = json!({});
            for (id, dir, host) in [
                ("stable", stable_dir, BASE),
                ("feature", feature_dir, ADDED),
            ] {
                if id == "feature" && !added {
                    continue;
                }
                let parent = format!("{id}-box");
                let outer = format!("{BASE}(host@{host})");
                // pnpm uses '+' for the slash inside the second directory.
                let suite = format!("{BASE}(adapter@vendor+adapter(x+y))(host@{host})");
                let link = format!("link:{dir}");
                importers[id]["dependencies"][&parent] = pin(BASE, &outer);
                snapshots[format!("{parent}@{outer}")] = json!({
                    "dependencies":{"adapter":link,"suite":suite},"transitivePeerDependencies":["host"]
                });
                snapshots[format!("suite@{suite}")] = json!({
                    "dependencies":{"adapter":link,"plugin":outer},"transitivePeerDependencies":["host"]
                });
                snapshots[format!("plugin@{outer}")] = json!({"dependencies":{"host":host}});
                snapshots[format!("host@{host}")] = json!({});
            }
            let mut doc = lock(importers, snapshots).project().unwrap().clone();
            doc["settings"] = json!({"autoInstallPeers":true,"dedupePeers":true,"excludeLinksFromLockfile":false});
            doc["overrides"] = json!({"stable-box>adapter":format!("link:{stable_dir}"),
                "feature-box>adapter":format!("link:{feature_dir}")});
            doc["packages"]["suite@1.0.0"]["peerDependencies"] = json!({"adapter":"*"});
            doc["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"host":"*"});
            doc
        };
        let result = installed_graph(&branch(false), &branch(true));
        let doc = result.project().unwrap();
        for (id, dir) in [("stable", stable_dir), ("feature", feature_dir)] {
            let box_name = format!("{id}-box");
            let outer = doc["importers"][id]["dependencies"][&box_name]["version"]
                .as_str()
                .unwrap();
            let parent = &doc["snapshots"][format!("{box_name}@{outer}")]["dependencies"];
            let suite = parent["suite"].as_str().unwrap();
            let children = &doc["snapshots"][format!("suite@{suite}")]["dependencies"];
            let plugin = children["plugin"].as_str().unwrap();
            let expected_host = if dir == stable_dir { BASE } else { ADDED };
            assert_eq!(
                doc["snapshots"][format!("plugin@{plugin}")]["dependencies"]["host"],
                expected_host
            );
            assert_eq!(parent["adapter"], format!("link:{dir}"));
            assert_eq!(children["adapter"], parent["adapter"]);
        }
    }
}

#[test]
fn merging_two_explicit_linked_peers_requires_each_workspace_to_keep_its_directory() {
    use locksmith::{LockfileError, MergeContext, MergeTarget, WorkspaceConfig, merge};
    use std::collections::BTreeMap;

    let first = "vendor/adapter(x+y)";
    let second = "vendor/adapter(x/y)";
    let mut imports =
        json!({(first):{},(second):{},"tools":{"dependencies":{"host":pin(ADDED, ADDED)}}});
    let mut manifests = BTreeMap::from([
        (first.to_owned(), json!({"name":"adapter","version":BASE})),
        (second.to_owned(), json!({"name":"adapter","version":ADDED})),
        ("tools".to_owned(), json!({"dependencies":{"host":ADDED}})),
    ]);
    let old = "1.0.0(adapter@vendor+adapter(x+y))(host@1.0.0)";
    for (id, prefix) in [(".", ""), ("app", "../")] {
        let link = format!("link:{prefix}{first}");
        imports[id] = json!({"dependencies":{"adapter":pin(&link, &link),"suite":pin(BASE,old),"host":pin(BASE,BASE)}});
        manifests.insert(
            id.to_owned(),
            json!({"dependencies":{"adapter":link,"suite":BASE,"host":ADDED}}),
        );
    }
    let mut doc = lock(
        imports,
        json!({"host@1.0.0":{},"host@2.0.0":{},
        format!("suite@{old}"):{"dependencies":{"host":BASE,"adapter":format!("link:{first}")}}}),
    )
    .project()
    .unwrap()
    .clone();
    doc["settings"] =
        json!({"autoInstallPeers":true,"dedupePeers":true,"excludeLinksFromLockfile":false});
    doc["packages"]["suite@1.0.0"]["peerDependencies"] = json!({"adapter":"*","host":"*"});
    let input = parse(doc);
    let config = WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
    let patches = BTreeMap::new();
    let validate = ValidateOptions {
        no_orphans: true,
        ..Default::default()
    };
    input.validate(validate).unwrap();
    for app_dir in [first, second] {
        manifests.get_mut("app").unwrap()["dependencies"]["adapter"] =
            format!("link:../{app_dir}").into();
        let context = MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&config; 3],
            configuration: &config,
            patches: &patches,
            registry: None,
        };
        let output = merge(&input, &input, &input, Some(&context));
        if app_dir != first {
            // Both explicit host pins demand one flattened key. A single
            // snapshot body cannot load two different adapter directories.
            assert!(
                matches!(output, Err(LockfileError::ResolutionRequired { .. })),
                "{output:?}"
            );
            continue;
        }
        let lock = output.unwrap();
        lock.validate(validate).unwrap();
        let doc = lock.project().unwrap();
        for id in [".", "app"] {
            let suite = doc["importers"][id]["dependencies"]["suite"]["version"]
                .as_str()
                .unwrap();
            let children = &doc["snapshots"][format!("suite@{suite}")]["dependencies"];
            assert_eq!(children["adapter"], format!("link:{first}"));
            assert_eq!(children["host"], ADDED);
        }
        let again = merge(&input, &lock, &lock, Some(&context)).unwrap();
        assert!(again.documents_equal(&lock));
    }
}
