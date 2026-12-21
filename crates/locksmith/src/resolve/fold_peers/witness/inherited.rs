//! Check a flattened peer that already resolved independently of an outer peer.
use super::*;

#[derive(Clone, Copy, Eq, Hash, Ord, PartialEq, PartialOrd)]
enum Provider {
    Compatible,
    RequiresWitness,
    Incompatible,
}

/// Follow the same importer, dependency groups and aliases in the three
/// graphs. An inherited peer and a deeper peer may already load distinct
/// instances. Keep that separation only where the incoming path already
/// had it and the target path witnesses the proposed concrete pair.
pub(super) fn recorded_split(
    source: &Index<'_>,
    projected: &Index<'_>,
    peers: &mut peer::Merger<'_>,
    parent: &str,
    name: &str,
    [old, new]: [&str; 2],
    config: &WorkspaceConfig,
) -> bool {
    let docs = [source.doc, projected.base, projected.doc];
    let provider = |pins: [Option<String>; 3]| {
        let pin = pins[2].as_deref()?;
        let key = resolved(docs[2], name, pin, &mut String::new());
        if key == Some(new) {
            return Some(Provider::Compatible);
        }
        let [installed, target] = [0, 1]
            .map(|side| resolved(docs[side], name, pins[side].as_deref()?, &mut String::new()));
        Some(
            if let (Some(installed), Some(key)) = (installed, key)
                && installed != old
                && target == Some(key)
                && [installed, key].iter().all(|k| {
                    pin::package_key(k) == pin::package_key(new)
                        && patch::hash_in_key(k) == patch::hash_in_key(new)
                })
            {
                Provider::RequiresWitness
            } else {
                Provider::Incompatible
            },
        )
    };

    // Index just the surviving paths ending at this peer's consumer. Other
    // branches can have independent, explicitly supplied instances.
    let mut children = HashMap::<_, Vec<_>>::new();
    let mut pending = Vec::new();
    let mut seen = HashSet::new();
    let mut ancestors = vec![parent];
    while let Some(key) = ancestors.pop() {
        if !seen.insert(key) {
            continue;
        }
        for (caller, group, dep) in projected.callers(key).into_iter().flatten() {
            match caller {
                Caller::Snapshot(owner) => {
                    children.entry(owner).or_default().push((group, dep, key));
                    ancestors.push(owner);
                }
                Caller::Importer(id) => {
                    let pins = docs.map(|doc| {
                        peer::importer_scope(
                            &doc["importers"],
                            id,
                            config.resolution.workspace_root_peers,
                        )
                        .remove(name)
                    });
                    let inputs = [0, 1].map(|side| {
                        let raw = docs[side]["importers"][id][group][dep]["version"].as_str()?;
                        aligned(docs[side], dep, raw, docs[2], key, side == 1)
                    });
                    let supplied = pins.each_ref().map(Option::is_some);
                    pending.push((
                        key,
                        inputs,
                        provider(pins).unwrap_or(Provider::Compatible),
                        false,
                        supplied,
                    ));
                }
            }
        }
    }

    let mut visited = HashSet::new();
    let mut reached = false;
    while let Some((key, inputs, mut verdict, mut split, mut supplied)) = pending.pop() {
        if !visited.insert((key, inputs, verdict, split, supplied)) {
            continue;
        }
        if key == parent {
            reached = true;
            match verdict {
                Provider::Compatible => continue,
                Provider::RequiresWitness if split => {
                    let pins = [0, 1].map(|side| {
                        let consumer = inputs[side]?;
                        if pin::package_key(consumer) != pin::package_key(parent) {
                            return None;
                        }
                        let (_, raw) = graph::dependency(&docs[side]["snapshots"][consumer], name)?;
                        resolved(docs[side], name, raw, &mut String::new())
                    });
                    if pins == [Some(old), Some(new)] {
                        continue;
                    }
                }
                _ => (),
            }
            return false;
        }
        let owners = [inputs[0], inputs[1], Some(key)];
        let pins = std::array::from_fn(|i| {
            let (pin, kind) = local_binding(docs[i], owners[i]?, name)?;
            if supplied[i] && kind == BindingName::Alias {
                return None;
            }
            supplied[i] = true;
            Some(pin)
        });
        if let Some(choice) = provider(pins) {
            let inherited =
                graph::declares_peer(docs[2], &docs[2]["packages"][pin::package_key(key)], name)
                    && [0, 1].into_iter().all(|side| {
                        inputs[side].is_some_and(|k| {
                            graph::declares_peer(
                                docs[side],
                                &docs[side]["packages"][pin::package_key(k)],
                                name,
                            ) && peers
                                .binding_context(side, k, &BTreeMap::new())
                                .is_some_and(|p| p.contains_key(name))
                        })
                    });
            if inherited {
                verdict = verdict.max(choice);
                split |= choice == Provider::RequiresWitness;
            } else {
                // A local supplier can shadow the workspace, but a different
                // local instance cannot witness this inherited split.
                verdict = if choice == Provider::Compatible {
                    choice
                } else {
                    Provider::Incompatible
                };
                split = false;
            }
        }
        for &(group, dep, child) in children.get(key).into_iter().flatten() {
            let next = [0, 1].map(|side| {
                let raw = docs[side]["snapshots"][inputs[side]?][group][dep].as_str()?;
                aligned(docs[side], dep, raw, docs[2], child, side == 1)
            });
            pending.push((child, next, verdict, split, supplied));
        }
    }
    reached
}

pub(in crate::resolve::fold_peers) fn aligned<'a>(
    doc: &'a Value,
    dep: &str,
    raw: &str,
    output: &Value,
    key: &str,
    target: bool,
) -> Option<&'a str> {
    let prior = resolved(doc, dep, raw, &mut String::new())?;
    let a = pin::package_key(prior);
    let b = pin::package_key(key);
    let (name, version) = pin::package_parts(a)?;
    let (other, current) = pin::package_parts(b)?;
    let compatible = if a == b {
        graph::same_package(&doc["packages"][a], &output["packages"][b])
    } else {
        // The installed path is being rekeyed. Only its historical witness
        // can refer to an earlier release of the same registry package.
        target
            && version.parse::<node_semver::Version>().is_ok()
            && current.parse::<node_semver::Version>().is_ok()
    };
    (name == other
        && compatible
        && patch::hash_in_key(prior) == patch::hash_in_key(key)
        && doc["packages"][a]["resolution"]["integrity"].is_string()
        && output["packages"][b]["resolution"]["integrity"].is_string())
    .then_some(prior)
}
