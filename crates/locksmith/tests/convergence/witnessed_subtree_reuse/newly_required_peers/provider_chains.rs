mod alias_scopes;
mod caller_inputs;

use super::{ADDED, BASE, installed_graph, json, pin};
use locksmith::Lockfile;
use serde_json::Value;

const WORKSPACE_PALETTE: &str = "3.0.0";
const STABLE_PALETTE: &str = "4.0.0";

#[derive(Default)]
struct Installation {
    packages: Value,
    snapshots: Value,
    selected: Value,
    flat: bool,
}

impl Installation {
    // Each binding specifies the peer name, its published range and the installed reference.
    fn instance(&mut self, name: &str, version: &str, bindings: &[(&str, &str, &str)]) -> String {
        let package = format!("{name}@{version}");
        let mut reference = version.to_owned();
        let mut metadata = json!({"resolution":{"integrity":format!("sha512-{package}")}});
        let mut record = json!({});
        for &(peer, range, selected) in bindings {
            metadata["peerDependencies"][peer] = range.into();
            record["dependencies"][peer] = selected.into();
            let token = if self.flat {
                selected.split('(').next().unwrap()
            } else {
                selected
            };
            reference.push_str(&format!("({peer}@{token})"));
        }
        self.packages[package] = metadata;
        self.snapshots[format!("{name}@{reference}")] = record;
        self.selected[name] = pin(version, &reference);
        reference
    }
}

fn converge_plugin(
    flat: bool,
    supplied: Option<(&str, &str)>,
    host: impl Fn(&mut Installation, &str) -> String,
) -> Lockfile {
    let workspace = |added| {
        let mut graph = Installation {
            flat,
            ..Default::default()
        };
        let stable = host(&mut graph, BASE);
        graph.instance("plugin", BASE, &[("host", "*", &stable)]);
        // The stable workspace explicitly retains that complete installation.
        // The feature requests only the plugin and its own explicit provider.
        let mut importers = json!({".":{},"stable":{"dependencies":graph.selected},"feature":{}});
        if added {
            let current = host(&mut graph, ADDED);
            let plugin = graph.instance("plugin", BASE, &[("host", "*", &current)]);
            importers["feature"]["dependencies"]["plugin"] = pin(BASE, &plugin);
        }
        if let Some((name, version)) = supplied {
            graph.instance(name, version, &[]);
            importers["feature"]["dependencies"][name] = pin(version, version);
        }
        let mut settings = json!({"autoInstallPeers":true,"excludeLinksFromLockfile":false});
        if flat {
            settings["dedupePeers"] = true.into();
        }
        json!({"lockfileVersion":"9.0","settings":settings,"importers":importers,"packages":graph.packages,"snapshots":graph.snapshots})
    };
    installed_graph(&workspace(false), &workspace(true))
}

fn root<'a>(doc: &'a Value, project: &str, name: &str) -> &'a str {
    doc["importers"][project]["dependencies"][name]["version"]
        .as_str()
        .unwrap()
}

fn snapshot<'a>(doc: &'a Value, name: &str, reference: &str) -> &'a Value {
    let snapshots = &doc["snapshots"];
    snapshots
        .get(format!("{name}@{reference}"))
        .or_else(|| snapshots.get(reference))
        .unwrap()
}

fn edges<'a>(doc: &'a Value, name: &str, reference: &str) -> &'a Value {
    &snapshot(doc, name, reference)["dependencies"]
}

fn feature_host(doc: &Value) -> &str {
    edges(doc, "plugin", root(doc, "feature", "plugin"))["host"]
        .as_str()
        .unwrap()
}

#[test]
fn two_renderer_peers_can_share_a_palette_without_displacing_the_importers_palette() {
    for supplied in [None, Some(WORKSPACE_PALETTE)] {
        let out = converge_plugin(false, supplied.map(|v| ("palette", v)), |g, version| {
            let (palette, range) = if version == BASE {
                (STABLE_PALETTE, "^1")
            } else {
                (WORKSPACE_PALETTE, "^2")
            };
            g.instance("palette", palette, &[]);
            let left = g.instance("left", version, &[("palette", "*", palette)]);
            let right = g.instance("right", version, &[("palette", "*", palette)]);
            let renderer = g.instance(
                "renderer",
                version,
                &[("left", range, &left), ("right", range, &right)],
            );
            g.instance("host", version, &[("renderer", range, &renderer)])
        });
        let doc = out.project().unwrap();
        let host = feature_host(doc);
        let renderer = edges(doc, "host", host)["renderer"].as_str().unwrap();
        let children = edges(doc, "renderer", renderer);
        let selected = supplied.unwrap_or(STABLE_PALETTE);
        for name in ["left", "right"] {
            let child = children[name].as_str().unwrap();
            assert_eq!(edges(doc, name, child)["palette"], selected);
        }
        if supplied.is_none() {
            assert_eq!(host, root(doc, "stable", "host"));
        }
    }
}

#[test]
fn a_reused_renderer_keeps_its_accent_and_cannot_drop_a_supplied_optional_palette() {
    for supplied in [None, Some(WORKSPACE_PALETTE)] {
        let out = converge_plugin(false, supplied.map(|v| ("palette", v)), |g, version| {
            g.instance("accent", BASE, &[]);
            let (renderer, range) = if version == BASE {
                let renderer = g.instance("renderer", BASE, &[("accent", "*", BASE)]);
                let metadata = &mut g.packages["renderer@1.0.0"];
                metadata["peerDependencies"]["palette"] = "*".into();
                metadata["peerDependenciesMeta"] = json!({"palette":{"optional":true}});
                (renderer, "^1")
            } else {
                g.instance("palette", WORKSPACE_PALETTE, &[]);
                (
                    g.instance(
                        "renderer",
                        ADDED,
                        &[("accent", "*", BASE), ("palette", "*", WORKSPACE_PALETTE)],
                    ),
                    "^2",
                )
            };
            g.instance("host", version, &[("renderer", range, &renderer)])
        });
        let doc = out.project().unwrap();
        let host = feature_host(doc);
        let renderer = edges(doc, "host", host)["renderer"].as_str().unwrap();
        let selected = snapshot(doc, "renderer", renderer);
        assert_eq!(selected["dependencies"]["accent"], BASE);
        let bound = selected["dependencies"]
            .get("palette")
            .or_else(|| selected["optionalDependencies"].get("palette"));
        assert_eq!(bound.and_then(Value::as_str), supplied);
        if supplied.is_none() {
            assert_eq!(host, root(doc, "stable", "host"));
        }
    }
}

// pnpm's v9 reader also accepts a full snapshot key in a same-name
// dependency slot. Its registry writer normally emits the shorter reference.
#[test]
fn qualified_and_short_references_to_one_peer_preserve_the_same_reuse() {
    for qualify_renderer in [false, true] {
        let run = |qualified| {
            converge_plugin(false, None, |g, version| {
                g.instance("accent", BASE, &[]);
                g.instance("palette", STABLE_PALETTE, &[]);
                let release = if qualify_renderer { BASE } else { version };
                let renderer = g.instance(
                    "renderer",
                    release,
                    &[("accent", "*", BASE), ("palette", "*", STABLE_PALETTE)],
                );
                let range = if release == BASE { "^1" } else { "^2" };
                let host = g.instance("host", version, &[("renderer", range, &renderer)]);
                if qualified && version == ADDED {
                    if qualify_renderer {
                        g.snapshots[format!("host@{host}")]["dependencies"]["renderer"] =
                            format!("renderer@{renderer}").into();
                    } else {
                        g.snapshots[format!("renderer@{renderer}")]["dependencies"]["palette"] =
                            format!("palette@{STABLE_PALETTE}").into();
                    }
                }
                host
            })
        };
        let short = run(false);
        let full = run(true);
        assert!(short.documents_equal(&full));
        let doc = full.project().unwrap();
        let host = feature_host(doc);
        assert_eq!(host, root(doc, "stable", "host"));
        let renderer = edges(doc, "host", host)["renderer"].as_str().unwrap();
        assert_eq!(edges(doc, "renderer", renderer)["palette"], STABLE_PALETTE);
    }
}

#[test]
fn a_peer_range_belongs_to_the_package_that_declares_it() {
    for forwarded in [false, true] {
        let out = converge_plugin(
            false,
            forwarded.then_some(("renderer", ADDED)),
            |g, version| {
                let renderer = g.instance("renderer", version, &[]);
                if forwarded {
                    let range = if version == BASE { "^1" } else { "^2" };
                    let bridge = g.instance("bridge", version, &[("renderer", range, &renderer)]);
                    let host = g.instance("host", version, &[("renderer", range, &renderer)]);
                    // The host receives the renderer through its ordinary bridge.
                    g.packages[format!("host@{version}")]
                        .as_object_mut()
                        .unwrap()
                        .remove("peerDependencies");
                    g.snapshots[format!("host@{host}")] = json!({"dependencies":{"bridge":bridge},"transitivePeerDependencies":["renderer"]});
                    host
                } else {
                    // The stable install selected renderer@1 under an unmet ^2 range.
                    g.instance("host", version, &[("renderer", "^2", &renderer)])
                }
            },
        );
        let doc = out.project().unwrap();
        let owner = edges(doc, "host", feature_host(doc));
        if forwarded {
            let bridge = owner["bridge"].as_str().unwrap();
            assert_eq!(edges(doc, "bridge", bridge)["renderer"], ADDED);
            assert_eq!(root(doc, "feature", "renderer"), ADDED);
        } else {
            assert_eq!(owner["renderer"], ADDED);
        }
    }
}

#[test]
fn one_inherited_renderer_release_can_represent_two_concrete_palettes() {
    for supplied in [None, Some(WORKSPACE_PALETTE)] {
        let out = converge_plugin(true, supplied.map(|v| ("palette", v)), |g, version| {
            g.instance("palette", STABLE_PALETTE, &[]);
            let stable = g.instance("renderer", BASE, &[("palette", "*", STABLE_PALETTE)]);
            if version == BASE {
                return g.instance("host", BASE, &[("renderer", "^1", &stable)]);
            }
            g.instance("palette", WORKSPACE_PALETTE, &[]);
            let other = g.instance("renderer", BASE, &[("palette", "*", WORKSPACE_PALETTE)]);
            let left = g.instance("left", BASE, &[("renderer", "^1", &other)]);
            let right = g.instance("right", BASE, &[("renderer", "^1", &stable)]);
            let host = g.instance("host", ADDED, &[("renderer", "^1", &other)]);
            g.packages["host@2.0.0"]
                .as_object_mut()
                .unwrap()
                .remove("peerDependencies");
            g.snapshots[format!("host@{host}")] = json!({"dependencies":{"left":left,"right":right},"transitivePeerDependencies":["renderer"]});
            host
        });
        let doc = out.project().unwrap();
        let host = feature_host(doc);
        let deps = edges(doc, "host", host);
        if let Some(palette) = supplied {
            for (name, expected) in [("left", palette), ("right", STABLE_PALETTE)] {
                let child = deps[name].as_str().unwrap();
                let renderer = edges(doc, name, child)["renderer"].as_str().unwrap();
                assert_eq!(edges(doc, "renderer", renderer)["palette"], expected);
            }
        } else {
            assert_eq!(host, root(doc, "stable", "host"));
            assert_eq!(
                edges(doc, "renderer", deps["renderer"].as_str().unwrap())["palette"],
                STABLE_PALETTE
            );
        }
    }
}
