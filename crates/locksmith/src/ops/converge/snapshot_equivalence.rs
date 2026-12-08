//! Compare records assembled from the two input snapshot indexes.
use serde_json::Map;

use crate::{
    Value,
    model::{
        graph::{self, same_snapshot, snapshot_key},
        pin,
    },
};

/// Resolve each edge in its source index. Flattened peer identities can also
/// denote a release whose concrete provider edge carries a nested context.
pub(super) fn same_reference(
    name: &str,
    (a, left_side): (&str, usize),
    (b, right_side): (&str, usize),
    snapshots: [Option<&Map<String, Value>>; 2],
    flat: bool,
) -> bool {
    let target = |side: usize, name: &str, reference: &str| {
        let key = snapshot_key(name, reference, snapshots[side]);
        if snapshots[side].is_some_and(|map| map.contains_key(&key)) {
            key
        } else {
            // A rebound provider or restored child may come from the other input.
            snapshot_key(name, reference, snapshots[1 - side])
        }
    };

    if a.starts_with("link:") || b.starts_with("link:") {
        return a == b;
    }
    if a == b
        && (left_side == right_side || !snapshots.iter().flatten().any(|map| map.contains_key(a)))
    {
        return true;
    }
    crate::peer::same_binding(
        &target(left_side, name, a),
        &target(right_side, name, b),
        flat,
    )
}

/// Compare the resolved dependency targets and metadata of two snapshot records.
/// Reachability supplies optionality. The source indexes disambiguate full and relative references.
pub(super) fn same_record(
    (left, left_side): (&Value, usize),
    (right, right_side): (&Value, usize),
    snapshots: [Option<&Map<String, Value>>; 2],
) -> bool {
    if left_side == right_side && same_snapshot(left, right) {
        return true;
    }
    matching_edges(left, right, |_, name, a, b| {
        same_reference(name, (a, left_side), (b, right_side), snapshots, false)
    })
}

fn matching_edges<'a>(
    left: &'a Value,
    right: &Value,
    mut edge_matches: impl FnMut(&'a str, &'a str, &'a str, &str) -> bool,
) -> bool {
    let (Some(left), Some(right)) = (left.as_object(), right.as_object()) else {
        return false;
    };
    left.len() - usize::from(left.contains_key("optional"))
        == right.len() - usize::from(right.contains_key("optional"))
        && left
            .iter()
            .filter(|(field, _)| *field != "optional")
            .all(|(field, value)| {
                let Some(other) = right.get(field) else {
                    return false;
                };
                if !matches!(field.as_str(), "dependencies" | "optionalDependencies") {
                    return value == other;
                }
                let (Some(a), Some(b)) = (value.as_object(), other.as_object()) else {
                    return false;
                };
                a.len() == b.len()
                    && a.iter().all(|(name, reference)| {
                        reference
                            .as_str()
                            .zip(b.get(name).and_then(Value::as_str))
                            .is_some_and(|(a, b)| edge_matches(field, name, a, b))
                    })
            })
}

/// A flattened peer in a shared key names only its release. Keep the concrete
/// binding witnessed by the install when the selected consumer asks for it.
/// All ordinary edges, dependency groups and metadata must still agree.
pub(super) fn installed_peer_edges<'a>(
    docs: [&'a Value; 2],
    key: &str,
    (rebound, source): (&Value, usize),
) -> Option<Vec<(&'a str, &'a str, &'a str)>> {
    let [base, donor] = docs;
    let release = pin::package_key(key);
    let package = &base["packages"][release];
    let immutable = |release: &str| {
        let package = &base["packages"][release];
        package["resolution"]["integrity"].is_string()
            && graph::same_package(package, &donor["packages"][release])
    };
    if !immutable(release) {
        return None;
    }
    let encoded = crate::peer::explicit_bindings(key)?;
    let snapshots = docs.map(|doc| graph::section(doc, "snapshots"));
    let installed = &donor["snapshots"][key];
    let installed_binding = |group: &str, name: &str, old: &str, new: &str| {
        let &version = encoded.get(name)?;
        let witness = installed[group][name].as_str()?;
        let (before, after) = graph::matching_child_instances(docs, name, old, witness)?;
        let provider = pin::package_key(&before);
        (package["peerDependencies"].get(name).is_some()
            && provider.rsplit_once('@') == Some((name, version))
            && immutable(provider)
            && snapshots[0].is_some_and(|s| s.contains_key(&before))
            && snapshots[1].is_some_and(|s| s.contains_key(&after))
            && same_reference(name, (new, source), (witness, 1), snapshots, false))
        .then_some(witness)
    };
    let mut bindings = Vec::new();
    let compatible = matching_edges(&base["snapshots"][key], rebound, |group, name, old, new| {
        if same_reference(name, (old, 0), (new, source), snapshots, false) {
            return true;
        }
        if let Some(witness) = installed_binding(group, name, old, new) {
            bindings.push((group, name, witness));
            return true;
        }
        false
    });
    compatible.then_some(bindings)
}
