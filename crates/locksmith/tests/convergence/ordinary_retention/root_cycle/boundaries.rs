use super::{Lockfile, Value, WorkspaceConfig, change, input, parse, resolved};
use locksmith::{ConvergeOptions, LockfileError, converge};
use serde_json::json;
use sha2::{Digest, Sha256};

const WRAPPER_PIN: &str = "1.0.0(renderer@2.0.0)";
const WRAPPER: &str = "adapter@1.0.0(renderer@2.0.0)";

fn checked_input(doc: Value) -> Lockfile {
    let lock = parse(doc);
    lock.validate(Default::default()).unwrap();
    lock
}

fn cycle_inputs(edit: impl Fn(&mut Value, &mut Value, bool, &str)) -> [(Lockfile, Value); 2] {
    [false, true].map(|installed| {
        let (source, mut manifest) =
            input(installed, if installed { "^1 || ^2" } else { "^1" }, false);
        let mut doc = source.project().unwrap().clone();
        let version = if installed { "1.1.0" } else { "1.0.0" };
        edit(&mut doc, &mut manifest, installed, version);
        (checked_input(doc), manifest)
    })
}

fn resolve_cycle(
    [(base, before), (native, after)]: &[(Lockfile, Value); 2],
) -> Result<Lockfile, LockfileError> {
    resolved(base, native, before, after, false)
}

fn shared_wrapper_conflict(result: Result<Lockfile, LockfileError>) {
    let Err(LockfileError::Conflicts(conflicts)) = result else {
        panic!("expected a conflict on the shared wrapper");
    };
    assert!(
        conflicts
            .iter()
            .any(|conflict| conflict.path == ["snapshots", WRAPPER])
    );
}

#[test]
fn an_optional_wrapper_edge_or_another_package_loading_the_wrapper_prevents_joint_reuse() {
    let optional = cycle_inputs(|doc, _, _, _| {
        let body = &mut doc["snapshots"][WRAPPER];
        let edge = body
            .as_object_mut()
            .unwrap()
            .remove("dependencies")
            .unwrap();
        body["optionalDependencies"] = edge;
    });
    shared_wrapper_conflict(resolve_cycle(&optional));

    let independent = cycle_inputs(|doc, manifest, _, _| {
        manifest["devDependencies"]["external"] = "1.0.0".into();
        doc["importers"]["."]["devDependencies"]["external"] =
            json!({"specifier":"1.0.0","version":"1.0.0"});
        doc["packages"]["external@1.0.0"] = json!({"resolution":{"integrity":"sha512-external"}});
        doc["snapshots"]["external@1.0.0"] = json!({"dependencies":{"adapter":WRAPPER_PIN}});
    });
    shared_wrapper_conflict(resolve_cycle(&independent));
}

#[test]
fn a_range_or_two_dependency_groups_do_not_witness_one_exact_root_upgrade() {
    let range = cycle_inputs(|doc, manifest, _, version| {
        let specifier = format!("~{version}");
        doc["importers"]["."]["devDependencies"]["tools"]["specifier"] = specifier.clone().into();
        manifest["devDependencies"]["tools"] = specifier.into();
    });
    shared_wrapper_conflict(resolve_cycle(&range));
    let separate_groups = cycle_inputs(|doc, manifest, _, _| {
        let importer = &mut doc["importers"]["."];
        let wrapper = importer["devDependencies"]
            .as_object_mut()
            .unwrap()
            .remove("adapter")
            .unwrap();
        importer["dependencies"]["adapter"] = wrapper;
        let declaration = manifest["devDependencies"]
            .as_object_mut()
            .unwrap()
            .remove("adapter")
            .unwrap();
        manifest["dependencies"]["adapter"] = declaration;
    });
    shared_wrapper_conflict(resolve_cycle(&separate_groups));
}

#[test]
fn an_implementation_patch_or_a_changed_wrapper_override_needs_its_own_resolution() {
    let contents = "diff --git a/index.js b/index.js\n--- a/index.js\n+++ b/index.js\n@@ -1 +1 @@\n-module.exports = 1\n+module.exports = 2\n";
    let hash = format!("{:x}", Sha256::digest(contents.as_bytes()));
    let patched = cycle_inputs(|doc, _, installed, version| {
        doc["patchedDependencies"] =
            json!({"tools@1.1.0":{"hash":hash,"path":"patches/tools.patch"}});
        if installed {
            let pin = format!("{version}(patch_hash={hash})(renderer@2.0.0)");
            let old = format!("tools@{version}(renderer@2.0.0)");
            let record = doc["snapshots"]
                .as_object_mut()
                .unwrap()
                .remove(&old)
                .unwrap();
            doc["snapshots"][format!("tools@{pin}")] = record;
            doc["snapshots"][WRAPPER]["dependencies"]["tools"] = pin.clone().into();
            doc["importers"]["."]["devDependencies"]["tools"]["version"] = pin.into();
        }
    });
    let [(base, before), (native, after)] = &patched;
    let config = WorkspaceConfig::from_pnpm(
        &json!({"patchedDependencies":{"tools@1.1.0":"patches/tools.patch"}}),
    )
    .unwrap();
    let patches =
        std::collections::BTreeMap::from([("patches/tools.patch".into(), contents.into())]);
    shared_wrapper_conflict(converge(
        base,
        native,
        &[change(".", before, after)],
        ConvergeOptions {
            configuration: Some(&config),
            patches: Some(&patches),
            ..Default::default()
        },
    ));

    let overrides = cycle_inputs(|doc, _, _, version| {
        doc["overrides"] = json!({"adapter>tools":version});
    });
    shared_wrapper_conflict(resolve_cycle(&overrides));
}

#[test]
fn restoring_an_ordinary_child_of_the_new_implementation_invalidates_the_cycle_witness() {
    for changed_child in [false, true] {
        let locks = cycle_inputs(|doc, _, installed, version| {
            // The older installation still records the next tools release with codec@1.0.
            // A separate importer makes that codec eligible for ordinary dependency reuse.
            doc["importers"]["codec-stable"] =
                json!({"dependencies":{"codec":{"specifier":"1.0.0","version":"1.0.0"}}});
            for codec in ["1.0.0", "1.1.0"] {
                doc["packages"][format!("codec@{codec}")] =
                    json!({"resolution":{"integrity":format!("sha512-codec-{codec}")}});
                doc["snapshots"][format!("codec@{codec}")] = json!({});
            }
            let current = format!("tools@{version}(renderer@2.0.0)");
            let codec = if installed && changed_child {
                "1.1.0"
            } else {
                "1.0.0"
            };
            doc["snapshots"][current]["dependencies"]["codec"] = codec.into();
            if !installed {
                let (next, _) = input(true, "^1 || ^2", false);
                let next = next.project().unwrap();
                let key = "tools@1.1.0(renderer@2.0.0)";
                doc["packages"]["tools@1.1.0"] = next["packages"]["tools@1.1.0"].clone();
                doc["snapshots"][key] = next["snapshots"][key].clone();
                doc["snapshots"][key]["dependencies"]["codec"] = "1.0.0".into();
            }
        });
        let result = resolve_cycle(&locks);
        if changed_child {
            shared_wrapper_conflict(result);
        } else {
            let result = result.unwrap();
            let doc = result.project().unwrap();
            let pin = &doc["importers"]["."]["devDependencies"]["tools"]["version"];
            assert_eq!(doc["snapshots"][WRAPPER]["dependencies"]["tools"], *pin);
            assert_eq!(
                doc["snapshots"]["tools@1.1.0(renderer@2.0.0)"]["dependencies"]["codec"],
                "1.0.0"
            );
        }
    }
}

#[test]
fn a_v13_cycle_accepts_a_direct_renderer_and_an_absent_optional_peer() {
    for linked in [false, true] {
        let [(base, before), (native, after)] = [false,true].map(|installed| {
            let version = if installed { "1.1.0" } else { "1.0.0" };
            let range = if installed { "^1 || ^2" } else { "^1" };
            let manifest = json!({"engines":{"node":"^20.9.0 || >=22.0.0"},
                "devDependencies":{"adapter":"1.0.0","tools":version,"renderer":"2.0.0"}});
            let mut doc = json!({"lockfileVersion":"13.0","settings":{"dedupePeers":true,"autoInstallPeers":true,"excludeLinksFromLockfile":false},
                "projects":{".":{"devDependencies":manifest["devDependencies"]},"icons":{}},
                "packages":{"adapter@1.0.0":{"integrity":"sha512-adapter","dependencies":{"tools":version},
                    "peerDependencies":{"renderer":{"version":"2.0.0","below":true}}},
                    format!("tools@{version}"):{"integrity":format!("sha512-tools-{version}"),"dependencies":{"adapter":"1.0.0"},
                        "engines":{"node":if installed {"^18.20.5 || ^20.9.0 || >=22.0.0"} else {"^18.20.4 || ^20.9.0 || >=22.0.0"}},
                        "peerDependencies":{"renderer":{"specifier":range,"version":"2.0.0","optional":true}}},
                    "renderer@2.0.0":{"integrity":"sha512-renderer"}}});
            doc["packages"][format!("tools@{version}")]["peerDependencies"]["icons"] = if linked {
                json!({"specifier":"*","version":"link:icons"})
            } else { json!({"specifier":"*","optional":true}) };
            (checked_input(doc), manifest)
        });
        let config = WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
        let result = converge(
            &base,
            &native,
            &[change(".", &before, &after)],
            ConvergeOptions {
                configuration: Some(&config),
                ..Default::default()
            },
        );
        if linked {
            shared_wrapper_conflict(result);
        } else {
            let result = result.unwrap();
            let doc = result.project().unwrap();
            assert_eq!(
                doc["snapshots"][WRAPPER]["dependencies"]["tools"],
                doc["importers"]["."]["devDependencies"]["tools"]["version"]
            );
        }
    }
}

#[test]
fn a_required_exact_root_supplies_its_own_node_floor_for_the_complete_cycle() {
    let pair = cycle_inputs(|_, manifest, _, _| {
        manifest["engines"]["node"] = ">=18".into();
    });
    let out = resolve_cycle(&pair).unwrap();
    let doc = out.project().unwrap();
    assert_eq!(
        doc["snapshots"][WRAPPER]["dependencies"]["tools"],
        doc["importers"]["."]["devDependencies"]["tools"]["version"]
    );
    let unpaired = cycle_inputs(|doc, manifest, _, _| {
        manifest["engines"]["node"] = ">=18".into();
        let pin = doc["importers"]["."]["devDependencies"]
            .as_object_mut()
            .unwrap()
            .remove("adapter")
            .unwrap();
        doc["importers"]["."]["dependencies"] = json!({"adapter":pin});
        manifest["devDependencies"]
            .as_object_mut()
            .unwrap()
            .remove("adapter");
        manifest["dependencies"] = json!({"adapter":"1.0.0"});
    });
    shared_wrapper_conflict(resolve_cycle(&unpaired));
}

#[test]
fn an_exact_npm_peer_alias_must_name_the_provider_loaded_by_the_implementation() {
    for at in [
        "npm:transport-next@3.0.0",
        "npm:other@3.0.0",
        "npm:transport-next@4.0.0",
    ] {
        let pair = cycle_inputs(|doc, manifest, installed, version| {
            let raw = "transport-next@3.0.0";
            let wrapper = format!("1.0.0(renderer@2.0.0)({raw})");
            let implementation = format!("{version}(renderer@2.0.0)({raw})");
            let s = doc["snapshots"].as_object_mut().unwrap();
            let mut wrap = s.remove(WRAPPER).unwrap();
            let mut imp = s
                .remove(&format!("tools@{version}(renderer@2.0.0)"))
                .unwrap();
            wrap["dependencies"]["tools"] = implementation.clone().into();
            wrap["transitivePeerDependencies"] = json!(["renderer", "transport"]);
            imp["dependencies"]["adapter"] = wrapper.clone().into();
            imp["dependencies"]["transport"] = raw.into();
            s.insert(format!("adapter@{wrapper}"), wrap);
            s.insert(format!("tools@{implementation}"), imp);
            s.insert(raw.into(), json!({}));
            doc["packages"][raw] = json!({"resolution":{"integrity":"sha512-transport-next"}});
            doc["packages"][format!("tools@{version}")]["peerDependencies"]["transport"] =
                if installed {
                    at
                } else {
                    "npm:transport-next@3.0.0"
                }
                .into();
            let root = &mut doc["importers"]["."]["devDependencies"];
            root["adapter"]["version"] = wrapper.into();
            root["tools"]["version"] = implementation.into();
            root["transport"] = json!({"specifier":"npm:transport-next@3.0.0","version":raw});
            manifest["devDependencies"]["transport"] = "npm:transport-next@3.0.0".into();
        });
        let out = resolve_cycle(&pair);
        if at == "npm:transport-next@3.0.0" {
            let out = out.unwrap();
            let doc = out.project().unwrap();
            let root = &doc["importers"]["."]["devDependencies"];
            let imp = root["tools"]["version"].as_str().unwrap();
            let wrap = root["adapter"]["version"].as_str().unwrap();
            assert_eq!(
                doc["snapshots"][format!("adapter@{wrap}")]["dependencies"]["tools"],
                imp
            );
            assert_eq!(
                doc["snapshots"][format!("tools@{imp}")]["dependencies"]["transport"],
                "transport-next@3.0.0"
            );
        } else {
            assert!(matches!(out, Err(LockfileError::Conflicts(_))));
        }
    }
}
