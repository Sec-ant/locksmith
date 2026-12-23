use super::{
    ADDED, BASE, BTreeMap, MergeContext, MergeTarget, Value, WorkspaceConfig, check_paths, graph,
    json, manifest, merge, parse, pin,
};
use crate::change;
use locksmith::converge;

const LEFT: &str = "link:packages/left";
const RIGHT: &str = "link:packages/right";

#[derive(Clone, Copy, PartialEq)]
enum Supply {
    Registry,
    SharedRegistry,
    IndependentProject,
    SharedProject,
    SiblingProject,
    PublishedDirectory,
}

fn workspace(stable: bool, added: bool, supply: Supply) -> Value {
    let mut doc = graph(stable, added.then_some((BASE, ADDED, BASE)), ADDED);
    let linked = matches!(
        supply,
        Supply::IndependentProject
            | Supply::SharedProject
            | Supply::SiblingProject
            | Supply::PublishedDirectory
    );
    let second = if supply == Supply::PublishedDirectory {
        "left/dist"
    } else {
        "right"
    };
    for (project, registry, host, present) in [
        ("left", ADDED, BASE, stable),
        (second, BASE, ADDED, added && linked),
    ] {
        if project == second && !linked {
            continue;
        }
        if project != "left/dist" {
            doc["importers"][format!("packages/{project}")] = json!({});
        }
        if !present {
            continue;
        }
        let reference = format!("link:packages/{project}");
        let widget = format!("{BASE}(engine@packages+{})", project.replace('/', "+"));
        let host = &mut doc["snapshots"][format!("host@{host}")]["dependencies"];
        host["engine"] = reference.clone().into();
        host["widget"] = widget.clone().into();
        let records = doc["snapshots"].as_object_mut().unwrap();
        records.remove(&format!("widget@{BASE}(engine@{registry})"));
        records.insert(
            format!("widget@{widget}"),
            json!({"dependencies":{"engine":reference}}),
        );
        records.remove(&format!("engine@{registry}"));
        doc["packages"]
            .as_object_mut()
            .unwrap()
            .remove(&format!("engine@{registry}"));
    }
    if matches!(supply, Supply::SharedProject | Supply::PublishedDirectory) {
        let protocol = if supply == Supply::PublishedDirectory {
            "link"
        } else {
            "workspace"
        };
        for (id, project) in [("apps/new", second), ("apps/stable", "left")] {
            let path = format!("../../packages/{project}");
            doc["importers"][id]["dependencies"]["engine"] =
                pin(&format!("{protocol}:{path}"), &format!("link:{path}"));
        }
    }
    if supply == Supply::PublishedDirectory {
        doc["importers"]["packages/left"]["publishDirectory"] = "dist".into();
    }
    if supply == Supply::SharedRegistry {
        doc["importers"]["apps/new"]["dependencies"]["engine"] = pin(BASE, BASE);
        doc["snapshots"]["engine@1.0.0"] = json!({});
        doc["packages"]["engine@1.0.0"] = json!({"resolution":{"integrity":"sha512-engine"}});
    }
    if supply == Supply::SiblingProject {
        doc["importers"]["apps/new"]["dependencies"]["observer"] = pin(BASE, BASE);
        doc["packages"]["observer@1.0.0"] = json!({"resolution":{"integrity":"sha512-observer"}});
        doc["snapshots"]["observer@1.0.0"] = json!({"dependencies":{"engine":RIGHT}});
    }
    doc
}

fn resolve_both(
    make: impl Fn(bool, bool) -> Value,
    project_manifest: impl Fn(&Value, &str) -> Value,
) -> [locksmith::Lockfile; 2] {
    let target = make(true, false);
    let installed = make(true, true);
    let manifests = |doc: &Value| -> BTreeMap<String, Value> {
        doc["importers"]
            .as_object()
            .unwrap()
            .keys()
            .map(|id| (id.clone(), project_manifest(doc, id)))
            .collect()
    };
    let before = manifests(&target);
    let after = manifests(&installed);
    let changes: Vec<_> = after
        .iter()
        .map(|(id, m)| change(id, &before[id], m))
        .collect();
    let target = parse(target);
    let installed = parse(installed);
    let output = converge(&target, &installed, &changes, Default::default()).unwrap();
    assert!(
        converge(&target, &output, &changes, Default::default())
            .unwrap()
            .documents_equal(&output)
    );

    let config = WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
    let merge_context = MergeContext {
        target: MergeTarget::Ours,
        manifests: &after,
        configuration: &config,
        configurations: [&config; 3],
        patches: &BTreeMap::new(),
        registry: None,
    };
    let merged = merge(
        &parse(make(false, false)),
        &target,
        &parse(make(false, true)),
        Some(&merge_context),
    )
    .unwrap();
    [output, merged]
}

fn check(version: &str, supply: Supply, expected_host: &str, expected_engine: &str) {
    let locks = resolve_both(
        |s, a| workspace(s, a, supply),
        |doc, id| match id {
            "packages/left" if supply == Supply::PublishedDirectory => {
                json!({"name":"engine","version":version,"publishConfig":{"directory":"dist"}})
            }
            "packages/left" => json!({"name":"engine","version":version}),
            "packages/right" => json!({"name":"engine","version":BASE}),
            _ => manifest(doc, id),
        },
    );
    for lock in locks {
        check_paths(&lock, LEFT, expected_host, expected_engine);
        if supply == Supply::SiblingProject {
            let doc = lock.project().unwrap();
            assert_eq!(
                super::loaded(doc, "apps/new", &["observer", "engine"]),
                Some(expected_engine)
            );
        }
    }
}

#[test]
fn adopting_a_linked_peer_checks_the_version_of_the_workspace_project() {
    check(ADDED, Supply::Registry, ADDED, BASE);
    check(BASE, Supply::Registry, BASE, LEFT);
}

#[test]
fn a_lock_without_the_linked_projects_manifest_cannot_witness_a_new_compatible_binding() {
    let preferred = workspace(true, false, Supply::Registry);
    let incoming = workspace(true, true, Supply::Registry);
    let out = super::installed_workspaces(&preferred, &incoming, &["apps/new"]);
    check_paths(&out, LEFT, ADDED, BASE);
}

#[test]
fn two_workspace_projects_at_the_same_version_preserve_the_link_shared_with_the_adopter() {
    check(BASE, Supply::SharedProject, ADDED, RIGHT);
}

#[test]
fn equivalent_link_paths_keep_the_instance_already_shared_with_the_project() {
    let make = |stable, added| {
        let mut doc = workspace(stable, added, Supply::SharedProject);
        doc["importers"]["apps/new"]["dependencies"]["engine"] =
            pin("link:../../packages/left", "link:../../packages/left");
        if added {
            let same = "link:packages/right/../left";
            let widget = "1.1.0(engine@packages+left)";
            doc["packages"]["widget@1.1.0"] = doc["packages"]["widget@1.0.0"].clone();
            doc["snapshots"]
                .as_object_mut()
                .unwrap()
                .remove("widget@1.0.0(engine@packages+right)")
                .unwrap();
            doc["snapshots"][format!("widget@{widget}")] = json!({"dependencies":{"engine":same}});
            doc["snapshots"]["host@2.0.0"]["dependencies"] = json!({"widget":widget,"engine":same});
        }
        doc
    };
    for out in resolve_both(make, |doc, id| match id {
        "packages/left" | "packages/right" => json!({"name":"engine","version":BASE}),
        _ => manifest(doc, id),
    }) {
        check_paths(&out, LEFT, BASE, LEFT);
    }
}

#[test]
fn explicit_links_to_a_workspace_and_its_publish_directory_are_distinct_instances() {
    check(
        BASE,
        Supply::PublishedDirectory,
        ADDED,
        "link:packages/left/dist",
    );
}

#[test]
fn adopting_a_publish_directory_requires_its_own_manifest_version() {
    const DIST: &str = "link:packages/left/dist";
    const WIDGET: &str = "1.0.0(engine@packages+left+dist)";
    for (dist_version, expected_host) in [(None, ADDED), (Some(ADDED), ADDED), (Some(BASE), BASE)] {
        let make = |stable, added| {
            let mut doc = workspace(stable, added, Supply::Registry);
            doc["importers"]["packages/left"]["publishDirectory"] = "dist".into();
            if dist_version.is_some() {
                doc["importers"]["packages/left/dist"] = json!({});
            }
            if stable {
                let records = doc["snapshots"].as_object_mut().unwrap();
                records
                    .remove("widget@1.0.0(engine@packages+left)")
                    .unwrap();
                records.insert(
                    format!("widget@{WIDGET}"),
                    json!({"dependencies":{"engine":DIST}}),
                );
                records["host@1.0.0"]["dependencies"] = json!({"widget":WIDGET,"engine":DIST});
            }
            doc
        };
        let locks = resolve_both(make, |doc, id| match id {
            "packages/left" => {
                json!({"name":"engine","version":"1.1.0","publishConfig":{"directory":"dist"}})
            }
            "packages/left/dist" => json!({"name":"engine","version":dist_version.unwrap()}),
            _ => manifest(doc, id),
        });
        for output in locks {
            output.validate(Default::default()).unwrap();
            check_paths(
                &output,
                DIST,
                expected_host,
                if expected_host == BASE { DIST } else { BASE },
            );
        }
    }
}

#[test]
fn a_workspace_link_cannot_replace_the_registry_instance_the_project_and_peer_share() {
    check(BASE, Supply::SharedRegistry, ADDED, BASE);
}

#[test]
fn a_transitive_workspace_peer_keeps_the_directory_shared_with_another_dependency() {
    check(BASE, Supply::SiblingProject, ADDED, RIGHT);
}

#[test]
fn automatic_peers_can_reuse_another_compatible_workspace_project_without_an_explicit_supplier() {
    check(BASE, Supply::IndependentProject, BASE, LEFT);
}
