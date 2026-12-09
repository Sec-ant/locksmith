//! Choose the concrete providers hidden by shared, flattened peer identities.
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

use crate::{
    LockfileError, Value,
    model::{error::missing, graph, pin},
};

type WorkspaceScopes = [BTreeMap<String, String>; 3];

struct Dispute<'a> {
    key: &'a str,
    group: &'static str,
    name: &'a str,
    refs: [&'a str; 2],
}

impl Dispute<'_> {
    fn resolve(
        &self,
        docs: [&Value; 3],
        owners: [&BTreeSet<&str>; 3],
        workspaces: &BTreeMap<&str, WorkspaceScopes>,
        original_owners: &BTreeSet<String>,
    ) -> Result<Option<(String, String)>, LockfileError> {
        let Self {
            key,
            group,
            name,
            refs,
        } = *self;
        let output = docs[2];
        let path = ["snapshots", key, group, name];
        let provider = graph::snapshot_key(name, refs[0], graph::section(docs[0], "snapshots"));
        let mut names = super::peer_names(output, key);
        names.extend(super::peer_names(docs[0], &provider));
        let mut common: Option<Vec<&str>> = None;
        for &id in owners[2] {
            let scopes = &workspaces[id];
            if !names
                .iter()
                .any(|n| scopes.iter().any(|scope| scope.contains_key(n)))
            {
                // This importer only retains the shared key; it supplies no
                // provider to the consumer or its peer.
                continue;
            }
            let selected_provider = scopes[2].get(name).map(String::as_str);
            let mut choices = Vec::new();
            let mut uses_importer = false;
            for side in 0..2 {
                if !owners[side].contains(id) {
                    continue;
                }
                let same_owners = owners[side] == owners[2];
                let source_provider = scopes[side].get(name).map(String::as_str);
                if same_owners
                    && names
                        .iter()
                        .all(|n| scopes[side].get(n) == scopes[2].get(n))
                {
                    // The same consumers observe the same provider scopes.
                    // A native edge can return to a local sibling or the importer.
                    choices.push(refs[side]);
                } else if source_provider == Some(refs[side])
                    && (same_owners || selected_provider == source_provider)
                {
                    // This layout witnesses a peer supplied by the importer.
                    // Compose that role with the independently selected provider.
                    uses_importer = true;
                }
            }
            if choices.is_empty() && uses_importer {
                choices.extend(selected_provider);
            }
            if choices.is_empty() {
                // An existing consumer without an independent native witness
                // retains the binding established by assembly. This is not
                // permission to switch that binding: include it in the
                // intersection. A consumer reached for the first time by our
                // rewrite needs its own evidence.
                if !original_owners.contains(id) {
                    return Err(missing(
                        &path,
                        "a newly reached consumer has no compatible concrete provider witness",
                    ));
                }
                choices.push(
                    output["snapshots"][key][group][name]
                        .as_str()
                        .expect("disputed reference"),
                );
            }
            if let Some(allowed) = &mut common {
                allowed.retain(|pin| choices.contains(pin));
                if allowed.is_empty() {
                    return Err(missing(
                        &path,
                        "workspaces require different concrete providers for a shared peer instance",
                    ));
                }
            } else {
                common = Some(choices);
            }
        }
        // Complete installs are in caller preference order. A consumer may
        // accept both concrete layouts, while another requires just one.
        let Some(chosen) = common
            .and_then(|pins| pins.into_iter().next())
            .filter(|pin| output["snapshots"][key][group][name] != **pin)
        else {
            return Ok(None);
        };
        let same_artifact = |locator: &str| {
            let a = &docs[0]["packages"][locator];
            graph::same_package(a, &docs[1]["packages"][locator])
                && output["packages"]
                    .get(locator)
                    .is_none_or(|b| graph::same_package(a, b))
        };
        // Resolve a chosen reference in a graph where the full instance exists,
        // including aliases. Metadata equality alone does not witness a snapshot.
        let existing = graph::snapshot_key(name, chosen, graph::section(output, "snapshots"));
        let provider = if output["snapshots"].get(&existing).is_some() {
            // A reference already present in the output must resolve there;
            // a matching alias in a different input cannot excuse a collision.
            graph::matching_child_instances([docs[0], output], name, refs[0], chosen)
        } else {
            docs[..2].iter().find_map(|doc| {
                let candidate = graph::snapshot_key(name, chosen, graph::section(doc, "snapshots"));
                doc["snapshots"].get(&candidate)?;
                graph::matching_child_instances([docs[0], doc], name, refs[0], chosen)
            })
        };
        let Some((_, provider)) = provider.filter(|(source, _)| {
            same_artifact(pin::package_key(key)) && same_artifact(pin::package_key(source))
        }) else {
            return Err(missing(
                &path,
                "selected concrete provider is not witnessed for the same release, patch and artifacts",
            ));
        };
        Ok(Some((chosen.into(), provider)))
    }
}

/// Every dispute, including one revealed by adopting a closure, requires
/// distinct records for the same key in both immutable source graphs.
/// Index only these possible disputes, once, rather than retaining ownership
/// for unrelated snapshots or repeatedly traversing the fixed inputs.
fn source_ownership(inputs: [&Value; 2]) -> BTreeMap<&str, [BTreeSet<&str>; 2]> {
    let mut owners: BTreeMap<&str, [BTreeSet<&str>; 2]> = graph::section(inputs[0], "snapshots")
        .into_iter()
        .flatten()
        .filter(|(key, body)| {
            inputs[1]["snapshots"]
                .get(*key)
                .is_some_and(|other| other != *body)
        })
        .map(|(key, _)| (key.as_str(), Default::default()))
        .collect();
    for (side, doc) in inputs.into_iter().enumerate() {
        for (id, record) in graph::section(doc, "importers").into_iter().flatten() {
            for key in graph::reachable_snapshots_from(doc, [(id, record)]) {
                if let Some(owners) = owners.get_mut(key) {
                    owners[side].insert(id);
                }
            }
        }
    }
    owners
}

/// A key such as plugin@1(partner@1) can point at partner@1(host@1) in one
/// install and partner@1(host@2) in another. Compare its consuming workspaces
/// before choosing a concrete peer from either graph. The first input wins
/// when all final consumers accept both concrete layouts.
/// Reconcile the disputed bindings against the actual final reachability graph.
/// Staging is atomic: a failed provider choice cannot leave partially rewritten
/// edges in the output. Source closures may be adopted only when the caller
/// establishes that their declaration/patch configuration is still applicable.
pub(crate) fn reconcile_workspace_peers(
    output: &Value,
    inputs: [&Value; 2],
    inherit_root: [bool; 3],
    can_adopt: impl Fn(usize, &str, &Value) -> bool,
) -> Result<Option<Value>, LockfileError> {
    let mut current = Cow::Borrowed(output);
    let mut seen = BTreeSet::new();
    let mut eligible = BTreeSet::new();
    let mut initial_owners = BTreeMap::<String, BTreeSet<String>>::new();
    let mut source_owners = None;
    loop {
        let mut disputes = Vec::new();
        let mut owners = BTreeMap::<&str, BTreeSet<&str>>::new();
        for (key, body) in graph::section(&current, "snapshots").into_iter().flatten() {
            let [Some(a), Some(b)] = inputs.map(|d| d["snapshots"].get(key)) else {
                continue;
            };
            if a == b {
                continue;
            }
            let metadata = &current["packages"][pin::package_key(key)];
            for (group, name, value) in graph::dep_edges(body) {
                if metadata["peerDependencies"].get(name).is_none() {
                    continue;
                }
                let Some((left, right)) = a[group][name].as_str().zip(b[group][name].as_str())
                else {
                    continue;
                };
                if left == right {
                    continue;
                }
                let edge = (key.clone(), group, name.clone());
                // A synthesized third binding from the main solver is outside
                // this pass. Once this pass elects a binding, keep it eligible
                // for subsequent owner checks, even if it is an importer pin.
                if (eligible.contains(&edge)
                    || value
                        .as_str()
                        .is_some_and(|pin| [left, right].contains(&pin)))
                    && graph::matching_child_instances(inputs, name, left, right).is_some()
                {
                    eligible.insert(edge);
                    owners.entry(key).or_default();
                    disputes.push(Dispute {
                        key,
                        group,
                        name,
                        refs: [left, right],
                    });
                }
            }
        }
        if disputes.is_empty() {
            break;
        }
        let docs = [inputs[0], inputs[1], &*current];
        let source_owners = source_owners.get_or_insert_with(|| source_ownership(inputs));
        for (id, record) in graph::section(&current, "importers").into_iter().flatten() {
            for key in graph::reachable_snapshots_from(&current, [(id, record)]) {
                if let Some(owners) = owners.get_mut(key) {
                    owners.insert(id);
                }
            }
        }
        if seen.is_empty() {
            initial_owners = owners
                .iter()
                .map(|(key, consumers)| {
                    (
                        (*key).to_owned(),
                        consumers.iter().map(|id| (*id).to_owned()).collect(),
                    )
                })
                .collect();
        }
        let mut workspaces = BTreeMap::new();
        for id in owners.values().flatten() {
            workspaces.entry(*id).or_insert_with(|| {
                std::array::from_fn(|i| {
                    crate::peer::importer_providers(&docs[i]["importers"], id, inherit_root[i])
                })
            });
        }
        let mut edits = Vec::new();
        let no_owners = BTreeSet::new();
        for edge in disputes {
            if let Some((pin, provider)) = edge.resolve(
                docs,
                [
                    &source_owners[edge.key][0],
                    &source_owners[edge.key][1],
                    &owners[edge.key],
                ],
                &workspaces,
                initial_owners.get(edge.key).unwrap_or(&no_owners),
            )? {
                edits.push((
                    edge.key.to_owned(),
                    edge.group,
                    edge.name.to_owned(),
                    pin,
                    provider,
                ));
            }
        }
        if edits.is_empty() {
            break;
        }
        // Repeated states mean the consumer/provider constraints have not
        // reached a fixed point. Report missing evidence instead of returning
        // an order-dependent binding or looping indefinitely.
        record_graph_state(&mut seen, &current)?;
        let graph = current.to_mut();
        for (key, group, name, reference, provider) in edits {
            ensure_provider(graph, inputs, &name, &reference, &provider, &can_adopt)?;
            graph["snapshots"][&key][group][&name] = reference.into();
        }
        // Recompute all disputed owners after the edits (and any new closure).
        // Never infer owner sets solely from the original graph.
    }
    Ok(match current {
        Cow::Borrowed(_) => None,
        Cow::Owned(graph) => Some(graph),
    })
}

fn record_graph_state(seen: &mut BTreeSet<[u8; 32]>, graph: &Value) -> Result<(), LockfileError> {
    if seen.insert(crate::model::checksum::json_sha256(graph)) {
        Ok(())
    } else {
        Err(missing(
            &["snapshots"],
            "shared peer provider choices did not reach a stable graph",
        ))
    }
}

fn missing_provider(provider: &str) -> LockfileError {
    missing(
        &["snapshots", provider],
        "selected concrete peer provider lacks a compatible witnessed dependency closure",
    )
}

/// Materialize a full, already witnessed dependency closure. Existing records
/// retain their selected bodies; they must agree on the package artifact.
/// New records all come from one input whose relevant configuration is valid.
fn ensure_provider(
    output: &mut Value,
    inputs: [&Value; 2],
    name: &str,
    reference: &str,
    provider: &str,
    can_adopt: &impl Fn(usize, &str, &Value) -> bool,
) -> Result<(), LockfileError> {
    let key = graph::snapshot_key(name, reference, graph::section(output, "snapshots"));
    if output["snapshots"].get(&key).is_some() {
        return if key == provider {
            Ok(())
        } else {
            Err(missing_provider(provider))
        };
    }
    let (snapshots, packages) = inputs
        .into_iter()
        .enumerate()
        .find_map(|(side, input)| {
            let key = graph::snapshot_key(name, reference, graph::section(input, "snapshots"));
            if key != provider {
                return None;
            }
            witnessed_closure(output, input, side, provider, can_adopt)
        })
        .ok_or_else(|| missing_provider(provider))?;
    for (key, body) in snapshots {
        output["snapshots"][key] = body;
    }
    for (key, package) in packages {
        output["packages"][key] = package;
    }
    Ok(())
}

type Records = BTreeMap<String, Value>;
fn witnessed_closure(
    output: &Value,
    input: &Value,
    side: usize,
    root: &str,
    can_adopt: &impl Fn(usize, &str, &Value) -> bool,
) -> Option<(Records, Records)> {
    let mut snapshots = Records::new();
    let mut packages = Records::new();
    let mut pending = vec![root.to_owned()];
    while let Some(key) = pending.pop() {
        let locator = pin::package_key(&key);
        let package = input["packages"].get(locator)?;
        if output["packages"]
            .get(locator)
            .is_some_and(|p| !graph::same_package(p, package))
        {
            return None;
        }
        if output["snapshots"].get(&key).is_some() || snapshots.contains_key(&key) {
            continue;
        }
        if !can_adopt(side, &key, output) {
            return None;
        }
        let body = input["snapshots"].get(&key)?;
        for (_, name, value) in graph::dep_edges(body) {
            let reference = value.as_str()?;
            if !reference.starts_with("link:") {
                pending.push(graph::snapshot_key(
                    name,
                    reference,
                    graph::section(input, "snapshots"),
                ));
            }
        }
        if output["packages"].get(locator).is_none() {
            packages.insert(locator.to_owned(), package.clone());
        }
        snapshots.insert(key, body.clone());
    }
    // A full alias key may resolve differently after the closure is added to
    // the output. Check against the combined index, not only the source.
    let contains =
        |key: &str| snapshots.contains_key(key) || output["snapshots"].get(key).is_some();
    for body in snapshots.values() {
        for (_, name, edge) in graph::dep_edges(body) {
            let reference = edge.as_str()?;
            if reference.starts_with("link:") {
                continue;
            }
            let named = graph::snapshot_key(name, reference, None);
            let final_key = if contains(reference) && !contains(&named) {
                reference
            } else {
                &named
            };
            if graph::snapshot_key(name, reference, graph::section(input, "snapshots")) != final_key
            {
                return None;
            }
        }
    }
    Some((snapshots, packages))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn document(reference: &str, leaf: &str) -> Value {
        let peer = format!("1.0.0(host@{leaf})");
        let mut doc = json!({
            "importers": {".":{"dependencies": {
                "plugin":{"specifier":"1.0.0","version":"1.0.0(partner@1.0.0)"},
                "host":{"specifier":"1.0.0","version":"1.0.0"}
            }}},
            "packages": {
                "plugin@1.0.0":{"peerDependencies":{"partner":"*"}},
                "partner@1.0.0":{"peerDependencies":{"host":"*"}},
                "host@1.0.0": {},
                "host@2.0.0": {}
            },
            "snapshots":{
                "plugin@1.0.0(partner@1.0.0)":{"dependencies":{"partner":reference}},
                "host@1.0.0": {},
                "host@2.0.0": {},
                (format!("partner@{peer}")):{"dependencies":{"host":leaf}}
            }
        });
        // An ordinary dependency below the provider must materialize too.
        doc["snapshots"][format!("partner@{peer}")]["dependencies"]["leaf"] = leaf.into();
        doc["packages"][format!("leaf@{leaf}")] = json!({});
        doc["snapshots"][format!("leaf@{leaf}")] = json!({});
        doc
    }

    #[test]
    fn immutable_ownership_includes_disputes_revealed_by_adoption() {
        let first = "plugin@1.0.0";
        let late = "late@1.0.0";
        let a = json!({
            "importers":{".":{"dependencies":{"plugin":{"version":"1.0.0"}}}},
            "snapshots":{
                (first):{"dependencies":{"late":"1.0.0"}},
                (late):{"dependencies":{"leaf":"1.0.0"}},
                "leaf@1.0.0":{}
            }
        });
        let b = json!({
            "importers":{
                ".":{"dependencies":{"plugin":{"version":"1.0.0"}}},
                "second":{"dependencies":{"late":{"version":"1.0.0"}}}
            },
            "snapshots":{
                (first):{"dependencies":{"leaf":"1.0.0"}},
                (late):{"dependencies":{"leaf":"2.0.0"}},
                "leaf@1.0.0":{},
                "leaf@2.0.0":{}
            }
        });
        let owners = source_ownership([&a, &b]);
        assert_eq!(
            owners[first],
            [BTreeSet::from(["."]), BTreeSet::from(["."])]
        );
        assert_eq!(
            owners[late],
            [BTreeSet::from(["."]), BTreeSet::from(["second"])]
        );
        // Identical records and single-source keys can never be disputed.
        assert_eq!(owners.len(), 2);
    }

    #[test]
    fn closure_adoption_obeys_artifacts_alias_resolution_and_source_eligibility() {
        let source = json!({
            "packages":{
                "pkg@1.0.0":{"resolution":{"integrity":"pkg"}},
                "child@1.0.0":{"resolution":{"integrity":"child"}}
            },
            "snapshots":{
                "pkg@1.0.0":{"dependencies":{"nested":"child@1.0.0","local":"link:../local"}},
                "child@1.0.0":{"dependencies":{"pkg":"1.0.0"}}
            }
        });
        let empty = json!({"packages":{},"snapshots":{}});
        // Only the second source has the full alias and a compatible closure.
        let mut output = empty.clone();
        ensure_provider(
            &mut output,
            [&empty, &source],
            "alias",
            "pkg@1.0.0",
            "pkg@1.0.0",
            &|side, _, _| side == 1,
        )
        .unwrap();
        assert_eq!(output, source);
        ensure_provider(
            &mut output,
            [&empty, &source],
            "alias",
            "pkg@1.0.0",
            "pkg@1.0.0",
            &|_, _, _| false,
        )
        .unwrap();
        for (snapshots, packages) in [
            // An existing named alias could silently redirect the rewritten edge.
            (json!({"alias@pkg@1.0.0":{}}), json!({})),
            // The ordinary child is already present with a conflicting artifact.
            (
                json!({"child@1.0.0":{}}),
                json!({"child@1.0.0":{"resolution":{"integrity":"different"}}}),
            ),
            // The declared alias child resolves to the wrong instance when combined.
            (json!({"nested@child@1.0.0":{}}), json!({})),
        ] {
            let mut invalid = json!({"snapshots":snapshots,"packages":packages});
            let unchanged = invalid.clone();
            assert!(matches!(
                ensure_provider(
                    &mut invalid,
                    [&source, &empty],
                    "alias",
                    "pkg@1.0.0",
                    "pkg@1.0.0",
                    &|_, _, _| true
                ),
                Err(LockfileError::ResolutionRequired { .. })
            ));
            assert_eq!(invalid, unchanged);
        }
    }

    #[test]
    fn provider_graph_state_must_make_progress() {
        let first = json!({"snapshots":{"a":{}}});
        let second = json!({"snapshots":{"b":{}}});
        let mut visited = BTreeSet::new();
        record_graph_state(&mut visited, &first).unwrap();
        record_graph_state(&mut visited, &second).unwrap();
        assert!(matches!(
            record_graph_state(&mut visited, &first),
            Err(LockfileError::ResolutionRequired { .. })
        ));
    }

    #[test]
    fn selected_second_input_is_materialized_under_its_own_scope() {
        let first = "1.0.0(host@1.0.0)";
        let second = "1.0.0(host@2.0.0)";
        let a = document(first, "1.0.0");
        let mut b = document(second, "2.0.0");
        b["importers"]["."]["dependencies"]["host"]["version"] = "2.0.0".into();
        let mut out = a.clone();
        out["importers"] = b["importers"].clone();
        let result = reconcile_workspace_peers(&out, [&a, &b], [false; 3], |side, _, _| side == 1)
            .unwrap()
            .unwrap();
        assert_eq!(
            result["snapshots"]["plugin@1.0.0(partner@1.0.0)"]["dependencies"]["partner"],
            second
        );
        assert!(result["snapshots"].get("leaf@2.0.0").is_some());
    }

    #[test]
    fn selected_provider_materializes_the_witnessed_closure_or_requires_resolution() {
        let first = "1.0.0(host@1.0.0)";
        let second = "1.0.0(host@2.0.0)";
        let a = document(first, "1.0.0");
        let b = document(second, "2.0.0");
        let out = b.clone();
        let result = reconcile_workspace_peers(&out, [&a, &b], [false; 3], |_, _, _| true)
            .unwrap()
            .unwrap();
        assert_eq!(
            result["snapshots"]["plugin@1.0.0(partner@1.0.0)"]["dependencies"]["partner"],
            first
        );
        assert_eq!(
            result["snapshots"][format!("partner@{first}")],
            a["snapshots"][format!("partner@{first}")]
        );
        assert_eq!(result["snapshots"].get("leaf@1.0.0"), Some(&json!({})));
        assert_eq!(result["packages"].get("leaf@1.0.0"), Some(&json!({})));
        assert!(matches!(
            reconcile_workspace_peers(&out, [&a, &b], [false; 3], |_, _, _| false),
            Err(LockfileError::ResolutionRequired { .. })
        ));
        assert!(
            reconcile_workspace_peers(&result, [&a, &b], [false; 3], |_, _, _| true)
                .unwrap()
                .is_none()
        );
        // The input graph remains untouched even when the plan cannot be materialized.
        assert!(out["snapshots"].get(format!("partner@{first}")).is_none());
    }

    #[test]
    fn rewrites_recompute_owner_sets_before_committing_the_final_graph() {
        let plugin = "plugin@1.0.0(partner@1.0.0)";
        let first = "1.0.0(host@1.0.0)";
        let second = "1.0.0(host@2.0.0)";
        let inner = format!("partner@{first}");
        let left = "1.0.0(leaf@1.0.0)";
        let right = "1.0.0(leaf@2.0.0)";
        let mut a = document(first, "1.0.0");
        let mut b = document(second, "2.0.0");
        for doc in [&mut a, &mut b] {
            doc["packages"]["partner@1.0.0"]["peerDependencies"]["child"] = "*".into();
            doc["packages"]["child@1.0.0"] = json!({"peerDependencies":{"leaf":"*"}});
            for (reference, leaf) in [(left, "1.0.0"), (right, "2.0.0")] {
                doc["packages"][format!("leaf@{leaf}")] = json!({});
                doc["snapshots"][format!("leaf@{leaf}")] = json!({});
                doc["snapshots"][format!("child@{reference}")] =
                    json!({"dependencies":{"leaf":leaf}});
            }
            doc["importers"]["second"] = json!({"dependencies":{
                "partner":{"specifier":"1.0.0","version":first},
                "host":{"specifier":"1.0.0","version":"1.0.0"}
            }});
        }
        b["snapshots"][&inner] = a["snapshots"][&inner].clone();
        a["snapshots"][&inner]["dependencies"]["child"] = left.into();
        b["snapshots"][&inner]["dependencies"]["child"] = right.into();
        let result = reconcile_workspace_peers(&b, [&a, &b], [false; 3], |_, _, _| true)
            .unwrap()
            .unwrap();
        // The first rewrite makes root reach the inner dispute. Initially
        // only 'second' reaches it and the original output favors right.
        // The final owner set matches the preferred witness instead.
        assert_eq!(
            result["snapshots"][plugin]["dependencies"]["partner"],
            first
        );
        assert_eq!(result["snapshots"][&inner]["dependencies"]["child"], left);
        assert!(
            reconcile_workspace_peers(&result, [&a, &b], [false; 3], |_, _, _| true)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn ownership_cache_covers_disputed_record_missing_from_initial_output() {
        let plugin = "plugin@1.0.0(partner@1.0.0)";
        let first = "1.0.0(host@1.0.0)";
        let second = "1.0.0(host@2.0.0)";
        let inner = format!("partner@{first}");
        let left = "1.0.0(leaf@1.0.0)";
        let right = "1.0.0(leaf@2.0.0)";
        let mut a = document(first, "1.0.0");
        let mut b = document(second, "2.0.0");
        for doc in [&mut a, &mut b] {
            doc["packages"]["partner@1.0.0"]["peerDependencies"]["child"] = "*".into();
            doc["packages"]["child@1.0.0"] = json!({"peerDependencies":{"leaf":"*"}});
            for (reference, leaf) in [(left, "1.0.0"), (right, "2.0.0")] {
                doc["packages"][format!("leaf@{leaf}")] = json!({});
                doc["snapshots"][format!("leaf@{leaf}")] = json!({});
                doc["snapshots"][format!("child@{reference}")] =
                    json!({"dependencies":{"leaf":leaf}});
            }
        }
        b["snapshots"][&inner] = a["snapshots"][&inner].clone();
        a["snapshots"][&inner]["dependencies"]["child"] = left.into();
        b["snapshots"][&inner]["dependencies"]["child"] = right.into();
        b["importers"]["second"] = json!({"dependencies":{
            "partner":{"specifier":"1.0.0","version":first},
            "host":{"specifier":"1.0.0","version":"1.0.0"}
        }});
        let mut out = b.clone();
        out["importers"].as_object_mut().unwrap().remove("second");
        out["snapshots"].as_object_mut().unwrap().remove(&inner);
        let result = reconcile_workspace_peers(&out, [&a, &b], [false; 3], |_, _, _| true)
            .unwrap()
            .unwrap();
        assert_eq!(
            result["snapshots"][plugin]["dependencies"]["partner"],
            first
        );
        assert_eq!(result["snapshots"][&inner]["dependencies"]["child"], left);
        assert!(
            reconcile_workspace_peers(&result, [&a, &b], [false; 3], |_, _, _| true)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn an_initial_consumer_without_a_native_vote_retains_its_assembled_binding() {
        let key = "plugin@1.0.0(partner@1.0.0)";
        let first = "1.0.0(host@1.0.0)";
        let second = "1.0.0(host@2.0.0)";
        let mut a = document(first, "1.0.0");
        let mut b = document(second, "2.0.0");
        for doc in [&mut a, &mut b] {
            doc["importers"]["new"] = doc["importers"]["."].clone();
        }
        let mut out = b.clone();
        out["importers"]["new"]["dependencies"]["host"]["version"] = "2.0.0".into();
        let docs = [&a, &b, &out];
        let edge = Dispute {
            key,
            group: "dependencies",
            name: "partner",
            refs: [first, second],
        };
        let workspaces = [".", "new"]
            .into_iter()
            .map(|id| {
                (
                    id,
                    std::array::from_fn(|i| {
                        crate::peer::importer_providers(&docs[i]["importers"], id, false)
                    }),
                )
            })
            .collect();
        let initial = BTreeSet::from([".".to_owned(), "new".to_owned()]);
        let owners = std::array::from_fn(|_| BTreeSet::from([".", "new"]));
        // '.' accepts either witness, but 'new' has a different scope from
        // both. Its already-assembled binding still constrains the choice.
        assert!(
            edge.resolve(docs, owners.each_ref(), &workspaces, &initial)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn consumers_of_a_newly_reached_dispute_participate_in_its_final_choice() {
        let key = "plugin@1.0.0(partner@1.0.0)";
        let first = "1.0.0(host@1.0.0)";
        let second = "1.0.0(host@2.0.0)";
        let mut a = document(first, "1.0.0");
        let mut b = document(second, "2.0.0");
        // The new consumer's initial graph reaches another instance. A rewrite
        // can route it to a disputed key; this witness cannot then be ignored.
        // Verify the owner-sensitive resolution directly against both sets.
        a["importers"]["new"] = a["importers"]["."].clone();
        b["importers"]["new"] = b["importers"]["."].clone();
        let out = b.clone();
        let docs = [&a, &b, &out];
        let edge = Dispute {
            key,
            group: "dependencies",
            name: "partner",
            refs: [first, second],
        };
        let workspaces = [".", "new"]
            .into_iter()
            .map(|id| {
                (
                    id,
                    std::array::from_fn(|i| {
                        crate::peer::importer_providers(&docs[i]["importers"], id, false)
                    }),
                )
            })
            .collect();
        let initial = BTreeSet::from([".".to_owned()]);
        let owners = [
            BTreeSet::from(["."]),
            BTreeSet::from(["."]),
            BTreeSet::from([".", "new"]),
        ];
        assert!(matches!(
            edge.resolve(docs, owners.each_ref(), &workspaces, &initial),
            Err(LockfileError::ResolutionRequired { .. })
        ));
    }
}
