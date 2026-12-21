use super::{
    ADDED, BASE, installed_graph, installed_locks, installed_workspaces, json, lock, parse, pin,
};
use locksmith::Lockfile;
use serde_json::Value;

fn dependency<'a>(doc: &'a Value, name: &str, reference: &str, alias: &str) -> &'a str {
    doc["snapshots"][format!("{name}@{reference}")]["dependencies"][alias]
        .as_str()
        .unwrap()
}

fn root<'a>(doc: &'a Value, importer: &str, alias: &str) -> &'a str {
    doc["importers"][importer]["dependencies"][alias]["version"]
        .as_str()
        .unwrap()
}

// The feature and mirror use the same kit release. Their renderers receive
// different hosts, while the plugin in each kit receives host@2.
fn kits(added: bool, other_leaf: &str) -> Value {
    let stable = format!("{BASE}(host@{BASE})");
    let fresh = format!("{BASE}(host@{ADDED})");
    let mut roots = json!({".":{},"archive":{"dependencies":{"host":pin(BASE,BASE),"plugin":pin(BASE,&stable),"renderer":pin(BASE,&stable)}},"feature":{},"mirror":{}});
    let mut states = json!({});
    for host in [BASE, ADDED] {
        if !added && host == ADDED {
            continue;
        }
        states[format!("host@{host}")] = json!({});
        for package in ["plugin", "renderer"] {
            states[format!("{package}@{BASE}(host@{host})")] =
                json!({"dependencies":{"host":host}});
        }
    }
    if added {
        for (project, renderer, leaf) in
            [("feature", &fresh, BASE), ("mirror", &stable, other_leaf)]
        {
            let kit = format!("{BASE}(host@{ADDED})(renderer@{renderer})");
            roots[project]["dependencies"]["kit"] = pin(BASE, &kit);
            states[format!("leaf@{leaf}")] = json!({});
            states[format!("kit@{kit}")] = json!({"dependencies":{"leaf":leaf,"plugin":fresh,"renderer":renderer},"transitivePeerDependencies":["host"]});
        }
    }
    let mut doc = lock(roots, states).project().unwrap().clone();
    for package in ["plugin", "renderer"] {
        doc["packages"][format!("{package}@{BASE}")]["peerDependencies"] = json!({"host":"*"});
    }
    if added {
        doc["packages"]["kit@1.0.0"]["peerDependencies"] = json!({"renderer":"1"});
    }
    doc
}

#[test]
fn two_kits_can_converge_on_one_host_only_if_they_keep_their_ordinary_leaf() {
    for second_leaf in [BASE, "1.1.0"] {
        let out = installed_workspaces(
            &kits(false, second_leaf),
            &kits(true, second_leaf),
            &["feature", "mirror"],
        );
        let doc = out.project().unwrap();
        let feature = root(doc, "feature", "kit");
        let mirror = root(doc, "mirror", "kit");
        assert_eq!(dependency(doc, "kit", feature, "leaf"), BASE);
        assert_eq!(dependency(doc, "kit", mirror, "leaf"), second_leaf);
        if second_leaf == BASE {
            assert_eq!(feature, mirror);
            for name in ["plugin", "renderer"] {
                let child = dependency(doc, "kit", feature, name);
                assert_eq!(dependency(doc, name, child, "host"), BASE);
            }
        } else {
            assert_ne!(feature, mirror);
        }
    }
}

#[derive(Clone, Copy)]
enum Entry {
    Kit,
    Sdk,
    SdkWithLamp,
}

fn readers(added: bool, entry: Entry, split: bool) -> Value {
    let old_host = format!("{BASE}(palette@3.0.0)");
    let old_reader = format!("{BASE}(host@{BASE})");
    let current = format!("{BASE}(host@{ADDED})");
    let mut roots = json!({".":{},"feature":{},"archive":{"dependencies":{"palette":pin("3.0.0","3.0.0"),"host":pin(BASE,&old_host)}}});
    let mut states =
        json!({"palette@3.0.0":{},format!("host@{old_host}"):{"dependencies":{"palette":"3.0.0"}}});
    for name in ["lens", "brush", "lamp"] {
        states[format!("{name}@{old_reader}")] = json!({"dependencies":{"host":old_host}});
        roots["archive"]["dependencies"][name] = pin(BASE, &old_reader);
    }
    if split {
        states["palette@4.0.0"] = json!({});
        roots["feature"]["dependencies"]["palette"] = pin("4.0.0", "4.0.0");
    }
    if added {
        for name in ["lens", "brush", "lamp"] {
            if name == "lamp" && !matches!(entry, Entry::SdkWithLamp) {
                continue;
            }
            let palette = if name == "brush" && split {
                "4.0.0"
            } else {
                "3.0.0"
            };
            let host = format!("{ADDED}(palette@{palette})");
            states[format!("host@{host}")] = json!({"dependencies":{"palette":palette}});
            states[format!("{name}@{current}")] = json!({"dependencies":{"host":host}});
        }
        states[format!("kit@{current}")] = json!({"dependencies":{"lens":current,"brush":current},"transitivePeerDependencies":["host"]});
        if matches!(entry, Entry::Kit) {
            roots["feature"]["dependencies"]["kit"] = pin(BASE, &current);
        } else {
            let mut deps = json!({"kit":current});
            if matches!(entry, Entry::SdkWithLamp) {
                deps["lamp"] = current.clone().into();
            }
            states[format!("sdk@{current}")] =
                json!({"dependencies":deps,"transitivePeerDependencies":["host"]});
            roots["feature"]["dependencies"]["sdk"] = pin(BASE, &current);
        }
    }
    let mut doc = lock(roots, states).project().unwrap().clone();
    doc["settings"] =
        json!({"dedupePeers":true,"autoInstallPeers":true,"excludeLinksFromLockfile":false});
    for name in ["lens", "brush", "lamp"] {
        doc["packages"][format!("{name}@{BASE}")]["peerDependencies"] = json!({"host":"*"});
    }
    for version in [BASE, ADDED] {
        if let Some(package) = doc["packages"].get_mut(format!("host@{version}")) {
            package["peerDependencies"] = json!({"palette":"*"});
        }
    }
    doc
}

#[test]
fn a_flattened_host_in_the_kit_key_preserves_each_readers_palette() {
    for (entry, split) in [
        (Entry::Kit, false),
        (Entry::Kit, true),
        (Entry::Sdk, true),
        (Entry::SdkWithLamp, true),
    ] {
        let out = installed_graph(&readers(false, entry, split), &readers(true, entry, split));
        let doc = out.project().unwrap();
        let kit = match entry {
            Entry::Kit => root(doc, "feature", "kit"),
            _ => dependency(doc, "sdk", root(doc, "feature", "sdk"), "kit"),
        };
        for (name, palette) in [
            ("lens", "3.0.0"),
            ("brush", if split { "4.0.0" } else { "3.0.0" }),
        ] {
            let reader = dependency(doc, "kit", kit, name);
            let host = dependency(doc, name, reader, "host");
            assert_eq!(dependency(doc, "host", host, "palette"), palette);
            if !split {
                assert_eq!(host, root(doc, "archive", "host"));
            }
        }
    }
}

fn plugin_roles(added: bool, stable_below: bool, feature_below: bool) -> Lockfile {
    let row = |host: &str, below: bool| {
        let mut peers = json!({"host":{"version":host},"palette":{"version":BASE}});
        if below {
            peers["palette"]["below"] = true.into();
        }
        json!({"peerDependencies":peers})
    };
    let mut doc = json!({"lockfileVersion":"13.0","settings":{"autoInstallPeers":true},"projects":{".":{},"stable":{"dependencies":{"host":BASE,"palette":BASE,"plugin":BASE}},"feature":{}},
        "packages":{"host@1.0.0":{},"palette@1.0.0":{},"adapter@1.0.0":{"peerDependencies":{"palette":{"specifier":"*","version":BASE}}},
            "plugin@1.0.0":{"dependencies":{"adapter":BASE},"peerDependencies":{"host":"*","palette":{"specifier":"*","optional":true}},"snapshots":[row(BASE,stable_below)]}}});
    if added {
        doc["projects"]["feature"]["dependencies"]["plugin"] =
            json!({"specifier":BASE,"version":BASE,"with":{"host":ADDED}});
        doc["packages"]["host@2.0.0"] = json!({});
        doc["packages"]["plugin@1.0.0"]["snapshots"]
            .as_array_mut()
            .unwrap()
            .push(row(ADDED, feature_below));
    }
    for (name, package) in doc["packages"].as_object_mut().unwrap() {
        package["integrity"] = format!("sha512-{name}").into();
    }
    parse(doc)
}

#[test]
fn reusing_a_v13_plugin_keeps_the_direct_or_below_role_of_its_optional_palette() {
    for stable_below in [false, true] {
        for feature_below in [false, true] {
            let target = plugin_roles(false, stable_below, feature_below);
            let installed = plugin_roles(true, stable_below, feature_below);
            let out = installed_locks(&target, &installed, &["feature"]);
            let doc = out.project().unwrap();
            let selected = root(doc, "feature", "plugin");
            let adapter = dependency(doc, "plugin", selected, "adapter");
            assert_eq!(dependency(doc, "adapter", adapter, "palette"), BASE);
            if stable_below == feature_below {
                assert_eq!(selected, root(doc, "stable", "plugin"));
            } else {
                assert_eq!(
                    selected,
                    root(installed.project().unwrap(), "feature", "plugin")
                );
            }
        }
    }
}

#[test]
fn a_directory_named_like_a_host_version_cannot_restore_the_plugin_the_old_kit_loaded() {
    let graph = |added: bool, dir: &str| {
        let joined = format!("{BASE}(host@{BASE})");
        let mut projects = json!({".":{}, "archive":{"dependencies":{"host":pin(BASE,BASE),"plugin":pin(BASE,&joined)}},"feature":{},"old":{},(dir):{}});
        let mut records = json!({format!("host@{BASE}"): {},
            format!("plugin@{joined}"):{"dependencies":{"host":BASE}}});
        let token = if added {
            ADDED.to_owned()
        } else {
            dir.replace('/', "+")
        };
        let kit = format!("{BASE}(host@{token})");
        let (project, version, provider) = if added {
            records[format!("host@{ADDED}")] = json!({});
            ("feature", BASE, ADDED.to_owned())
        } else {
            let link = format!("link:../{dir}");
            projects["old"]["dependencies"]["host"] = pin(&link, &link);
            ("old", "0.9.0", format!("link:{dir}"))
        };
        let plugin = format!("{version}(host@{token})");
        records[format!("plugin@{plugin}")] = json!({"dependencies":{"host":provider}});
        records[format!("kit@{kit}")] =
            json!({"dependencies":{"plugin":plugin},"transitivePeerDependencies":["host"]});
        projects[project]["dependencies"]["kit"] = pin(BASE, &kit);
        let mut doc = lock(projects, records).project().unwrap().clone();
        for pkg in doc["packages"]
            .as_object_mut()
            .unwrap()
            .iter_mut()
            .filter(|(k, _)| k.starts_with("plugin@"))
            .map(|(_, pkg)| pkg)
        {
            pkg["peerDependencies"] = json!({"host":"*"});
        }
        doc["settings"] =
            json!({"autoInstallPeers":true,"dedupePeers":true,"excludeLinksFromLockfile":false});
        doc
    };
    for dir in ["vendor/host", ADDED] {
        let base = graph(false, dir);
        let installed = graph(true, dir);
        assert_eq!(
            root(&base, "old", "kit") == root(&installed, "feature", "kit"),
            dir == ADDED
        );
        let out = installed_workspaces(&base, &installed, &["old", "feature"]);
        let doc = out.project().unwrap();
        let kit = root(doc, "feature", "kit");
        let plugin = dependency(doc, "kit", kit, "plugin");
        assert_eq!(plugin, root(doc, "archive", "plugin"));
        assert_eq!(dependency(doc, "plugin", plugin, "host"), BASE);
    }
}

#[test]
fn restoring_the_outer_suite_can_remove_an_inner_caller_and_its_competing_choice() {
    fn branches(doc: &Value) -> (&str, &str, &str, &str) {
        let relay = dependency(doc, "sdk", root(doc, "apps/feature", "sdk"), "relay");
        let gallery = dependency(doc, "relay", relay, "gallery");
        let selected = dependency(doc, "gallery", gallery, "suite");
        let extension = dependency(doc, "suite", selected, "extension");
        let inner = dependency(doc, "extension", extension, "inner");
        (
            selected,
            dependency(doc, "relay", relay, "suite"),
            inner,
            dependency(doc, "inner", inner, "suite"),
        )
    }
    let base =
        Lockfile::parse(include_str!("../../fixtures/pruned-peer-caller/base.yaml")).unwrap();
    let input = Lockfile::parse(include_str!(
        "../../fixtures/pruned-peer-caller/installed.yaml"
    ))
    .unwrap();
    let original = branches(base.project().unwrap());
    let mixed = branches(input.project().unwrap());
    assert_ne!(mixed.0, mixed.1);
    let out = installed_locks(&base, &input, &["apps/archive", "apps/feature"]);
    let (outer, sibling, inner, back) = branches(out.project().unwrap());
    // The relay supplies the complete historical suite. Following its
    // extension now closes the old cycle and retires the incoming inner path.
    assert_eq!(outer, sibling);
    assert_eq!(outer, original.0);
    assert_eq!(inner, original.2);
    assert_eq!(back, outer);
}
