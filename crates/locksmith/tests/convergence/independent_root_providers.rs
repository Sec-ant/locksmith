use super::{change, lock, parse};
use locksmith::{Lockfile, converge};
use serde_json::json;

mod inherited_evidence;
mod nested_importer_alias;
mod peer_cycle;
mod shared_root_children;

fn workspace(host: &str, leaf: &str) -> Lockfile {
    let pin = |spec: &str, raw: &str| json!({"specifier":spec,"version":raw});
    let host_pin = |renderer: u8| format!("{host}(renderer@{renderer}.0.0)");
    let adapter = |renderer: u8| format!("1.0.0(host@{})", host_pin(renderer));
    let kit = format!(
        "1.0.0(left-adapter@{})(right-adapter@{})",
        adapter(2),
        adapter(3)
    );
    let mut importers = json!({
        ".":{"dependencies":{"host":pin(host,&host_pin(1)),"renderer":pin("1","1.0.0")}},
        "app":{"dependencies":{"kit":pin("1",&kit)}}
    });
    let mut snapshots = json!({
        format!("kit@{kit}"):{"dependencies":{"left-adapter":adapter(2),"right-adapter":adapter(3),"leaf":leaf}},
        format!("leaf@{leaf}"):{},"renderer@1.0.0":{},
        format!("host@{}",host_pin(1)):{"dependencies":{"renderer":"1.0.0"}}
    });
    for (id, n, r) in [("left", "left-adapter", 2), ("right", "right-adapter", 3)] {
        let renderer = format!("{r}.0.0");
        importers[id] = json!({"dependencies":{"host":pin("*",&host_pin(r)),"renderer":pin(&renderer,&renderer),n:pin("1",&adapter(r))}});
        snapshots[format!("{n}@{}", adapter(r))] = json!({"dependencies":{"host":host_pin(r)}});
        snapshots[format!("host@{}", host_pin(r))] = json!({"dependencies":{"renderer":renderer}});
        snapshots[format!("renderer@{renderer}")] = json!({});
    }
    let mut doc = lock(importers, snapshots).project().unwrap().clone();
    doc["packages"]["kit@1.0.0"]["peerDependencies"] =
        json!({"left-adapter":"1","right-adapter":"1"});
    doc["packages"][format!("host@{host}")]["peerDependencies"] = json!({"renderer":"*"});
    for n in ["left-adapter", "right-adapter"] {
        doc["packages"][format!("{n}@1.0.0")]["peerDependencies"] = json!({"host":"*"});
    }
    parse(doc)
}

#[test]
fn changing_the_workspace_host_preserves_two_independently_supplied_nested_renderers() {
    let base = workspace("1.0.0", "1.0.0");
    let donor = workspace("2.0.0", "1.1.0");
    let manifest = |host| json!({"dependencies":{"host":host,"renderer":"1"}});
    let (before, after) = (manifest("1.0.0"), manifest("2.0.0"));
    let changes = [change(".", &before, &after)];
    let out = converge(&base, &donor, &changes, Default::default()).unwrap();
    out.validate(Default::default()).unwrap();
    let doc = out.project().unwrap();
    let kit = doc["importers"]["app"]["dependencies"]["kit"]["version"]
        .as_str()
        .unwrap();
    let deps = &doc["snapshots"][format!("kit@{kit}")]["dependencies"];
    for (n, renderer) in [("left-adapter", "2.0.0"), ("right-adapter", "3.0.0")] {
        let a = deps[n].as_str().unwrap();
        let h = doc["snapshots"][format!("{n}@{a}")]["dependencies"]["host"]
            .as_str()
            .unwrap();
        assert_eq!(
            doc["snapshots"][format!("host@{h}")]["dependencies"]["renderer"],
            renderer
        );
    }
    assert_eq!(deps["leaf"], "1.0.0");
    let again = converge(&base, &out, &changes, Default::default()).unwrap();
    assert!(out.documents_equal(&again));
}

#[test]
fn an_indirect_provider_change_cannot_use_other_aliases_as_the_direct_kits_witness() {
    let baseline = workspace("1.0.0", "1.0.0");
    let third = workspace("3.0.0", "1.0.0");
    let with_aliases = |lock: &Lockfile| {
        let mut doc = lock.project().unwrap().clone();
        for (alias, source) in [("legacy", &baseline), ("preview", &third)] {
            let other = source.project().unwrap();
            let kit = other["importers"]["app"]["dependencies"]["kit"]["version"]
                .as_str()
                .unwrap();
            doc["importers"]["app"]["dependencies"][alias] =
                json!({"specifier":"npm:kit@1","version":format!("kit@{kit}")});
            for section in ["packages", "snapshots"] {
                for (key, record) in other[section].as_object().unwrap() {
                    doc[section]
                        .as_object_mut()
                        .unwrap()
                        .entry(key.clone())
                        .or_insert_with(|| record.clone());
                }
            }
        }
        parse(doc)
    };
    let base = with_aliases(&baseline);
    let mut next = workspace("2.0.0", "1.1.0").project().unwrap().clone();
    // The direct kit now installs a different package under the name leaf.
    // Two aliases still contain the original package under independent hosts.
    let pin = next["importers"]["app"]["dependencies"]["kit"]["version"]
        .as_str()
        .unwrap();
    let kit = format!("kit@{pin}");
    for section in ["packages", "snapshots"] {
        let records = next[section].as_object_mut().unwrap();
        let leaf = records.remove("leaf@1.1.0").unwrap();
        records.insert("replacement@1.1.0".into(), leaf);
    }
    next["snapshots"][kit]["dependencies"]["leaf"] = "replacement@1.1.0".into();
    let installed = with_aliases(&parse(next));
    let root = |host| json!({"dependencies":{"host":host,"renderer":"1"}});
    let before = root("1.0.0");
    let after = root("2.0.0");
    let output = converge(
        &base,
        &installed,
        &[change(".", &before, &after)],
        Default::default(),
    )
    .unwrap();
    output.validate(Default::default()).unwrap();
    let doc = output.project().unwrap();
    assert_eq!(
        doc["importers"]["."],
        installed.project().unwrap()["importers"]["."]
    );
    assert_eq!(
        doc["importers"]["app"],
        base.project().unwrap()["importers"]["app"]
    );
    let kit = doc["importers"]["app"]["dependencies"]["kit"]["version"]
        .as_str()
        .unwrap();
    assert_eq!(
        doc["snapshots"][format!("kit@{kit}")]["dependencies"]["leaf"],
        "1.0.0"
    );
}

#[test]
fn v13_rebinds_a_nested_host_without_changing_its_private_renderer_or_ordinary_leaf() {
    let make = |host: &str, leaf: &str| {
        parse(json!({
            "lockfileVersion":"13.0",
            "projects":{
                ".":{"dependencies":{"host":host,"renderer":"1.0.0"}},
                "app":{"dependencies":{"kit":"1.0.0"}}
            },
            "packages":{
                "renderer@1.0.0":{"integrity":"sha512-one"},
                "renderer@2.0.0":{"integrity":"sha512-two"},
                format!("leaf@{leaf}"):{"integrity":format!("sha512-leaf-{leaf}")},
                "theme@file:assets/theme(workspace).tgz":{"version":"1.0.0","integrity":"sha512-theme",
                    "resolution":{"tarball":"file:assets/theme(workspace).tgz"}},
                format!("host@{host}"):{"integrity":format!("sha512-host-{host}"),"peerDependencies":{"renderer":"*"},"snapshots":[
                    {"peerDependencies":{"renderer":{"version":"1.0.0"}}},
                    {"peerDependencies":{"renderer":{"version":"2.0.0"}}}
                ]},
                "adapter@1.0.0":{"integrity":"sha512-adapter","peerDependencies":{
                    "host":{"specifier":"*","version":host,"with":{"renderer":"2.0.0"}}}},
                "shim@1.0.0":{"integrity":"sha512-shim","peerDependencies":{"adapter":{"specifier":"1","version":"1.0.0"}}},
                "kit@1.0.0":{"integrity":"sha512-kit","dependencies":{"leaf":leaf,"renderer":"2.0.0","shim":"1.0.0",
                    "theme":"file:assets/theme(workspace).tgz"},
                    "peerDependencies":{"adapter":{"version":"1.0.0","below":true}}}
            }
        }))
    };
    let root = |v| json!({"dependencies":{"host":v,"renderer":"1.0.0"}});
    let (before, after) = (root("1.0.0"), root("2.0.0"));
    let edits = [change(".", &before, &after)];
    let base = make("1.0.0", "1.0.0");
    let out = converge(&base, &make("2.0.0", "1.1.0"), &edits, Default::default()).unwrap();
    let expected = make("2.0.0", "1.0.0");
    let parsed = Lockfile::parse(&out.to_yaml(Default::default()).unwrap()).unwrap();
    assert!(out.documents_equal(&expected));
    assert!(out.documents_equal(&parsed));
    let second = converge(&base, &parsed, &edits, Default::default()).unwrap();
    assert_eq!(
        second.to_yaml(Default::default()).unwrap(),
        parsed.to_yaml(Default::default()).unwrap()
    );
    assert!(second.documents_equal(&parsed));
}

#[test]
fn v13_writes_only_the_child_reached_by_the_shared_reader() {
    let make = |installed| {
        let stable = if installed { "1.2.0" } else { "1.0.0" };
        let floating = if installed { "1.1.0" } else { "1.2.0" };
        let reader = |engine, child| {
            json!({
                "peerDependencies":{"engine":{"version":engine}}, "dependencies":{"child":child}
            })
        };
        let child = |engine, version| {
            json!({
                "integrity":format!("sha512-child-{version}"),
                "peerDependencies":{"engine":{"specifier":"^1","version":engine}}
            })
        };
        let mut doc = json!({
            "lockfileVersion":"13.0",
            "projects":{
                ".":{},
                "stable":{"dependencies":{"engine":stable,"reader":"1.0.0"}},
                "new":{"dependencies":{"engine":{"specifier":"^1","version":floating}}}
            },
            "packages":{
                format!("engine@{stable}"):{"integrity":format!("sha512-engine-{stable}")},
                format!("engine@{floating}"):{"integrity":format!("sha512-engine-{floating}")},
                "child@1.0.0":child(stable, "1.0.0"),
                "reader@1.0.0":{"integrity":"sha512-reader","peerDependencies":{"engine":"^1"},
                    "snapshots":[reader(stable, "1.0.0")]}
            }
        });
        if installed {
            doc["projects"]["new"]["dependencies"]["reader"] = "1.0.0".into();
            doc["packages"]["child@2.0.0"] = child(floating, "2.0.0");
            doc["packages"]["reader@1.0.0"]["snapshots"] =
                json!([reader(floating, "2.0.0"), reader(stable, "1.0.0")]);
        }
        parse(doc)
    };
    let config = locksmith::WorkspaceConfig::from_pnpm_version(
        &json!({"dedupePeers":true,"lockfile":{"format":"v13"}}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    let before = json!({"dependencies":{"engine":"1.0.0","reader":"1.0.0"}});
    let after = json!({"dependencies":{"engine":"1.2.0","reader":"1.0.0"}});
    let added = json!({"dependencies":{"engine":"^1","reader":"1.0.0"}});
    let prior = json!({"dependencies":{"engine":"^1"}});
    let edits = [
        change("stable", &before, &after),
        change("new", &prior, &added),
    ];
    let out = converge(
        &make(false),
        &make(true),
        &edits,
        locksmith::ConvergeOptions {
            configuration: Some(&config),
            ..Default::default()
        },
    )
    .unwrap();
    let graph = out.project().unwrap();
    for user in ["stable", "new"] {
        assert_eq!(
            graph["importers"][user]["dependencies"]["reader"]["version"],
            "1.0.0(engine@1.2.0)"
        );
    }
    assert_eq!(
        graph["snapshots"]["reader@1.0.0(engine@1.2.0)"]["dependencies"]["child"],
        "1.0.0(engine@1.2.0)"
    );
    out.validate(locksmith::ValidateOptions {
        no_orphans: true,
        ..Default::default()
    })
    .unwrap();
    let wire = out.to_yaml(Default::default()).unwrap();
    assert!(out.documents_equal(&Lockfile::parse(&wire).unwrap()));
}
