use super::{Instances, Selection};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[test]
fn a_local_column_must_still_distinguish_the_variants_after_deploy() {
    for (left, right, use_path) in [
        ("file:packages/a", "file:packages/b", true),
        ("link:packages/a", "file:packages/a", false),
        ("link:./packages/a", "lib@file:packages/b/../a", false),
        ("file:packages/Lib", "file:packages/lib", false),
        ("file:packages/a", "file:/repo/packages/a", false),
        ("file:C:/repo/packages/lib", "file:packages/lib", false),
        (r"link:c:\repo\lib", "file:C:/repo/./Lib", false),
        ("file:C:/repo/a", "file:C:/repo/b", true),
        ("file:C:lib", "file:lib", false),
        ("file:C:lib", "1.0.0", true),
        (r"link:\\server\share\lib", "file:lib", false),
    ] {
        let mut graph = Instances::default();
        let mut providers = vec![BTreeMap::new(); 2];
        let mut consumers = Vec::new();
        for (i, path) in [left, right].into_iter().enumerate() {
            providers.push(BTreeMap::from([("adapter".into(), i)]));
            consumers.push(json!({"peerDependencies":{
                "lib":{"version":path}, "adapter":{"version":"1.0.0"}
            }}));
        }
        graph.add_package(
            "adapter@1.0.0",
            "adapter@1.0.0",
            ["1.0.0", "2.0.0"]
                .map(|v| json!({"peerDependencies":{"base":{"version":v}}}))
                .into(),
        );
        graph.add_package("app@1.0.0", "app@1.0.0", consumers);
        graph.add_projects(Default::default());
        let wanted = Selection {
            children: vec![],
            providers,
        };
        let labels = graph.discriminators(&wanted, &Default::default()).unwrap();
        for (i, path) in [left, right].into_iter().enumerate() {
            let expected = if use_path {
                json!({"lib":path})
            } else {
                json!({"adapter":{"version":"1.0.0","with":labels[i]}})
            };
            assert_eq!(labels[2 + i].as_ref(), Some(&expected), "{left} vs {right}");
        }
    }
}

#[test]
fn a_cycle_cannot_win_a_tie_between_distinguishing_providers() {
    let mut graph = Instances::default();
    let mut providers = vec![BTreeMap::new(); 4];
    for key in ["c@1", "b@1"] {
        graph.add_package(
            key,
            key,
            ["1", "2"]
                .map(|v| json!({"peerDependencies":{"base":{"version":v}}}))
                .into(),
        );
    }
    let cyclic = ["1", "2"].map(|base| {
        providers.push(BTreeMap::from([("app".into(), providers.len() + 2)]));
        json!({"peerDependencies":{"base":{"version":base}, "app":{"version":"1"}}})
    });
    graph.add_package("a@1", "a@1", cyclic.into());
    let rows = [0, 1].map(|i| {
        // All three peers are named by base in the first round. The edge
        // to a closes a cycle, and b comes before c only in name order.
        providers.push(BTreeMap::from([
            ("a".into(), 4 + i),
            ("b".into(), 2 + i),
            ("c".into(), i),
        ]));
        json!({"peerDependencies":{
            "c":{"version":"1"}, "a":{"version":"1"}, "b":{"version":"1"}
        }})
    });
    graph.add_package("app@1", "app@1", rows.into());
    graph.add_projects(Default::default());
    let wanted = Selection {
        children: vec![],
        providers,
    };
    let labels = graph.discriminators(&wanted, &Default::default()).unwrap();
    for (i, base) in ["1", "2"].into_iter().enumerate() {
        assert_eq!(
            labels[6 + i],
            Some(json!({"b":{"version":"1","with":{"base":base}}}))
        );
    }
}

#[test]
fn selector_budgets_count_the_final_expansion() {
    // The writer's 32-reference boundary is independent of the input
    // parser's YAML nesting limit.
    let mut graph = Instances::default();
    let mut wanted = Selection {
        children: vec![],
        providers: vec![],
    };
    for layer in 0..32 {
        let package = format!("p{layer}@1.0.0");
        let peers = [0, 1].map(|i| {
            let (name, v) = if layer == 0 {
                wanted.providers.push(BTreeMap::new());
                ("base".into(), ["1.0.0", "2.0.0"][i])
            } else {
                let previous = format!("p{}", layer - 1);
                wanted
                    .providers
                    .push(BTreeMap::from([(previous.clone(), 2 * (layer - 1) + i)]));
                (previous, "1.0.0")
            };
            json!({"peerDependencies":{name:{"version":v}}})
        });
        graph.add_package(&package, &package, peers.into());
    }
    graph.add_projects(Default::default());
    let labels = graph.discriminators(&wanted, &Default::default()).unwrap();
    let mut last = labels.last().unwrap().as_ref().unwrap();
    for layer in (0..31).rev() {
        last = &last[format!("p{layer}")]["with"];
    }
    assert_eq!(last, &json!({"base":"2.0.0"}));

    // A missing optional peer on one side forces the original expansion.
    let mut graph = Instances::default();
    let mut peers = json!({});
    for i in 0..4096 {
        peers[format!("peer{i}")] = json!({"version":"1.0.0"});
    }
    graph.add_package(
        "lib@1",
        "lib@1",
        vec![json!({"peerDependencies":peers}), json!({})],
    );
    graph.add_projects(Default::default());
    let wanted = Selection {
        children: vec![],
        providers: vec![BTreeMap::new(); 2],
    };
    let labels = graph.discriminators(&wanted, &Default::default()).unwrap();
    assert_eq!(
        labels[0].as_ref().and_then(Value::as_object).unwrap().len(),
        4096
    );
    assert_eq!(labels[1], Some(json!({})));
    graph.nodes[0].1["peerDependencies"]["extra"] = json!({"version":"1.0.0"});
    assert!(graph.discriminators(&wanted, &Default::default()).is_err());
}
