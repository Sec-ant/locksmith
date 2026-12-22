use super::{change, lock, parse};
use locksmith::{Lockfile, converge};
use serde_json::{Value, json};

fn source(upgraded: bool, shared_before: bool) -> (Lockfile, Value) {
    let release = if upgraded { "2.0.0" } else { "1.0.0" };
    let stable = release;
    let supplied = if upgraded || shared_before {
        stable
    } else {
        "3.0.0"
    };
    let unrelated = if upgraded { "1.1.0" } else { "1.0.0" };
    let pin = |r: &str| json!({"specifier":r,"version":r});
    let service = |v: &str| format!("1.0.0(engine@{v})");
    let bridge = "1.0.0(holder@1.0.0)(tag@1.0.0)";
    let imports = json!({".":{"dependencies":{"reader":pin("1.0.0"),"entry":pin(release),"tag":pin("1.0.0"),"unrelated":{"specifier":"^1","version":unrelated}}}});
    let mut snapshots = json!({"reader@1.0.0":{"dependencies":{"bridge":bridge}},
        format!("entry@{release}"):{"dependencies":{"session":service(supplied)}},
        format!("bridge@{bridge}"):{"dependencies":{"holder":service(stable),"tag":"1.0.0"}},
        format!("holder@{}",service(stable)):{"dependencies":{"session":service(stable),"engine":stable}},
        "tag@1.0.0":{},format!("unrelated@{unrelated}"):{}});
    for v in [stable, supplied, "1.0.0", "2.0.0"] {
        snapshots[format!("session@{}", service(v))] = json!({"dependencies":{"engine":v}});
        snapshots[format!("engine@{v}")] = json!({});
    }
    let mut imports = imports;
    imports["."]["dependencies"]["archive"] = pin("1.0.0");
    snapshots["archive@1.0.0"] = json!({"dependencies":{"old":format!("holder@{}",service("1.0.0")),"new":format!("holder@{}",service("2.0.0"))}});
    for v in ["1.0.0", "2.0.0"] {
        snapshots[format!("holder@{}", service(v))] =
            json!({"dependencies":{"session":service(v),"engine":v}});
    }
    let mut d = lock(imports, snapshots).project().unwrap().clone();
    d["importers"]["other"] = json!({"devDependencies":{"other":{"specifier":"workspace:*","version": if upgraded {"link:."} else {"link:"}}}});
    d["packages"]["bridge@1.0.0"]["peerDependencies"] = json!({"holder":"1","tag":"1"});
    for name in ["session", "holder"] {
        d["packages"][format!("{name}@1.0.0")]["peerDependencies"] = json!({"engine":"*"});
    }
    (
        parse(d),
        json!({"dependencies":{"archive":"1.0.0","reader":"1.0.0","entry":release,"tag":"1.0.0","unrelated":"^1"}}),
    )
}
fn sessions(l: &Lockfile) -> (String, String) {
    let d = l.project().unwrap();
    let root = |n: &str| {
        format!(
            "{n}@{}",
            d["importers"]["."]["dependencies"][n]["version"]
                .as_str()
                .unwrap()
        )
    };
    let child = |k: &str, n: &str| {
        format!(
            "{n}@{}",
            d["snapshots"][k]["dependencies"][n].as_str().unwrap()
        )
    };
    let reader = child(&child(&root("reader"), "bridge"), "holder");
    (child(&reader, "session"), child(&root("entry"), "session"))
}
#[test]
fn independent_upgraded_and_retained_roots_keep_their_previously_shared_descendant() {
    let (a, before) = source(false, true);
    let (b, after) = source(true, true);
    assert_eq!(sessions(&a).0, sessions(&a).1);
    assert_eq!(sessions(&b).0, sessions(&b).1);
    let change = [change(".", &before, &after)];
    let o = converge(&a, &b, &change, Default::default()).unwrap();
    assert_eq!(
        o.project().unwrap()["importers"]["other"]["devDependencies"]["other"]["version"],
        "link:"
    );
    let (left, right) = sessions(&o);
    assert_eq!(
        left, right,
        "retained reader and upgraded entry must load the same session"
    );
    assert_eq!(
        o.project().unwrap()["importers"]["."]["dependencies"]["unrelated"]["version"],
        "1.0.0"
    );
    assert!(
        converge(&a, &o, &change, Default::default())
            .unwrap()
            .documents_equal(&o)
    );
}
#[test]
fn a_pair_that_was_separate_in_one_native_graph_can_keep_the_retained_instances() {
    let (a, before) = source(false, false);
    let (b, after) = source(true, true);
    assert_ne!(sessions(&a).0, sessions(&a).1);
    let o = converge(&a, &b, &[change(".", &before, &after)], Default::default()).unwrap();
    assert_eq!(sessions(&o).0, sessions(&a).0);
}

#[test]
fn independently_owned_reader_keeps_its_own_shared_session() {
    for via_watcher in [false, true] {
        let observed = |upgraded| {
            let (source, manifest) = source(upgraded, true);
            let mut doc = source.project().unwrap().clone();
            let engine = if upgraded { "2.0.0" } else { "1.0.0" };
            let session = format!("1.0.0(engine@{engine})");
            let bridge = doc["snapshots"]["reader@1.0.0"]["dependencies"]["bridge"]
                .as_str()
                .unwrap()
                .to_owned();
            let mut reader_pin = format!("bridge@{bridge}");
            if via_watcher {
                doc["packages"]["watcher@1.0.0"] = json!({"resolution":{"integrity":"watcher"}});
                doc["snapshots"]["watcher@1.0.0"] =
                    json!({"optionalDependencies":{"bridge":bridge}});
                reader_pin = "watcher@1.0.0".into();
            }
            doc["packages"]["observer@1.0.0"] = json!({"resolution":{"integrity":"observer"}});
            doc["snapshots"]["observer@1.0.0"] = json!({"dependencies":{"session":session}});
            doc["importers"]["outside"] = json!({"dependencies":{"observer":{"specifier":"1.0.0","version":"1.0.0"},"secondary":{"specifier":if via_watcher {"npm:watcher@1.0.0"} else{"npm:bridge@1.0.0"},"version":reader_pin}}});
            (parse(doc), manifest)
        };
        let (old, before) = observed(false);
        let (native, after) = observed(true);
        let o = converge(
            &old,
            &native,
            &[change(".", &before, &after)],
            Default::default(),
        )
        .unwrap();
        let doc = o.project().unwrap();
        let (left, right) = sessions(&o);
        assert_eq!(left, right);
        assert_eq!(
            left,
            format!(
                "session@{}",
                doc["snapshots"]["observer@1.0.0"]["dependencies"]["session"]
                    .as_str()
                    .unwrap()
            )
        );
    }
}

#[test]
fn restored_reader_follows_the_linked_workspace_runtime_through_a_cycle() {
    let wired = |upgraded: bool| {
        let (source, manifest) = source(upgraded, true);
        let mut doc = source.project().unwrap().clone();
        doc["snapshots"]["reader@1.0.0"]["dependencies"]["workspace-tool"] =
            json!("link:packages/tool");
        doc["snapshots"]["reader@1.0.0"]["dependencies"]["external-doc-assets"] =
            json!("link:../vendor/doc-assets");
        doc["importers"]["packages/tool"] = json!({"dependencies":{"workspace-library":{"specifier":"workspace:*","version":"link:../library"},"tag":{"specifier":"1.0.0","version":"1.0.0"}}});
        doc["importers"]["packages/library"] = json!({"dependencies":{"tool":{"specifier":"workspace:*","version":"link:../tool"},"tag":{"specifier":"1.0.0","version":"1.0.0"}}});
        (parse(doc), manifest)
    };
    let (old, before) = wired(false);
    let (native, after) = wired(true);
    let result = converge(
        &old,
        &native,
        &[change(".", &before, &after)],
        Default::default(),
    )
    .unwrap();
    let (a, b) = sessions(&result);
    assert_eq!(a, b);
    let result = result.project().unwrap();
    assert_eq!(
        result["snapshots"]["reader@1.0.0"]["dependencies"]["external-doc-assets"],
        "link:../vendor/doc-assets"
    );

    assert_eq!(
        result["importers"]["other"]["devDependencies"]["other"]["version"],
        "link:"
    );
    assert_eq!(
        result["importers"]["packages/library"]["dependencies"]["tool"]["version"],
        "link:../tool"
    );
}

#[test]
fn a_linked_workspace_keeps_the_same_runtime_dependency_as_its_reader() {
    let wired = |upgraded: bool| {
        let (source, manifest) = source(upgraded, true);
        let mut doc = source.project().unwrap().clone();
        let release = if upgraded { "1.1.0" } else { "1.0.0" };
        doc["snapshots"]["reader@1.0.0"]["dependencies"]["workspace-tool"] =
            json!("link:packages/tool");
        doc["snapshots"]["reader@1.0.0"]["dependencies"]["unrelated"] = json!(release);
        // The tool explicitly upgrades engine while unrelated still permits
        // its old release. Both are also loaded through the reader.
        let engine = if upgraded { "2.0.0" } else { "1.0.0" };
        doc["importers"]["packages/tool"] = json!({"dependencies":{"unrelated":{"specifier":"^1","version":release},
                "engine":{"specifier":engine,"version":engine}}});
        (
            parse(doc),
            manifest,
            json!({"dependencies":{"unrelated":"^1","engine":engine}}),
        )
    };
    let (old, before, old_tool) = wired(false);
    let (native, after, new_tool) = wired(true);
    let result = converge(
        &old,
        &native,
        &[
            change(".", &before, &after),
            change("packages/tool", &old_tool, &new_tool),
        ],
        Default::default(),
    )
    .unwrap();
    let (a, b) = sessions(&result);
    assert_eq!(a, b);
    let project = result.project().unwrap();
    assert_eq!(
        project["importers"]["packages/tool"]["dependencies"]["engine"]["version"],
        "2.0.0"
    );
    assert_eq!(
        project["snapshots"]["reader@1.0.0"]["dependencies"]["unrelated"],
        project["importers"]["packages/tool"]["dependencies"]["unrelated"]["version"]
    );
}

#[test]
fn a_preexisting_orphan_keeps_its_reader_in_the_selected_session_group() {
    let with_orphan = |upgraded: bool| {
        let (lock, manifest) = source(upgraded, true);
        let mut d = lock.project().unwrap().clone();
        let bridge = d["snapshots"]["reader@1.0.0"]["dependencies"]["bridge"].clone();
        d["packages"]["spare@1.0.0"] = json!({"resolution":{"integrity":"sha512-spare"}});
        d["snapshots"]["spare@1.0.0"] = json!({"dependencies":{"bridge":bridge}});
        (parse(d), manifest)
    };
    let (old, before) = with_orphan(false);
    let (native, after) = with_orphan(true);
    let changes = [change(".", &before, &after)];
    for prune in [false, true] {
        let out = converge(
            &old,
            &native,
            &changes,
            locksmith::ConvergeOptions {
                no_orphans: prune,
                ..Default::default()
            },
        )
        .unwrap();
        let (a, b) = sessions(&out);
        assert_eq!(a, b);
        let rows = &out.project().unwrap()["snapshots"];
        if prune {
            assert!(rows.get("spare@1.0.0").is_none());
        } else {
            assert_eq!(
                rows["spare@1.0.0"]["dependencies"]["bridge"],
                rows["reader@1.0.0"]["dependencies"]["bridge"]
            );
        }
    }
}

#[test]
fn flattened_v13_peers_keep_the_reader_and_entry_in_one_session() {
    shares_v13_session(true);
}

#[test]
fn nested_v13_peers_keep_the_reader_and_entry_in_one_session() {
    shares_v13_session(false);
}

fn shares_v13_session(flat: bool) {
    let source = |data: &str| {
        let mut wire: Value = serde_json::from_str(data).unwrap();
        wire["settings"]["dedupePeers"] = flat.into();
        let manifest = wire["projects"]["."].clone();
        (parse(wire), manifest)
    };
    let (old, before) = source(include_str!(
        "../fixtures/v13-retained-descendant/base.yaml"
    ));
    let (native, after) = source(include_str!(
        "../fixtures/v13-retained-descendant/upgrade.yaml"
    ));
    let changes = [change(".", &before, &after)];
    let result = converge(&old, &native, &changes, Default::default()).unwrap();
    let (reader, entry) = sessions(&result);
    assert_eq!(reader, entry);
    let serialized = result.to_yaml(Default::default()).unwrap();
    let wire: Value = serde_saphyr::from_str(&serialized).unwrap();
    assert_eq!(
        wire["packages"]["reader@1.0.0"]["peerDependencies"]["tag"],
        json!({"version":"1.0.0","below":true})
    );
    let reloaded = Lockfile::parse(&serialized).unwrap();
    assert!(
        converge(&old, &reloaded, &changes, Default::default())
            .unwrap()
            .documents_equal(&reloaded)
    );
}

#[test]
fn a_workspace_loaded_by_the_reader_keeps_its_shared_session() {
    for through_observer in [false, true] {
        let input = |upgraded: bool| {
            let (lock, manifest) = source(upgraded, true);
            let mut d = lock.project().unwrap().clone();
            let v = if upgraded { "2.0.0" } else { "1.0.0" };
            let pin = format!("1.0.0(engine@{v})");
            d["snapshots"]["reader@1.0.0"]["dependencies"]["workspace-tool"] =
                json!("link:packages/tool");
            let dep = if through_observer {
                d["packages"]["observer@1.0.0"] =
                    json!({"resolution":{"integrity":"sha512-observer"}});
                d["snapshots"]["observer@1.0.0"] = json!({"dependencies":{"session":pin}});
                json!({"observer":{"specifier":"1.0.0","version":"1.0.0"}})
            } else {
                json!({"session":{"specifier":"1.0.0","version":pin}})
            };
            // A tool's development dependencies are outside its exported runtime.
            d["importers"]["packages/tool"] = json!({"dependencies":dep, "devDependencies":{
                "unrelated":{"specifier":"^1","version":if upgraded {"1.1.0"} else {"1.0.0"}},
                "debug":{"specifier":"workspace:*","version":if upgraded {"link:../debug-new"} else {"link:../debug"}}
            }});
            d["importers"]["packages/debug"] = json!({});
            d["importers"]["packages/debug-new"] = json!({});
            (parse(d), manifest)
        };
        let (base, before) = input(false);
        let (native, after) = input(true);
        let out = converge(
            &base,
            &native,
            &[change(".", &before, &after)],
            Default::default(),
        )
        .unwrap();
        let (left, right) = sessions(&out);
        assert_eq!(left, right);
        let d = out.project().unwrap();
        assert_eq!(
            d["importers"]["."]["dependencies"]["unrelated"]["version"],
            "1.0.0"
        );
        assert_eq!(
            d["importers"]["other"]["devDependencies"]["other"]["version"],
            "link:"
        );
        assert_eq!(
            d["importers"]["packages/tool"]["devDependencies"]["unrelated"]["version"],
            "1.0.0"
        );
        assert_eq!(
            d["importers"]["packages/tool"]["devDependencies"]["debug"]["version"],
            "link:../debug"
        );
        let value = if through_observer {
            &d["snapshots"]["observer@1.0.0"]["dependencies"]["session"]
        } else {
            &d["importers"]["packages/tool"]["dependencies"]["session"]["version"]
        };
        assert_eq!(left, format!("session@{}", value.as_str().unwrap()));
    }
}

#[test]
fn a_retained_reader_loads_the_complete_new_session_adapter() {
    let input = |upgraded: bool| {
        let (initial, manifest) = source(upgraded, true);
        let mut d = initial.project().unwrap().clone();
        for engine in ["1.0.0", "2.0.0"] {
            let adapter = if upgraded && engine == "2.0.0" {
                "2.0.0"
            } else {
                "1.0.0"
            };
            let holder = format!("holder@1.0.0(engine@{engine})");
            let id = format!("adapter@{adapter}");
            d["packages"][&id] = json!({"resolution":{"integrity":format!("sha512-{adapter}")},"peerDependencies":{"engine":adapter}});
            d["snapshots"][format!("{id}(engine@{engine})")] =
                json!({"dependencies":{"engine":engine}});
            d["snapshots"][holder]["dependencies"]["adapter"] =
                json!(format!("{adapter}(engine@{engine})"));
        }
        (parse(d), manifest)
    };
    let (old, before) = input(false);
    let (native, after) = input(true);
    let result = converge(
        &old,
        &native,
        &[change(".", &before, &after)],
        Default::default(),
    )
    .unwrap();
    let (left, right) = sessions(&result);
    assert_eq!(left, right);
    let d = result.project().unwrap();
    assert_eq!(
        d["snapshots"]["holder@1.0.0(engine@2.0.0)"]["dependencies"]["adapter"],
        "2.0.0(engine@2.0.0)"
    );
    assert_eq!(
        d["packages"]["adapter@2.0.0"],
        native.project().unwrap()["packages"]["adapter@2.0.0"]
    );
}

#[test]
fn recovering_a_linked_session_keeps_the_linters_explicit_parser_upgrade() {
    let overrides = json!({"linter>parser":"*"});
    let config = locksmith::WorkspaceConfig::from_pnpm(&json!({"overrides":overrides})).unwrap();
    // The reader loads the shared parser either directly or through a linter
    // whose optional console peer becomes available in the installation.
    for through_linter in [false, true] {
        let [(base, before), (installed, after)] = [false, true].map(|fresh| {
            let (lock, mut manifest) = source(fresh, true);
            let mut doc = lock.project().unwrap().clone();
            let parser = if fresh { "2.0.0" } else { "1.0.0" };
            let linter = if fresh {
                "1.0.0(console@1.0.0)"
            } else {
                "1.0.0"
            };
            doc["overrides"] = overrides.clone();
            manifest["dependencies"]["parser"] = parser.into();
            manifest["dependencies"]["linter"] = "1.0.0".into();
            let root = &mut doc["importers"]["."]["dependencies"];
            root["parser"] = json!({"specifier":parser,"version":parser});
            root["linter"] = json!({"specifier":"1.0.0","version":linter});
            let reader = &mut doc["snapshots"]["reader@1.0.0"]["dependencies"];
            reader["tools"] = "link:tools".into();
            if through_linter {
                reader["linter"] = linter.into();
            } else {
                reader["parser"] = parser.into();
            }
            doc["importers"]["tools"] = json!({"dependencies":{
                "session":{"specifier":"1.0.0","version":format!("1.0.0(engine@{parser})")}
            }});
            doc["packages"][format!("parser@{parser}")] =
                json!({"resolution":{"integrity":format!("sha512-parser-{parser}")}});
            doc["snapshots"][format!("parser@{parser}")] = json!({});
            doc["packages"]["linter@1.0.0"] = json!({
                "resolution":{"integrity":"sha512-linter"},
                "peerDependencies":{"console":"*"},
                "peerDependenciesMeta":{"console":{"optional":true}}
            });
            let key = format!("linter@{linter}");
            doc["snapshots"][&key] = json!({"dependencies":{"parser":parser}});
            if fresh {
                doc["packages"]["console@1.0.0"] =
                    json!({"resolution":{"integrity":"sha512-console"}});
                doc["snapshots"]["console@1.0.0"] = json!({"optional":true});
                doc["snapshots"][key]["optionalDependencies"] = json!({"console":"1.0.0"});
            }
            (parse(doc), manifest)
        });
        let tools = json!({"dependencies":{"session":"1.0.0"}});
        let edits = [
            change(".", &before, &after),
            change("tools", &tools, &tools),
        ];
        for no_orphans in [false, true] {
            let options = locksmith::ConvergeOptions {
                configuration: Some(&config),
                no_orphans,
                ..Default::default()
            };
            let result = converge(&base, &installed, &edits, options).unwrap();
            let doc = result.project().unwrap();
            let root = &doc["importers"]["."]["dependencies"];
            let key = format!("linter@{}", root["linter"]["version"].as_str().unwrap());
            assert_eq!(root["parser"]["version"], "2.0.0");
            assert_eq!(
                doc["snapshots"][key]["dependencies"]["parser"],
                root["parser"]["version"]
            );
            let (reader, entry) = sessions(&result);
            assert_eq!(reader, entry);
            let again = converge(&base, &result, &edits, options).unwrap();
            assert!(
                again.documents_equal(&result),
                "through_linter={through_linter}, no_orphans={no_orphans}"
            );
        }
    }
}
