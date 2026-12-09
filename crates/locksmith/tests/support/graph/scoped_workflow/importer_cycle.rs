use super::super::scopes::{edge_reference, trace_path};
use super::*;

// In these native locks the layer owns plugin and partner under its local
// host, but their reciprocal peer edges point back to workspace providers.
fn install(graph: &ScopedGraph, scopes: &[Scope], leaf: u8) -> Lockfile {
    let mut doc = graph.lock(scopes, leaf).project().unwrap().clone();
    for i in 0..scopes.len() {
        let importer = &doc["importers"][format!("apps/w{i}")]["dependencies"];
        let local = inner_layer(&doc, i, graph.shadow.len());
        let rewrites = [("plugin", "partner"), ("partner", "plugin")].map(|(name, peer)| {
            let key = format!("{name}@{}", local[name].as_str().unwrap());
            (key, peer, importer[peer]["version"].clone())
        });
        for (key, peer, reference) in rewrites {
            doc["snapshots"][key]["dependencies"][peer] = reference;
        }
    }
    Lockfile::parse(&doc.to_string()).unwrap()
}

fn inner_layer(doc: &Value, workspace: usize, depth: usize) -> &Value {
    let mut parent = &doc["importers"][format!("apps/w{workspace}")]["dependencies"];
    for index in 0..depth {
        let layer = format!("layer-{index}");
        let reference = edge_reference(&parent[&layer], index == 0).unwrap();
        parent = &doc["snapshots"][format!("{layer}@{reference}")]["dependencies"];
    }
    parent
}

fn use_local_siblings(doc: &mut Value, depth: usize) {
    let local = inner_layer(doc, 0, depth).clone();
    for (consumer, provider) in [("partner", "plugin"), ("plugin", "partner")] {
        let key = format!("{consumer}@{}", local[consumer].as_str().unwrap());
        doc["snapshots"][key]["dependencies"][provider] = local[provider].clone();
    }
}

fn topology(shadow: u8) -> ScopedGraph {
    ScopedGraph {
        shadow: vec![Some(shadow)],
        cycle: true,
        auto_install: false,
        reverse_overrides: false,
        last_override_wins: false,
    }
}

fn assert_graph(doc: &Value, scopes: &[Scope], shadow: u8, leaf: u8) {
    for (i, scope) in scopes.iter().enumerate() {
        let id = format!("apps/w{i}");
        let mut observations = vec![(id.clone(), vec!["accent".into()], scope.accent.map(version))];
        for (name, peer) in [("plugin", "partner"), ("partner", "plugin")] {
            for (path, minor) in [
                (vec!["leaf"], leaf),
                (vec![name, "host"], scope.host),
                (vec!["layer-0", name, "host"], shadow),
                (vec!["layer-0", name, peer, "host"], scope.host),
            ] {
                observations.push((
                    id.clone(),
                    path.into_iter().map(str::to_owned).collect(),
                    Some(version(minor)),
                ));
            }
            for path in [
                vec![name, "accent"],
                vec!["layer-0", name, "accent"],
                vec!["layer-0", name, peer, "accent"],
            ] {
                observations.push((
                    id.clone(),
                    path.into_iter().map(str::to_owned).collect(),
                    scope.accent.map(version),
                ));
            }
        }
        assert_observations(doc, observations);
    }
}

fn assert_workspace_cycle_edges(doc: &Value, id: &str) {
    // Full references distinguish same-release cycle members and retain
    // runner-specific peer suffixes.
    for (name, peer) in [("plugin", "partner"), ("partner", "plugin")] {
        let root = trace_path(doc, id, &[peer.to_owned()]);
        let local = trace_path(doc, id, &["layer-0".into(), name.into(), peer.into()]);
        assert_eq!(
            local[2], root[0],
            "{id}: {name} back-edge must select {peer}"
        );
    }
}

fn assert_workspace_cycle_reentry(doc: &Value) {
    for (name, peer) in [("plugin", "partner"), ("partner", "plugin")] {
        let root = trace_path(doc, "apps/w0", &[name.into()]);
        let cycle_path = ["layer-0", name, peer, name].map(str::to_owned);
        let cycle = trace_path(doc, "apps/w0", &cycle_path);
        assert_eq!(
            cycle[3], root[0],
            "cyclic re-entry selects the workspace {name}"
        );
        assert_ne!(cycle[1], root[0], "local {name} has a distinct instance");
    }
}

#[test]
fn each_workspace_keeps_its_witnessed_cyclic_provider_across_a_local_shadow() {
    let graph = topology(0);
    let base = [
        Scope {
            host: 0,
            accent: Some(0),
        },
        Scope {
            host: 1,
            accent: None,
        },
    ];
    let left = [Scope { host: 2, ..base[0] }, base[1]];
    let right = [
        base[0],
        Scope {
            accent: Some(1),
            ..base[1]
        },
    ];
    let both = [left[0], right[1]];
    let cfg = WorkspaceConfig::from_pnpm(&graph.configuration()).unwrap();
    let old = install(&graph, &base, 0);
    let ours = install(&graph, &left, 0);
    let theirs = install(&graph, &right, 0);
    let witness = install(&graph, &both, 2);
    assert_graph(old.project().unwrap(), &base, 0, 0);
    assert_graph(witness.project().unwrap(), &both, 0, 2);
    assert_workspace_cycle_reentry(witness.project().unwrap());
    let plain = merge(&old, &ours, &theirs, None).unwrap();
    assert_graph(plain.project().unwrap(), &both, 0, 0);
    assert_workspace_cycle_reentry(plain.project().unwrap());
    let manifests = graph.manifests(&both);
    let before = graph.manifests(&base);
    for target in [MergeTarget::Ours, MergeTarget::Theirs] {
        let context = MergeContext {
            target,
            manifests: &manifests,
            configuration: &cfg,
            configurations: [&cfg; 3],
            patches: &Default::default(),
            registry: None,
        };
        let out = merge(&old, &ours, &theirs, Some(&context)).unwrap();
        assert_graph(out.project().unwrap(), &both, 0, 0);
        assert_workspace_cycle_reentry(out.project().unwrap());
    }
    let changes = ["apps/w0", "apps/w1"].map(|id| ManifestChange {
        importer: id,
        before: before.get(id),
        after: manifests.get(id),
    });
    let options = ConvergeOptions {
        baseline_configuration: Some(&cfg),
        configuration: Some(&cfg),
        ..Default::default()
    };
    let out = converge(&old, &witness, &changes, options).unwrap();
    assert_graph(out.project().unwrap(), &both, 0, 0);
    assert_workspace_cycle_reentry(out.project().unwrap());

    // Also change a visible binding of the layer itself. This forces the
    // joint projection of both siblings before their back edges can settle.
    let graph = topology(1);
    let base = [
        Scope {
            host: 0,
            accent: None,
        },
        Scope {
            host: 1,
            accent: Some(1),
        },
    ];
    let final_scopes = [
        base[0],
        Scope {
            host: 0,
            accent: Some(0),
        },
    ];
    let before = graph.manifests(&base);
    let after = graph.manifests(&final_scopes);
    let out = converge(
        &install(&graph, &base, 0),
        &install(&graph, &final_scopes, 2),
        &[ManifestChange {
            importer: "apps/w1",
            before: before.get("apps/w1"),
            after: after.get("apps/w1"),
        }],
        options,
    )
    .unwrap();
    assert_graph(out.project().unwrap(), &final_scopes, 1, 0);
}

#[test]
fn a_new_workspace_does_not_witness_peer_bindings_in_a_branch_where_it_is_absent() {
    let graph = topology(1);
    let mut cfg = WorkspaceConfig::from_pnpm(&graph.configuration()).unwrap();
    cfg.resolution.workspace_root_peers = true;
    let old = Scope {
        host: 0,
        accent: Some(0),
    };
    let new = Scope { host: 2, ..old };
    let branch = |scope: Scope, added: bool| {
        let mut doc = install(&graph, &[scope], 0).project().unwrap().clone();
        let source = doc["importers"]
            .as_object_mut()
            .unwrap()
            .remove("apps/w0")
            .unwrap();
        doc["importers"]["."] = source;
        if added {
            doc["importers"]["apps/added"] = json!({"dependencies":{"leaf":{"specifier":"^1.0.0","version":"1.0.0"},"layer-0":doc["importers"]["."]["dependencies"]["layer-0"]}});
        }
        Lockfile::parse(&doc.to_string()).unwrap()
    };
    let baseline = branch(old, false);
    let right = branch(new, true);
    let mut projects = graph.manifests(&[old]);
    let root = projects.remove("apps/w0").unwrap();
    projects.insert(".".into(), root);
    for name in ["added", "final-only"] {
        projects.insert(
            format!("apps/{name}"),
            json!({"name":name,"dependencies":{"leaf":"^1.0.0","layer-0":"1.0.0"}}),
        );
    }
    let context = MergeContext {
        target: MergeTarget::Theirs,
        manifests: &projects,
        configurations: [&cfg; 3],
        configuration: &cfg,
        patches: &Default::default(),
        registry: None,
    };
    let out = merge(&baseline, &baseline, &right, Some(&context)).unwrap();
    let checks = [
        (".", vec!["layer-0", "plugin", "partner", "host"]),
        ("apps/added", vec!["layer-0", "plugin", "partner", "host"]),
        (
            "apps/final-only",
            vec!["layer-0", "plugin", "partner", "host"],
        ),
        ("apps/added", vec!["leaf"]),
    ]
    .map(|(id, path)| {
        (
            id.into(),
            path.into_iter().map(str::to_owned).collect(),
            Some("1.0.0".into()),
        )
    });
    assert_observations(out.project().unwrap(), checks.into());
}

#[test]
fn incompatible_workspace_witnesses_for_one_flattened_instance_require_resolution() {
    let graph = topology(1);
    let old = Scope {
        host: 0,
        accent: Some(0),
    };
    let new = Scope { host: 2, ..old };
    let baseline = install(&graph, &[old, old], 0);
    let alternative = install(&graph, &[new, new], 0);
    let manifests = graph.manifests(&[new, old]);
    let cfg = WorkspaceConfig::from_pnpm(&graph.configuration()).unwrap();
    let context = MergeContext {
        target: MergeTarget::Ours,
        manifests: &manifests,
        configuration: &cfg,
        configurations: [&cfg; 3],
        patches: &Default::default(),
        registry: None,
    };
    let error = merge(&baseline, &alternative, &baseline, Some(&context)).unwrap_err();
    assert!(
        matches!(error, LockfileError::ResolutionRequired{ref path,..} if path.first().is_some_and(|p| p=="snapshots")),
        "{error}"
    );
}

#[test]
fn a_shared_peer_uses_the_layout_accepted_by_both_workspaces() {
    let graph = topology(0);
    let first = Scope {
        host: 1,
        accent: Some(0),
    };
    let old = [first, Scope { host: 0, ..first }];
    let changed = [first, Scope { host: 2, ..first }];
    let base = install(&graph, &old, 0);
    let alternate = install(&graph, &changed, 0);
    let cfg = WorkspaceConfig::from_pnpm(&graph.configuration()).unwrap();
    // w0 has the same providers on both sides, so either concrete layout
    // works there. w1 keeps its original providers and selects its layout.
    let manifests = graph.manifests(&old);
    let context = MergeContext {
        target: MergeTarget::Ours,
        manifests: &manifests,
        configuration: &cfg,
        configurations: [&cfg; 3],
        patches: &Default::default(),
        registry: None,
    };
    let out = merge(&base, &alternate, &base, Some(&context)).unwrap();
    let path = ["layer-0", "plugin", "partner", "host"].map(str::to_owned);
    assert_observations(
        out.project().unwrap(),
        ["apps/w0", "apps/w1"]
            .map(|id| (id.into(), path.clone().into(), Some(version(0))))
            .into(),
    );
}

#[test]
fn workspace_edits_split_an_implicitly_shared_optional_peer_scope() {
    for (shadow, old_host, new_host) in [(0, 0, 2), (2, 1, 0)] {
        let graph = ScopedGraph {
            auto_install: true,
            ..topology(shadow)
        };
        let declared = [
            Scope {
                host: old_host,
                accent: Some(0),
            },
            Scope {
                host: (old_host + 1) % 3,
                accent: None,
            },
        ];
        let implicit = |scopes: [Scope; 2], originally_local: bool| {
            let installed = [
                scopes[0],
                Scope {
                    accent: Some(0),
                    ..scopes[1]
                },
            ];
            let mut doc = install(&graph, &installed, 0).project().unwrap().clone();
            // Without w1's own accent, both workspaces reached one layer.
            // Its peer back edges used the local pair.
            doc["importers"]["apps/w1"]["dependencies"]
                .as_object_mut()
                .unwrap()
                .remove("accent");
            if originally_local {
                use_local_siblings(&mut doc, 1);
            }
            Lockfile::parse(&doc.to_string()).unwrap()
        };
        let old = implicit(declared, true);
        let final_scopes = [
            Scope {
                host: new_host,
                ..declared[0]
            },
            Scope {
                accent: Some(1),
                ..declared[1]
            },
        ];
        let before = graph.manifests(&declared);
        let after = graph.manifests(&final_scopes);
        let witness = install(&graph, &final_scopes, 2);
        let changes = ["apps/w0", "apps/w1"].map(|id| ManifestChange {
            importer: id,
            before: before.get(id),
            after: after.get(id),
        });
        let cfg = WorkspaceConfig::from_pnpm(&graph.configuration()).unwrap();
        let options = ConvergeOptions {
            baseline_configuration: Some(&cfg),
            configuration: Some(&cfg),
            ..Default::default()
        };
        let out = converge(&old, &witness, &changes, options).unwrap();
        assert_graph(out.project().unwrap(), &final_scopes, shadow, 0);
        let ours = implicit([final_scopes[0], declared[1]], false);
        let theirs = install(&graph, &[declared[0], final_scopes[1]], 0);
        for target in [MergeTarget::Ours, MergeTarget::Theirs] {
            let context = MergeContext {
                target,
                manifests: &after,
                configurations: [&cfg; 3],
                configuration: &cfg,
                patches: &Default::default(),
                registry: None,
            };
            let merged = merge(&old, &ours, &theirs, Some(&context)).unwrap();
            assert_graph(merged.project().unwrap(), &final_scopes, shadow, 0);
        }
    }
}

#[test]
fn a_matching_workspace_install_can_bind_a_cyclic_peer_to_the_inner_sibling() {
    let graph = ScopedGraph {
        shadow: vec![Some(2), Some(0)],
        ..topology(0)
    };
    let before = [
        Scope {
            host: 2,
            accent: Some(0),
        },
        Scope {
            host: 0,
            accent: None,
        },
    ];
    let after = [
        Scope {
            host: 1,
            ..before[0]
        },
        Scope {
            accent: Some(1),
            ..before[1]
        },
    ];
    let base = install(&graph, &before, 0);
    let mut fresh = install(&graph, &after, 2).project().unwrap().clone();
    use_local_siblings(&mut fresh, 2);
    let candidate = Lockfile::parse(&fresh.to_string()).unwrap();
    let old = graph.manifests(&before);
    let new = graph.manifests(&after);
    let changes = ["apps/w0", "apps/w1"].map(|id| ManifestChange {
        importer: id,
        before: old.get(id),
        after: new.get(id),
    });
    let cfg = WorkspaceConfig::from_pnpm(&graph.configuration()).unwrap();
    let options = ConvergeOptions {
        baseline_configuration: Some(&cfg),
        configuration: Some(&cfg),
        ..Default::default()
    };
    let out = converge(&base, &candidate, &changes, options).unwrap();
    let path = vec!["layer-0", "layer-1", "plugin", "partner", "host"]
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    for (lock, minor) in [(&base, 2), (&candidate, 0), (&out, 0)] {
        assert_observations(
            lock.project().unwrap(),
            vec![("apps/w0".into(), path.clone(), Some(version(minor)))],
        );
    }
    // The host release alone cannot distinguish two partners with different
    // providers or peer suffixes; check the exact selected inner sibling.
    let candidate_doc = candidate.project().unwrap();
    let output_doc = out.project().unwrap();
    let layer_path = ["layer-0", "layer-1"].map(str::to_owned);
    assert_eq!(
        trace_path(output_doc, "apps/w0", &layer_path),
        trace_path(candidate_doc, "apps/w0", &layer_path),
        "w0 selects the witnessed inner layer"
    );
    let candidate_local = inner_layer(candidate_doc, 0, graph.shadow.len());
    let output_local = inner_layer(output_doc, 0, graph.shadow.len());
    for name in ["plugin", "partner"] {
        assert_eq!(
            output_local[name], candidate_local[name],
            "w0's selected inner {name}"
        );
    }
    for lock in [&candidate, &out] {
        let doc = lock.project().unwrap();
        let local = inner_layer(doc, 0, graph.shadow.len());
        for (consumer, partner) in [("plugin", "partner"), ("partner", "plugin")] {
            let key = format!("{consumer}@{}", local[consumer].as_str().unwrap());
            assert_eq!(
                doc["snapshots"][key]["dependencies"][partner],
                local[partner]
            );
        }
    }
}

#[test]
fn equally_suitable_cyclic_peer_layouts_follow_the_merge_target_and_converge_baseline() {
    let graph = topology(0);
    let scopes = [Scope {
        host: 1,
        accent: Some(0),
    }];
    let imported = install(&graph, &scopes, 0);
    let local = graph.lock(&scopes, 0);
    let manifests = graph.manifests(&scopes);
    let cfg = WorkspaceConfig::from_pnpm(&graph.configuration()).unwrap();
    let check = |out: &Lockfile, expected_host| {
        let path = ["layer-0", "plugin", "partner", "host"].map(str::to_owned);
        assert_observations(
            out.project().unwrap(),
            vec![("apps/w0".into(), path.into(), Some(version(expected_host)))],
        );
    };
    check(&imported, 1);
    check(&local, 0);
    for (target, host) in [(MergeTarget::Ours, 0), (MergeTarget::Theirs, 1)] {
        let context = MergeContext {
            target,
            manifests: &manifests,
            configuration: &cfg,
            configurations: [&cfg; 3],
            patches: &Default::default(),
            registry: None,
        };
        check(
            &merge(&imported, &local, &imported, Some(&context)).unwrap(),
            host,
        );
    }
    for (base, candidate, expected) in [(&imported, &local, 1), (&local, &imported, 0)] {
        check(
            &converge(base, candidate, &[], Default::default()).unwrap(),
            expected,
        );
        // A manifest edit in an unrelated workspace needs only an ordinary leaf.
        let mut changed = candidate.project().unwrap().clone();
        changed["importers"]["apps/unrelated"] =
            json!({"dependencies":{"leaf":{"specifier":"1.0.0","version":"1.0.0"}}});
        let changed = Lockfile::parse(&changed.to_string()).unwrap();
        let manifest = json!({"dependencies":{"leaf":"1.0.0"}});
        let change = ManifestChange {
            importer: "apps/unrelated",
            before: None,
            after: Some(&manifest),
        };
        let out = converge(base, &changed, &[change], Default::default()).unwrap();
        check(&out, expected);
        assert_observations(
            out.project().unwrap(),
            vec![(
                "apps/unrelated".into(),
                vec!["leaf".into()],
                Some(version(0)),
            )],
        );
    }
}

#[test]
fn a_workspace_provider_cannot_transfer_a_concrete_peer_across_different_artifacts() {
    let graph = topology(0);
    let old = [
        Scope {
            host: 0,
            accent: Some(0),
        },
        Scope {
            host: 1,
            accent: None,
        },
    ];
    let left = [Scope { host: 2, ..old[0] }, old[1]];
    let right = [
        old[0],
        Scope {
            accent: Some(1),
            ..old[1]
        },
    ];
    let base = install(&graph, &old, 0);
    let theirs = install(&graph, &right, 0);
    let manifests = graph.manifests(&[left[0], right[1]]);
    let cfg = WorkspaceConfig::from_pnpm(&graph.configuration()).unwrap();
    let context = MergeContext {
        target: MergeTarget::Theirs,
        manifests: &manifests,
        configurations: [&cfg; 3],
        configuration: &cfg,
        patches: &Default::default(),
        registry: None,
    };
    for artifact in ["plugin@1.0.0", "partner@1.0.0"] {
        let mut ours = install(&graph, &left, 0).project().unwrap().clone();
        ours["packages"][artifact]["resolution"]["integrity"] = "sha512-other-artifact".into();
        let ours = Lockfile::parse(&ours.to_string()).unwrap();
        let error = merge(&base, &ours, &theirs, Some(&context)).unwrap_err();
        assert!(
            matches!(&error, LockfileError::ResolutionRequired{path,..}
                if (path.len()==4 && path[0]=="snapshots" && path[2]=="dependencies")
                    || path == &["packages", artifact, "resolution"]),
            "{error}"
        );
    }
}

#[test]
fn a_local_sibling_peer_keeps_its_host_when_workspace_edits_combine() {
    let graph = ScopedGraph {
        cycle: false,
        ..topology(0)
    };
    let original = Scope {
        host: 1,
        accent: Some(0),
    };
    let updated_host = Scope {
        host: 2,
        ..original
    };
    let updated_accent = Scope {
        accent: Some(1),
        ..original
    };
    let both = Scope {
        host: 2,
        accent: Some(1),
    };
    let branch = |scope: Scope, shared: bool| {
        let mut doc = graph.lock(&[scope], 0).project().unwrap().clone();
        let layer = format!(
            "layer-0@{}",
            doc["importers"]["apps/w0"]["dependencies"]["layer-0"]["version"]
                .as_str()
                .unwrap()
        );
        let plugin = if shared {
            doc["importers"]["apps/w0"]["dependencies"]["plugin"]["version"].clone()
        } else {
            inner_layer(&doc, 0, 1)["plugin"].clone()
        };
        let bridge = "1.0.0(plugin@1.0.0)";
        doc["snapshots"][layer]["dependencies"]["bridge"] = bridge.into();
        doc["packages"]["bridge@1.0.0"] =
            json!({"resolution":{"integrity":"sha512-bridge"},"peerDependencies":{"plugin":"1.x"}});
        doc["snapshots"][format!("bridge@{bridge}")] = json!({"dependencies":{"plugin":plugin}});
        if shared {
            let mut deps = doc["importers"]["apps/w0"]["dependencies"].clone();
            deps.as_object_mut().unwrap().remove("layer-0");
            deps["bridge"] = json!({"specifier":"1.0.0","version":bridge});
            doc["importers"]["apps/removed"] = json!({"dependencies":deps});
        }
        Lockfile::parse(&doc.to_string()).unwrap()
    };
    let manifests = graph.manifests(&[both]);
    let config = WorkspaceConfig::from_pnpm(&graph.configuration()).unwrap();
    let context = MergeContext {
        target: MergeTarget::Theirs,
        manifests: &manifests,
        configurations: [&config; 3],
        configuration: &config,
        patches: &Default::default(),
        registry: None,
    };
    // Before removal another workspace may have shared this bridge, with its
    // concrete plugin supplied by the importer. The surviving consumer gets
    // its plugin from the layer in the independently edited install.
    for shared in [false, true] {
        let merged = merge(
            &branch(original, shared),
            &branch(updated_host, shared),
            &branch(updated_accent, false),
            Some(&context),
        )
        .unwrap();
        let checks = [
            (vec!["plugin", "host"], 2),
            (vec!["layer-0", "bridge", "plugin", "host"], 0),
            (vec!["layer-0", "bridge", "plugin", "accent"], 1),
        ]
        .map(|(path, minor)| {
            (
                "apps/w0".into(),
                path.into_iter().map(str::to_owned).collect(),
                Some(version(minor)),
            )
        });
        let doc = merged.project().unwrap();
        assert_observations(doc, checks.into());
        let expected = branch(both, false);
        assert_eq!(
            doc["importers"],
            expected.project().unwrap()["importers"],
            "complete surviving workspace map"
        );
    }
}

#[test]
fn a_reinstalled_cyclic_peer_follows_the_retained_workspace_range_pin() {
    let graph = topology(1);
    let config = WorkspaceConfig::from_pnpm(&graph.configuration()).unwrap();
    let options = ConvergeOptions {
        baseline_configuration: Some(&config),
        configuration: Some(&config),
        ..Default::default()
    };
    let inputs = |host, accent, leaf| {
        let scopes = [Scope {
            host,
            accent: Some(accent),
        }];
        let mut manifests = graph.manifests(&scopes);
        manifests.get_mut("apps/w0").unwrap()["dependencies"]["host"] = "^1.0.0".into();
        let mut doc = install(&graph, &scopes, leaf).project().unwrap().clone();
        doc["importers"]["apps/w0"]["dependencies"]["host"]["specifier"] = "^1.0.0".into();
        (Lockfile::parse(&doc.to_string()).unwrap(), manifests)
    };
    let (fresh, after) = inputs(2, 1, 2);
    for host in [0, 1] {
        // With host 1.1, both roots also share a key with the local sibling.
        let (base, before) = inputs(host, 0, 0);
        let change = ManifestChange {
            importer: "apps/w0",
            before: before.get("apps/w0"),
            after: after.get("apps/w0"),
        };
        let out = converge(&base, &fresh, &[change], options).unwrap();
        assert_graph(
            out.project().unwrap(),
            &[Scope {
                host,
                accent: Some(1),
            }],
            1,
            0,
        );
        assert_workspace_cycle_edges(out.project().unwrap(), "apps/w0");
        assert_observations(
            out.project().unwrap(),
            vec![(
                "apps/w0".into(),
                ["layer-0", "plugin", "accent"].map(str::to_owned).into(),
                Some(version(1)),
            )],
        );
    }
}

#[test]
fn a_shared_cycle_uses_the_witnessed_provider_after_workspace_edits() {
    let graph = topology(1);
    let cfg = WorkspaceConfig::from_pnpm(&graph.configuration()).unwrap();
    let scope = |host, accent| Scope {
        host,
        accent: Some(accent),
    };
    let cycle = ["layer-0", "plugin", "partner", "host"].map(str::to_owned);

    for (previous, shared, host) in [
        // The edited workspace joins an existing layer whose partner is local.
        ([scope(0, 0), scope(1, 1)], [scope(2, 1), scope(1, 1)], 1),
        // Both consumers still share the layer. Its concrete partner follows
        // the second workspace, even when the first now has the local host.
        ([scope(0, 0), scope(0, 0)], [scope(1, 1), scope(0, 1)], 0),
    ] {
        let base = install(&graph, &previous, 0);
        let installed = install(&graph, &shared, 2);
        let before = graph.manifests(&previous);
        let after = graph.manifests(&shared);
        let changes: Vec<_> = before
            .iter()
            .filter(|(id, manifest)| after.get(*id) != Some(*manifest))
            .map(|(id, manifest)| ManifestChange {
                importer: id,
                before: Some(manifest),
                after: after.get(id),
            })
            .collect();
        let out = converge(
            &base,
            &installed,
            &changes,
            ConvergeOptions {
                baseline_configuration: Some(&cfg),
                configuration: Some(&cfg),
                ..Default::default()
            },
        )
        .unwrap();
        let witness = trace_path(installed.project().unwrap(), "apps/w0", &cycle);
        for lock in [&installed, &out] {
            let doc = lock.project().unwrap();
            assert_observations(
                doc,
                vec![
                    (
                        "apps/w0".into(),
                        vec!["host".into()],
                        Some(version(shared[0].host)),
                    ),
                    ("apps/w0".into(), cycle.clone().into(), Some(version(host))),
                    ("apps/w1".into(), cycle.clone().into(), Some(version(host))),
                ],
            );
            for id in ["apps/w0", "apps/w1"] {
                assert_eq!(
                    trace_path(doc, id, &cycle),
                    witness,
                    "{id}: exact witnessed shared cycle"
                );
            }
        }
    }
}

#[test]
fn a_newly_named_root_uses_the_compatible_peer_pin_from_its_old_alias() {
    let graph = topology(1);
    let cfg = WorkspaceConfig::from_pnpm(&graph.configuration()).unwrap();
    let input = |host, accent, alias| {
        let scopes = [Scope {
            host,
            accent: Some(accent),
        }];
        let mut manifests = graph.manifests(&scopes);
        let deps = &mut manifests.get_mut("apps/w0").unwrap()["dependencies"];
        deps["accent"] = "^1.0.0".into();
        let mut doc = install(&graph, &scopes, 0).project().unwrap().clone();
        let edges = doc["importers"]["apps/w0"]["dependencies"]
            .as_object_mut()
            .unwrap();
        edges.get_mut("accent").unwrap()["specifier"] = "^1.0.0".into();
        if alias {
            deps.as_object_mut().unwrap().remove("layer-0");
            deps["old-layer"] = "npm:layer-0@1.0.0".into();
            let edge = edges.remove("layer-0").unwrap();
            let version = format!("layer-0@{}", edge["version"].as_str().unwrap());
            edges.insert(
                "old-layer".into(),
                json!({"specifier":"npm:layer-0@1.0.0","version":version}),
            );
        }
        (Lockfile::parse(&doc.to_string()).unwrap(), manifests)
    };
    let (b, before) = input(0, 0, true);
    let (c, after) = input(2, 2, false);
    for (l, m) in [(&b, &before), (&c, &after)] {
        l.validate_workspace(
            m,
            &Default::default(),
            &cfg,
            &Default::default(),
            Default::default(),
            |_| Ok(None),
        )
        .unwrap();
    }
    let out = converge(
        &b,
        &c,
        &[ManifestChange {
            importer: "apps/w0",
            before: before.get("apps/w0"),
            after: after.get("apps/w0"),
        }],
        ConvergeOptions {
            baseline_configuration: Some(&cfg),
            configuration: Some(&cfg),
            ..Default::default()
        },
    )
    .unwrap();
    let dependencies = &out.project().unwrap()["importers"]["apps/w0"];
    for group in ["dependencies", "optionalDependencies", "devDependencies"] {
        assert!(
            dependencies[group].get("old-layer").is_none(),
            "old alias survived in {group}"
        );
    }
    assert_graph(
        out.project().unwrap(),
        &[Scope {
            host: 2,
            accent: Some(0),
        }],
        1,
        0,
    );
    assert_workspace_cycle_edges(out.project().unwrap(), "apps/w0");
    assert_observations(
        out.project().unwrap(),
        vec![(
            "apps/w0".into(),
            ["layer-0", "plugin", "accent"].map(str::to_owned).into(),
            Some(version(0)),
        )],
    );
}

#[test]
fn switching_to_an_existing_sibling_rewrites_the_consumer_and_its_parent() {
    // The layer installs plugin under its own host. A second ordinary child
    // observes bridge as a peer, so its identity includes bridge's binding.
    fn install(host: &str, color: &str, imported: bool) -> (Lockfile, Value) {
        let v = "1.0.0";
        let local = "1.0.0(host@1.0.0)";
        let root = format!("{v}(host@{host})");
        let provider = if imported { &root } else { local };
        let bridge = format!("{v}(color@{color})(plugin@{provider})");
        let observer = format!("{v}(bridge@{bridge})");
        let layer = format!("{v}(color@{color})");
        let deps = json!({"color":color,"host":host,"plugin":v,"layer":v});
        let mut doc = json!({
            "lockfileVersion":"9.0",
            "importers":{".":{"dependencies":{}}},
            "packages":{
                "plugin@1.0.0":{"peerDependencies":{"host":"^1"}},
                "bridge@1.0.0":{"peerDependencies":{"color":"^1","plugin":"^1"}},
                "observer@1.0.0":{"peerDependencies":{"bridge":"^1"}},
                "layer@1.0.0":{}, "host@1.0.0":{}, (format!("host@{host}")):{}, (format!("color@{color}")):{}
            },
            "snapshots":{
                "host@1.0.0":{}, (format!("host@{host}")):{}, (format!("color@{color}")):{},
                (format!("plugin@{root}")):{"dependencies":{"host":host}},
                (format!("plugin@{local}")):{"dependencies":{"host":v}},
                (format!("bridge@{bridge}")):{"dependencies":{"color":color,"plugin":provider}},
                (format!("observer@{observer}")):{"dependencies":{"bridge":bridge}},
                (format!("layer@{layer}")):{"dependencies":{"host":v,"plugin":local,"bridge":bridge,"observer":observer},"transitivePeerDependencies":["color"]}
            }
        });
        for (name, reference) in [
            ("color", color),
            ("host", host),
            ("plugin", &root),
            ("layer", &layer),
        ] {
            doc["importers"]["."]["dependencies"][name] =
                json!({"specifier":deps[name],"version":reference});
        }
        for (key, package) in doc["packages"].as_object_mut().unwrap() {
            package["resolution"] = json!({"integrity":format!("sha512-{key}")});
        }
        (
            Lockfile::parse(&doc.to_string()).unwrap(),
            json!({"dependencies":deps}),
        )
    }

    let (base, before) = install("1.2.0", "1.0.0", true);
    let (fresh, after) = install("1.1.0", "1.1.0", false);
    let change = ManifestChange {
        importer: ".",
        before: Some(&before),
        after: Some(&after),
    };
    let out = converge(&base, &fresh, &[change], Default::default()).unwrap();
    let paths = [
        ["layer", "bridge", "plugin", "host"]
            .map(str::to_owned)
            .to_vec(),
        ["layer", "observer", "bridge", "plugin", "host"]
            .map(str::to_owned)
            .to_vec(),
    ];
    for (lock, host) in [(&base, "1.2.0"), (&fresh, "1.0.0"), (&out, "1.0.0")] {
        assert_observations(
            lock.project().unwrap(),
            paths
                .iter()
                .map(|p| (".".into(), p.clone(), Some(host.into())))
                .collect(),
        );
    }
    let installed = fresh.project().unwrap();
    let output = out.project().unwrap();
    for path in &paths {
        assert_eq!(
            trace_path(output, ".", path),
            trace_path(installed, ".", path),
            "a changed peer binding must rewrite every affected snapshot reference"
        );
    }
    let direct = trace_path(output, ".", &paths[0]);
    let via_observer = trace_path(output, ".", &paths[1]);
    assert_eq!(
        direct[1], via_observer[2],
        "observer must use the rewritten bridge"
    );
}

#[test]
fn shared_peer_selection_materializes_the_preferred_witness_closure() {
    let document = |host: &str, overrides: Value| {
        let provider = format!("1.0.0(host@{host})");
        Lockfile::parse(
            &json!({
                "lockfileVersion":"9.0",
                "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
                "overrides":overrides,
                "importers":{".":{"dependencies":{
                    "plugin":{"specifier":"1.0.0","version":"1.0.0(partner@1.0.0)"},
                    "host":{"specifier":"1.0.0","version":"1.0.0"}
                }}},
                "packages":{
                    "plugin@1.0.0":{"resolution":{"integrity":"sha512-dGVzdA=="},"peerDependencies":{"partner":"*"}},
                    "partner@1.0.0":{"resolution":{"integrity":"sha512-dGVzdA=="},"peerDependencies":{"host":"*"}},
                    "host@1.0.0":{"resolution":{"integrity":"sha512-dGVzdA=="}},
                    (format!("host@{host}")):{"resolution":{"integrity":"sha512-dGVzdA=="}},
                    (format!("leaf@{host}")):{"resolution":{"integrity":"sha512-dGVzdA=="}}
                },
                "snapshots":{
                    "plugin@1.0.0(partner@1.0.0)":{"dependencies":{"partner":provider}},
                    "host@1.0.0":{},
                    (format!("host@{host}")):{},
                    (format!("leaf@{host}")):{},
                    (format!("partner@{provider}")):{"dependencies":{"host":host,"leaf":host}}
                }
            })
            .to_string(),
        )
        .unwrap()
    };
    let a = document("1.0.0", json!({}));
    let b = document("2.0.0", json!({"unrelated>unused":"1.0.0"}));
    // Different override headers cause assembly to select the installed source,
    // while matching concrete provider scopes favor the target's witness.
    // The override is scoped to an unrelated parent, so reuse is admissible.
    let cfg =
        WorkspaceConfig::from_pnpm(&json!({"overrides":{"unrelated>unused":"1.0.0"}})).unwrap();
    let manifests = std::collections::BTreeMap::from([(
        ".".to_owned(),
        json!({"dependencies":{"plugin":"1.0.0","host":"1.0.0"}}),
    )]);
    let context = MergeContext {
        target: MergeTarget::Ours,
        manifests: &manifests,
        configuration: &cfg,
        configurations: [&cfg; 3],
        patches: &Default::default(),
        registry: None,
    };
    let out = merge(&a, &a, &b, Some(&context)).unwrap();
    assert_eq!(
        out.project().unwrap()["snapshots"]["plugin@1.0.0(partner@1.0.0)"]["dependencies"]["partner"],
        "1.0.0(host@1.0.0)"
    );
    let snapshots = &out.project().unwrap()["snapshots"];
    let partner = snapshots["plugin@1.0.0(partner@1.0.0)"]["dependencies"]["partner"]
        .as_str()
        .unwrap();
    let selected = &snapshots[format!("partner@{partner}")];
    assert_eq!(selected["dependencies"]["leaf"], "1.0.0");
    assert!(selected["optionalDependencies"].get("leaf").is_none());
    assert!(snapshots.get("leaf@1.0.0").is_some());
    assert!(
        out.project().unwrap()["snapshots"]
            .get("leaf@2.0.0")
            .is_none()
    );
    out.validate(Default::default()).unwrap();

    // A source closure with a changed parent rule cannot establish the
    // final declaration, even if that dependency is absent in the source.
    // Keep the installed provider instead when both scopes accept it.
    let incompatible = document("2.0.0", json!({"partner>unused":"1.0.0"}));
    let incompatible_cfg =
        WorkspaceConfig::from_pnpm(&json!({"overrides":{"partner>unused":"1.0.0"}})).unwrap();
    let incompatible_context = MergeContext {
        configuration: &incompatible_cfg,
        configurations: [&incompatible_cfg; 3],
        ..context
    };
    let installed = merge(&a, &a, &incompatible, Some(&incompatible_context)).unwrap();
    assert_eq!(
        installed.project().unwrap()["snapshots"]["plugin@1.0.0(partner@1.0.0)"]["dependencies"]["partner"],
        "1.0.0(host@2.0.0)"
    );
    installed.validate(Default::default()).unwrap();
}

#[test]
fn joint_optional_scope_preserves_indirect_observers_and_independent_root_pins() {
    use sha2::{Digest, Sha256};
    let graph = topology(0);
    let old_scope = Scope {
        host: 1,
        accent: None,
    };
    let final_scope = Scope {
        accent: Some(1),
        ..old_scope
    };
    let branch = |scope, tone: &str, linked_switch: bool| {
        let mut doc = install(&graph, &[scope], 0).project().unwrap().clone();
        let id = "apps/w0";
        let plugin = doc["importers"][id]["dependencies"]["plugin"]["version"]
            .as_str()
            .unwrap()
            .to_owned();
        let observer = format!("1.0.0(plugin@{plugin})");
        let watcher = format!("1.0.0(observer@{observer})");
        let quiet = format!("1.0.0(tone@{tone})");
        for (name, peer, reference, provider) in [
            ("observer", "plugin", observer.as_str(), plugin.as_str()),
            ("watcher", "observer", watcher.as_str(), observer.as_str()),
            ("quiet", "tone", quiet.as_str(), tone),
        ] {
            doc["packages"][format!("{name}@1.0.0")] =
                json!({"resolution":{},"peerDependencies":{(peer):"*"}});
            doc["snapshots"][format!("{name}@{reference}")] =
                json!({"dependencies":{(peer):provider}});
            doc["importers"][id]["dependencies"][name] =
                json!({"specifier":"1.0.0","version":reference});
        }
        for (name, release, reference) in [
            ("tone", tone, tone),
            ("plain", "1.0.0", "1.0.0"),
            // Both spellings select the same peer-free package; preserve
            // the chosen root rather than adopting unrelated donor formatting.
            (
                "spare",
                "1.0.0",
                if linked_switch {
                    "spare@1.0.0"
                } else {
                    "1.0.0"
                },
            ),
        ] {
            doc["packages"][format!("{name}@{release}")] = json!({"resolution":{}});
            doc["snapshots"][format!("{name}@{release}")] = json!({});
            doc["importers"][id]["dependencies"][name] =
                json!({"specifier":release,"version":reference});
        }
        doc["importers"][id]["dependencies"]["local"] =
            json!({"specifier":"workspace:*","version":"link:../local"});
        doc["importers"]["apps/local"] = json!({});
        if linked_switch {
            doc["importers"][id]["dependencies"]["switch"] =
                json!({"specifier":"workspace:*","version":"link:../switch"});
            doc["importers"]["apps/switch"] = json!({});
        } else {
            doc["importers"][id]["dependencies"]["switch"] =
                json!({"specifier":"1.0.0","version":"1.0.0"});
            doc["packages"]["switch@1.0.0"] = json!({"resolution":{}});
            doc["snapshots"]["switch@1.0.0"] = json!({});
        }
        Lockfile::parse(&doc.to_string()).unwrap()
    };
    let base = branch(old_scope, "1.0.0", false);
    let ours = branch(old_scope, "1.1.0", false);
    let theirs = branch(final_scope, "1.0.0", true);
    let mut manifests = graph.manifests(&[final_scope]);
    manifests.insert(
        "apps/local".into(),
        json!({"name":"local","version":"1.0.0"}),
    );
    let dependencies = manifests["apps/w0"]["dependencies"]
        .as_object()
        .unwrap()
        .clone();
    let mut dependencies = dependencies;
    for (name, specifier) in [
        ("observer", "1.0.0"),
        ("watcher", "1.0.0"),
        ("quiet", "1.0.0"),
        ("tone", "1.1.0"),
        ("plain", "1.0.0"),
        ("spare", "1.0.0"),
        ("local", "workspace:*"),
        ("switch", "1.0.0"),
    ] {
        dependencies.insert(name.into(), specifier.into());
    }
    manifests.get_mut("apps/w0").unwrap()["dependencies"] = dependencies.into();
    let before = WorkspaceConfig::from_pnpm(&graph.configuration()).unwrap();
    let mut settings = graph.configuration();
    settings["patchedDependencies"] = json!({"plain":"plain.patch"});
    let after = WorkspaceConfig::from_pnpm(&settings).unwrap();
    let contents = "independent patch\n";
    let patches = std::collections::BTreeMap::from([("plain.patch".into(), contents.into())]);
    let out = merge(
        &base,
        &ours,
        &theirs,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&before; 3],
            configuration: &after,
            patches: &patches,
            registry: None,
        }),
    )
    .unwrap();
    let doc = out.project().unwrap();
    assert_graph(doc, &[final_scope], 0, 0);
    let id = "apps/w0";
    let importer = &doc["importers"][id]["dependencies"];
    let observe_path = |names: &[&str]| {
        trace_path(
            doc,
            id,
            &names.iter().map(|name| (*name).into()).collect::<Vec<_>>(),
        )
    };
    let direct = observe_path(&["plugin"]);
    let watcher_path = ["watcher", "observer", "plugin", "accent"].map(str::to_owned);
    let chain = trace_path(doc, id, &watcher_path);
    assert_eq!(
        chain,
        trace_path(theirs.project().unwrap(), id, &watcher_path),
        "watcher retains the complete donor peer chain"
    );
    assert_eq!(chain[1], observe_path(&["observer"])[0]);
    assert_eq!(chain[2], direct[0]);
    assert_eq!(chain[3].as_ref().unwrap().1, "1.1.0");
    let quiet_path = ["quiet", "tone"].map(str::to_owned);
    let quiet = trace_path(doc, id, &quiet_path);
    assert_eq!(
        quiet,
        trace_path(ours.project().unwrap(), id, &quiet_path),
        "unrelated quiet context retains the complete target peer chain"
    );
    assert_eq!(quiet[1].as_ref().unwrap().1, "1.1.0");
    assert_eq!(importer["local"]["version"], "link:../local");
    assert_eq!(importer["switch"]["version"], "1.0.0");
    assert_eq!(importer["spare"]["version"], "1.0.0");
    let patched = format!(
        "1.0.0(patch_hash={:x})",
        Sha256::digest(contents.as_bytes())
    );
    assert_eq!(importer["plain"]["version"], patched);
    assert_eq!(doc["snapshots"][format!("plain@{patched}")], json!({}));
    out.validate_workspace(
        &manifests,
        &Default::default(),
        &after,
        &patches,
        Default::default(),
        |_| Ok(None),
    )
    .unwrap();
}
