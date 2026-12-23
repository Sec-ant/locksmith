use super::{change, parse};
use locksmith::{
    ConflictKind, ConvergeOptions, Lockfile, LockfileError, WorkspaceConfig, converge,
};
use serde_json::{Value, json};

fn material(fresh: bool, change_leaf: bool) -> (Lockfile, Value) {
    let version = if fresh { "1.1.0" } else { "1.0.0" };
    let engine = |v: &str| format!("{v}(tool@1.0.0)");
    let helper = |v: &str| format!("{version}(engine@{})(resolver@1.0.0)", engine(v));
    let plugin = format!("1.0.0(engine@{})(resolver@1.0.0)", engine("1.0.0"));
    let resolver = "1.0.0(plugin@1.0.0)(tool@1.0.0)";
    let pin = |spec: &str, version: &str| json!({"specifier":spec,"version":version});
    let leaf = if fresh && change_leaf {
        "1.1.0"
    } else {
        "1.0.0"
    };
    let manifest = json!({"dependencies":{"helper":version,"engine":"2.0.0","resolver":"1.0.0","tool":"1.0.0"}});
    let mut doc = json!({"lockfileVersion":"9.0","importers":{
        ".":{"dependencies":{"plugin":pin("1.0.0",&plugin),"engine":pin("1.0.0",&engine("1.0.0")),"tool":pin("1.0.0","1.0.0")}},
        "tools":{"dependencies":{"helper":pin(version,&helper("2.0.0")),"engine":pin("2.0.0",&engine("2.0.0")),"resolver":pin("1.0.0",resolver),"tool":pin("1.0.0","1.0.0")}}
    },"packages":{
        "plugin@1.0.0":{"resolution":{"integrity":"sha512-plugin"},"peerDependencies":{"engine":"1"}},
        format!("helper@{version}"):{"resolution":{"integrity":format!("sha512-helper-{version}")},"peerDependencies":{"engine":"*","resolver":"^1"},"peerDependenciesMeta":{"resolver":{"optional":true}}},
        "resolver@1.0.0":{"resolution":{"integrity":"sha512-resolver"},"peerDependencies":{"plugin":"1","tool":"1"}},
        "tool@1.0.0":{"resolution":{"integrity":"sha512-tool"}},
        format!("leaf@{leaf}"):{"resolution":{"integrity":format!("sha512-leaf-{leaf}")}}
    },"snapshots":{
        format!("plugin@{plugin}"):{"dependencies":{"engine":engine("1.0.0"),"helper":helper("1.0.0")},"transitivePeerDependencies":["resolver"]},
        format!("resolver@{resolver}"):{"dependencies":{"plugin":plugin,"tool":"1.0.0","leaf":leaf}},
        "tool@1.0.0":{},format!("leaf@{leaf}"): {}
    }});
    for e in ["1.0.0", "2.0.0"] {
        doc["packages"][format!("engine@{e}")] = json!({"resolution":{"integrity":format!("sha512-engine-{e}")},"peerDependencies":{"tool":"1"}});
        doc["snapshots"][format!("engine@{}", engine(e))] =
            json!({"dependencies":{"tool":"1.0.0"}});
        doc["snapshots"][format!("helper@{}", helper(e))] = json!({"dependencies":{"engine":engine(e)},"optionalDependencies":{"resolver":resolver}});
    }
    (parse(doc), manifest)
}

#[test]
fn the_plugins_closed_resolver_cycle_keeps_its_helper_while_another_importer_upgrades() {
    let (base, before) = material(false, false);
    let (native, after) = material(true, false);
    let changes = [change("tools", &before, &after)];
    let config = WorkspaceConfig::default();
    for no_orphans in [false, true] {
        let options = ConvergeOptions {
            configuration: Some(&config),
            no_orphans,
            ..Default::default()
        };
        let out = converge(&base, &native, &changes, options).unwrap();
        let doc = out.project().unwrap();
        let plugin = doc["importers"]["."]["dependencies"]["plugin"]["version"]
            .as_str()
            .unwrap();
        let root = &doc["snapshots"][format!("plugin@{plugin}")]["dependencies"]["helper"];
        assert_eq!(
            root,
            &base.project().unwrap()["snapshots"][format!("plugin@{plugin}")]["dependencies"]["helper"]
        );
        assert_eq!(
            doc["importers"]["tools"]["dependencies"]["helper"],
            native.project().unwrap()["importers"]["tools"]["dependencies"]["helper"]
        );
        let resolver =
            doc["snapshots"][format!("helper@{}", root.as_str().unwrap())]["optionalDependencies"]
                ["resolver"]
                .as_str()
                .unwrap();
        assert_eq!(
            doc["snapshots"][format!("resolver@{resolver}")]["dependencies"]["plugin"],
            plugin
        );
        assert!(
            converge(&base, &out, &changes, options)
                .unwrap()
                .documents_equal(&out)
        );
    }
}

#[test]
fn the_same_resolver_key_can_hide_a_changed_dependency_or_a_different_artifact() {
    let (base, before) = material(false, false);
    let (changed_child, after) = material(true, true);
    let mut repacked = material(true, false).0.project().unwrap().clone();
    repacked["packages"]["leaf@1.0.0"]["resolution"]["integrity"] = "sha512-repacked-leaf".into();
    let plugin = base.project().unwrap()["importers"]["."]["dependencies"]["plugin"]["version"]
        .as_str()
        .unwrap();
    let key = format!("plugin@{plugin}");
    let config = WorkspaceConfig::default();
    for installed in [changed_child, parse(repacked)] {
        let out = converge(
            &base,
            &installed,
            &[change("tools", &before, &after)],
            ConvergeOptions {
                configuration: Some(&config),
                ..Default::default()
            },
        );
        let Err(LockfileError::Conflicts(conflicts)) = out else {
            panic!("expected the shared plugin conflict, got {out:?}");
        };
        assert!(
            conflicts
                .iter()
                .any(|c| c.kind == ConflictKind::SharedDependency
                    && c.path == ["snapshots", key.as_str()]),
            "{conflicts:?}"
        );
    }
}

#[test]
fn an_ordinary_back_edge_does_not_witness_a_shortened_resolver_peer() {
    let inputs = [false, true].map(|fresh| {
        let (lock, manifest) = material(fresh, false);
        let mut doc = lock.project().unwrap().clone();
        let old = "1.0.0(plugin@1.0.0)(tool@1.0.0)";
        let ordinary = "1.0.0(tool@1.0.0)";
        let records = doc["snapshots"].as_object_mut().unwrap();
        let resolver = records.remove(&format!("resolver@{old}")).unwrap();
        records.insert(format!("resolver@{ordinary}"), resolver);
        for record in records.values_mut() {
            if record["optionalDependencies"].get("resolver").is_some() {
                record["optionalDependencies"]["resolver"] = ordinary.into();
            }
        }
        doc["packages"]["resolver@1.0.0"]["peerDependenciesMeta"]["plugin"] =
            json!({"optional":true});
        doc["importers"]["tools"]["dependencies"]["resolver"]["version"] = ordinary.into();
        (parse(doc), manifest)
    });
    let [(base, before), (native, after)] = &inputs;
    let config = WorkspaceConfig::default();
    let result = converge(
        base,
        native,
        &[change("tools", before, after)],
        ConvergeOptions {
            configuration: Some(&config),
            ..Default::default()
        },
    );
    assert!(matches!(result, Err(LockfileError::Conflicts(_))));
}

#[test]
fn only_an_optional_peer_may_be_absent_from_the_closed_cycle() {
    let [(base, before), (native, after)] = [false, true].map(|fresh| material(fresh, false));
    for optional in [true, false] {
        let [base, native] = [(&base, "1.0.0"), (&native, "1.1.0")].map(|(lock, version)| {
            let mut doc = lock.project().unwrap().clone();
            let helper = &mut doc["packages"][format!("helper@{version}")];
            helper["peerDependencies"]["formatter"] = "^1".into();
            if optional {
                helper["peerDependenciesMeta"]["formatter"] = json!({"optional":true});
            }
            parse(doc)
        });
        let result = converge(
            &base,
            &native,
            &[change("tools", &before, &after)],
            Default::default(),
        );
        if optional {
            let out = result.unwrap();
            let doc = out.project().unwrap();
            let plugin = &doc["importers"]["."]["dependencies"]["plugin"]["version"];
            let key = format!("plugin@{}", plugin.as_str().unwrap());
            assert_eq!(
                doc["snapshots"][key]["dependencies"]["helper"],
                base.project().unwrap()["snapshots"]
                    [format!("plugin@{}", plugin.as_str().unwrap())]["dependencies"]["helper"]
            );
        } else {
            assert!(matches!(result, Err(LockfileError::Conflicts(_))));
        }
    }
}
