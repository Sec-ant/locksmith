use super::scopes::{Scope, ScopedGraph, assert_observations};
use locksmith::{
    ConvergeOptions, Lockfile, LockfileError, ManifestChange, MergeContext, MergeTarget,
    OverrideTieBreak, WorkspaceConfig, converge, merge,
};
use serde_json::{Value, json};

fn version(minor: u8) -> String {
    format!("1.{minor}.0")
}

impl ScopedGraph {
    fn assert_bindings(&self, doc: &Value, scopes: &[Scope], leaf: &str) {
        let observations = self.observations(scopes, leaf);
        self.assert_declaration_groups(doc, &observations);
        assert_observations(doc, observations);
    }

    /// Construct witnessed snapshots bottom-up. The oracle follows edges in the
    /// result and never uses this encoder to predict snapshot-key spelling.
    fn peer_refs(&self, doc: &mut Value, scope: Scope) -> String {
        let host = version(scope.host);
        let accent = scope.accent.map(version);
        let suffix = format!(
            "{}(host@{host})",
            accent
                .as_ref()
                .map(|v| format!("(accent@{v})"))
                .unwrap_or_default()
        );
        let plugin = format!(
            "1.0.0{suffix}{}",
            if self.cycle { "(partner@1.0.0)" } else { "" }
        );
        let partner = format!("1.0.0{suffix}(plugin@1.0.0)");
        let mut record = json!({"dependencies":{"host":host,"tool":self.tool_version()}});
        if let Some(accent) = accent {
            record["optionalDependencies"] = json!({"accent":accent});
        }
        if self.cycle {
            let mut other = record.clone();
            other["dependencies"]["plugin"] = plugin.as_str().into();
            doc["snapshots"][format!("partner@{partner}")] = other;
            record["dependencies"]["partner"] = partner.as_str().into();
        }
        doc["snapshots"][format!("plugin@{plugin}")] = record;
        plugin
    }

    fn lock(&self, scopes: &[Scope], leaf: u8) -> Lockfile {
        let mut doc = json!({"lockfileVersion":"9.0","settings":{"autoInstallPeers":self.auto_install,"excludeLinksFromLockfile":false},
            "overrides":self.configuration()["overrides"],"importers":{".":{}},"snapshots":{},"packages":{}});
        let manifests = self.manifests(scopes);
        for (i, &scope) in scopes.iter().enumerate() {
            let importer = format!("apps/w{i}");
            let mut actual = scope;
            let mut layer_scopes = Vec::new();
            for &shadow in &self.shadow {
                layer_scopes.push(actual);
                if let Some(host) = shadow {
                    actual.host = host;
                }
            }
            let mut child = "plugin".to_owned();
            let mut child_ref = self.peer_refs(&mut doc, actual);
            let mut inherited = true;
            for (i, &scope) in layer_scopes.iter().enumerate().rev() {
                let local = self.shadow[i];
                inherited &= local.is_none();
                let mut deps = json!({&child:&child_ref});
                if child == "plugin" && self.cycle {
                    deps["partner"] =
                        doc["snapshots"][format!("plugin@{child_ref}")]["dependencies"]["partner"]
                            .clone();
                }
                if let Some(host) = local {
                    deps["host"] = version(host).into();
                }
                let mut transitive = vec!["accent"];
                let mut reference = "1.0.0".to_string();
                if let Some(accent) = scope.accent {
                    reference.push_str(&format!("(accent@{})", version(accent)));
                }
                if inherited {
                    transitive.push("host");
                    reference.push_str(&format!("(host@{})", version(scope.host)));
                }
                child = format!("layer-{i}");
                doc["snapshots"][format!("{child}@{reference}")] =
                    json!({"dependencies":deps,"transitivePeerDependencies":transitive});
                child_ref = reference;
            }
            let plugin = self.peer_refs(&mut doc, scope);
            let project = &manifests[&importer]["dependencies"];
            let mut pins = json!({});
            for (name, spec) in project.as_object().unwrap() {
                let v = match name.as_str() {
                    "plugin" => plugin.clone(),
                    "partner" => {
                        doc["snapshots"][format!("plugin@{plugin}")]["dependencies"]["partner"]
                            .as_str()
                            .unwrap()
                            .into()
                    }
                    "layer-0" => child_ref.clone(),
                    "leaf" => version(leaf),
                    _ => spec.as_str().unwrap().into(),
                };
                pins[name] = json!({"specifier":spec,"version":v});
            }
            doc["importers"][importer] = json!({"dependencies":pins});
        }
        for manifest in self.registry() {
            let name = manifest["name"].as_str().unwrap();
            let release = manifest["version"].as_str().unwrap();
            let key = format!("{name}@{release}");
            let mut record = json!({"resolution":{"integrity":format!("sha512-{name}-{release}")}});
            for field in ["peerDependencies", "peerDependenciesMeta"] {
                if let Some(value) = manifest.get(field) {
                    record[field] = value.clone();
                }
            }
            if matches!(name, "leaf" | "tool" | "host" | "accent") {
                doc["snapshots"][&key] = json!({});
            }
            doc["packages"][key] = record;
        }
        Lockfile::parse(&doc.to_string()).unwrap()
    }
}

/// Independently edit provider scopes in two branches. Witness both installing
/// from scratch (leaf drift) and retaining the old compatible leaf.
pub fn check_scopes(graph: &ScopedGraph, scopes: &[Scope], edited: usize, change: Scope) {
    let mut left = scopes.to_vec();
    left[edited] = change;
    let mut right = scopes.to_vec();
    let other = (edited + 1) % scopes.len();
    right[other].host = (right[other].host + 1) % 3;
    let mut both = left.clone();
    both[other] = right[other];
    let base = graph.lock(scopes, 0);
    let candidate = graph.lock(&left, 2);
    let mut config = WorkspaceConfig::from_pnpm(&graph.configuration()).unwrap();
    config.override_tie_break = if graph.last_override_wins {
        OverrideTieBreak::Last
    } else {
        OverrideTieBreak::First
    };
    graph.assert_bindings(base.project().unwrap(), scopes, "1.0.0");
    graph.assert_bindings(candidate.project().unwrap(), &left, "1.2.0");
    let prior = graph.manifests(scopes);
    let after = graph.manifests(&left);
    let id = format!("apps/w{edited}");
    let changes = [ManifestChange {
        importer: &id,
        before: prior.get(&id),
        after: after.get(&id),
    }];
    let options = ConvergeOptions {
        baseline_configuration: Some(&config),
        configuration: Some(&config),
        ..Default::default()
    };
    let out = converge(&base, &candidate, &changes, options).unwrap();
    graph.assert_bindings(out.project().unwrap(), &left, "1.0.0");
    out.validate_workspace(
        &after,
        &Default::default(),
        &config,
        &Default::default(),
        Default::default(),
        |_| Ok(None),
    )
    .unwrap();
    assert_eq!(
        converge(&out, &candidate, &[], options).unwrap().project(),
        out.project()
    );

    check_shared_snapshot(&base, &candidate, &id, &prior[&id], &after[&id], options);

    let reordered = ScopedGraph {
        reverse_overrides: !graph.reverse_overrides,
        ..graph.clone()
    };
    let ordered_config = WorkspaceConfig {
        override_tie_break: config.override_tie_break,
        ..WorkspaceConfig::from_pnpm(&reordered.configuration()).unwrap()
    };
    let installed = reordered.lock(&left, 2);
    let projected = converge(
        &base,
        &installed,
        &changes,
        ConvergeOptions {
            configuration: Some(&ordered_config),
            ..options
        },
    )
    .unwrap();
    reordered.assert_bindings(projected.project().unwrap(), &left, "1.0.0");

    let final_manifests = graph.manifests(&both);
    let patches = Default::default();
    let context = MergeContext {
        target: MergeTarget::Ours,
        manifests: &final_manifests,
        configurations: [&config; 3],
        configuration: &config,
        patches: &patches,
        registry: None,
    };
    let ours = graph.lock(&left, 0);
    let theirs = graph.lock(&right, 0);
    let merged = merge(&base, &ours, &theirs, Some(&context)).unwrap();
    graph.assert_bindings(merged.project().unwrap(), &both, "1.0.0");
    merged
        .validate_workspace(
            &final_manifests,
            &Default::default(),
            &config,
            &patches,
            Default::default(),
            |_| Ok(None),
        )
        .unwrap();
    let mut disagreement = scopes.to_vec();
    disagreement[edited].host = 3 - scopes[edited].host - change.host;
    let conflicts = merge(&base, &ours, &graph.lock(&disagreement, 0), None).unwrap_err();
    assert!(
        matches!(conflicts,LockfileError::Conflicts(ref list) if list.iter().any(|c| c.path == ["importers", &id, "dependencies", "host"])),
        "independent claims for the same manifest declaration: {conflicts}"
    );
}

#[test]
fn scoped_oracle_observes_ordinary_edge_group_even_when_peer_paths_agree() {
    let graph = ScopedGraph {
        shadow: vec![None],
        cycle: false,
        auto_install: false,
        reverse_overrides: false,
        last_override_wins: false,
    };
    let scopes = [Scope {
        host: 0,
        accent: Some(0),
    }];
    let lock = graph.lock(&scopes, 0);
    let expected = graph.observations(&scopes, "1.0.0");
    let doc = lock.project().unwrap();
    graph.assert_bindings(doc, &scopes, "1.0.0");

    let mut changed = doc.clone();
    let plugin = doc["importers"]["apps/w0"]["dependencies"]["plugin"]["version"]
        .as_str()
        .unwrap();
    let record = &mut changed["snapshots"][format!("plugin@{plugin}")];
    let tool = record["dependencies"]
        .as_object_mut()
        .unwrap()
        .remove("tool")
        .unwrap();
    record["optionalDependencies"]["tool"] = tool;

    // A release-only observation accepts the wrong group. The graph oracle
    // compares it with the published manifest, which still declares tool as
    // an ordinary dependency.
    assert_observations(&changed, expected.clone());
    assert!(
        std::panic::catch_unwind(|| graph.assert_declaration_groups(&changed, &expected)).is_err()
    );

    // An undeclared edge to an already present release leaves every expected
    // observation, peer instance and global reachable key unchanged. It must
    // still fail the complete ordinary-edge oracle.
    let mut extra = doc.clone();
    extra["snapshots"][format!("plugin@{plugin}")]["dependencies"]["leaf"] = "1.0.0".into();
    assert_observations(&extra, expected.clone());
    assert!(
        std::panic::catch_unwind(|| graph.assert_declaration_groups(&extra, &expected)).is_err()
    );
}

fn check_shared_snapshot(
    base: &Lockfile,
    candidate: &Lockfile,
    id: &str,
    before: &Value,
    after: &Value,
    options: ConvergeOptions<'_>,
) {
    // Two importers reference the same flattened snapshot. Only the edited
    // importer supplies the provider. The other still requires that key while
    // the install changes its concrete peer edge.
    let bridge = "1.0.0(plugin@1.0.0)";
    let with_observer = |lock: &Lockfile| {
        let mut doc = lock.project().unwrap().clone();
        let plugin = doc["importers"][id]["dependencies"]["plugin"]["version"].clone();
        let leaf = doc["importers"][id]["dependencies"]["leaf"]["version"].clone();
        let entry = json!({"specifier":"1.0.0", "version":bridge});
        doc["importers"][id]["dependencies"]["bridge"] = entry.clone();
        doc["importers"]["observer"] = json!({"dependencies":{"bridge":entry}});
        doc["snapshots"][format!("bridge@{bridge}")] =
            json!({"dependencies":{"plugin":plugin,"leaf":leaf}});
        doc["packages"]["bridge@1.0.0"] =
            json!({"resolution":{"integrity":"sha512-bridge"},"peerDependencies":{"plugin":"^1"}});
        Lockfile::parse(&doc.to_string()).unwrap()
    };
    let shared_base = with_observer(base);
    let shared_install = with_observer(candidate);
    let mut owner_before = before.clone();
    let mut owner_after = after.clone();
    for owner in [&mut owner_before, &mut owner_after] {
        owner["dependencies"]["bridge"] = "1.0.0".into();
    }
    let shared = converge(
        &shared_base,
        &shared_install,
        &[ManifestChange {
            importer: id,
            before: Some(&owner_before),
            after: Some(&owner_after),
        }],
        options,
    )
    .unwrap();
    let doc = shared.project().unwrap();
    let snap = &doc["snapshots"][format!("bridge@{bridge}")]["dependencies"];
    assert_eq!(
        snap["plugin"],
        shared_install.project().unwrap()["importers"][id]["dependencies"]["plugin"]["version"]
    );
    assert_eq!(snap["leaf"], "1.0.0");
    let path = ["bridge", "plugin", "host"].map(str::to_owned);
    let expected = super::scopes::trace_path(shared_install.project().unwrap(), id, &path);
    for importer in [id, "observer"] {
        assert_eq!(
            doc["importers"][importer]["dependencies"]["bridge"]["version"],
            bridge
        );
        let actual = super::scopes::trace_path(doc, importer, &path);
        assert_eq!(actual[1].map(|(group, _)| group), Some("dependencies"));
        let leaf_path = ["bridge", "leaf"].map(str::to_owned);
        assert_eq!(
            super::scopes::trace_path(doc, importer, &leaf_path)[1],
            Some(("dependencies", "1.0.0"))
        );
        assert_eq!(
            actual, expected,
            "{importer}: shared bridge retains its complete installed peer path"
        );
    }
}

#[cfg(test)]
mod importer_cycle;

#[test]
fn both_paths_through_a_diamond_keep_the_rebound_provider() {
    let graph = ScopedGraph {
        shadow: vec![None],
        cycle: false,
        auto_install: false,
        reverse_overrides: false,
        last_override_wins: false,
    };
    let make = |scope: Scope, leaf: u8| {
        let mut doc = graph.lock(&[scope], leaf).project().unwrap().clone();
        let layer = doc["importers"]["apps/w0"]["dependencies"]["layer-0"]["version"]
            .as_str()
            .unwrap()
            .to_owned();
        let key = format!("layer-0@{layer}");
        let plugin = doc["snapshots"][&key]["dependencies"]["plugin"].clone();
        doc["snapshots"][&key]["dependencies"]["relay"] = layer.clone().into();
        doc["packages"]["relay@1.0.0"] = json!({"resolution":{"integrity":"sha512-relay"}});
        doc["snapshots"][format!("relay@{layer}")] = json!({"dependencies":{"plugin":plugin},"transitivePeerDependencies":["accent","host"]});
        Lockfile::parse(&doc.to_string()).unwrap()
    };
    let old = Scope {
        host: 0,
        accent: None,
    };
    let new = Scope {
        host: 1,
        accent: None,
    };
    let before = graph.manifests(&[old]);
    let after = graph.manifests(&[new]);
    let change = ManifestChange {
        importer: "apps/w0",
        before: before.get("apps/w0"),
        after: after.get("apps/w0"),
    };
    let cfg = WorkspaceConfig::from_pnpm(&graph.configuration()).unwrap();
    let options = ConvergeOptions {
        baseline_configuration: Some(&cfg),
        configuration: Some(&cfg),
        ..Default::default()
    };
    let converged = converge(&make(old, 0), &make(new, 2), &[change], options).unwrap();
    let checks = [
        (vec!["layer-0", "relay", "plugin", "host"], "1.1.0"),
        (vec!["layer-0", "plugin", "host"], "1.1.0"),
        (vec!["leaf"], "1.0.0"),
    ]
    .map(|(path, pin)| {
        (
            "apps/w0".into(),
            path.into_iter().map(str::to_owned).collect(),
            Some(pin.into()),
        )
    });
    let doc = converged.project().unwrap();
    assert_observations(doc, checks.into());
    let direct = ["layer-0", "plugin", "host"].map(str::to_owned);
    let via_relay = ["layer-0", "relay", "plugin", "host"].map(str::to_owned);
    let direct = super::scopes::trace_path(doc, "apps/w0", &direct);
    let relayed = super::scopes::trace_path(doc, "apps/w0", &via_relay);
    for edge in [direct[1], relayed[1], relayed[2]] {
        assert_eq!(edge.unwrap().0, "dependencies");
    }
    assert_eq!(
        direct[1], relayed[2],
        "both paths reach the same full plugin reference"
    );
}
