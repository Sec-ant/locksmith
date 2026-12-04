//! Compare records assembled from the two input snapshot indexes.
use serde_json::Map;

use crate::{
    Value,
    model::graph::{same_snapshot, snapshot_key},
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
                            .is_some_and(|(a, b)| {
                                same_reference(
                                    name,
                                    (a, left_side),
                                    (b, right_side),
                                    snapshots,
                                    false,
                                )
                            })
                    })
            })
}
