//! Apply package extensions and compare their observable readPackage inputs.
use super::{EXTENSION_GROUPS, WorkspaceConfig};
use crate::{
    LockfileError, Value,
    model::{error::missing, manifest, pin, schema},
};
use serde_json::Map;
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap},
};

fn same_extension_rule_order(a: &Map<String, Value>, b: &Map<String, Value>) -> bool {
    if a.keys().eq(b.keys()) {
        return true;
    }
    let positions: HashMap<_, _> = b.keys().zip(0_usize..).collect();
    let mut seen: HashMap<_, BTreeMap<_, _>> = HashMap::new();
    for selector in a.keys() {
        let (name, range) = pin::selector(selector);
        let position = positions[selector];
        let earlier = seen.entry(name).or_default();
        // Only an inverted pair of rules that can match the same release
        // can change the order of inputs to readPackage.
        if earlier
            .range(position..)
            .any(|(_, &other)| range.is_none_or(|range| manifest::intersects(other, range)))
        {
            return false;
        }
        earlier.insert(position, range);
    }
    true
}

// The values are already structurally equal. JS enumerates array-index keys
// numerically regardless of insertion order, including in nested peer metadata.
fn same_hook_key_order(a: &Value, b: &Value, sorted: bool) -> bool {
    match (a, b) {
        (Value::Object(a), Value::Object(b)) => {
            let non_index = |k: &&String| schema::array_index(k).is_none();
            (sorted || a.keys().filter(non_index).eq(b.keys().filter(non_index)))
                && a.iter().all(|(k, v)| same_hook_key_order(v, &b[k], false))
        }
        (Value::Array(a), Value::Array(b)) => a
            .iter()
            .zip(b)
            .all(|(a, b)| same_hook_key_order(a, b, false)),
        _ => true,
    }
}

impl WorkspaceConfig {
    // Native pnpm serializes its typed PackageExtension before hashing or
    // applying it. An empty dependency group survives, while a null group
    // and fields outside the schema are absent from that representation.
    pub(super) fn normalize_native_extensions(&mut self) {
        let Some(rules) = self
            .resolution
            .package_extensions
            .as_mut()
            .and_then(Value::as_object_mut)
        else {
            return;
        };
        for fields in rules.values_mut().filter_map(Value::as_object_mut) {
            fields.retain(|name, value| {
                EXTENSION_GROUPS.contains(&name.as_str()) && !value.is_null()
            });
            if let Some(peers) = fields
                .get_mut("peerDependenciesMeta")
                .and_then(Value::as_object_mut)
            {
                for meta in peers.values_mut().filter_map(Value::as_object_mut) {
                    meta.retain(|name, value| name == "optional" && !value.is_null());
                }
            }
        }
    }

    /// Compare extension inputs to readPackage using this workspace's pnpm version.
    pub fn matches_hook_extensions(&self, other: &Self) -> bool {
        let [left, right] = [self, other].map(|c| {
            c.resolution
                .package_extensions
                .as_ref()
                .filter(|v| !v.is_null() && !v.as_object().is_some_and(Map::is_empty))
        });
        if left != right {
            return false;
        }
        let (Some(a), Some(b)) = (
            left.and_then(Value::as_object),
            right.and_then(Value::as_object),
        ) else {
            return true;
        };
        if !same_extension_rule_order(a, b) {
            return false;
        }
        let sorted = self.sorted_extension_dependencies();
        a.iter().all(|(selector, rule)| {
            EXTENSION_GROUPS.iter().all(|field| {
                rule.get(*field)
                    .is_none_or(|v| same_hook_key_order(v, &b[selector][*field], sorted))
            })
        })
    }

    fn sorted_extension_dependencies(&self) -> bool {
        self.runner_semantics().sorts_extension_dependencies()
    }

    /// Apply project package extensions to an authored manifest before readPackage.
    ///
    /// # Errors
    /// Returns an error when an extended dependency group is not a mapping.
    pub fn extend_manifest<'a>(&self, raw: &'a Value) -> Result<Cow<'a, Value>, LockfileError> {
        let mut result = Cow::Borrowed(raw);
        let Some(name) = raw["name"].as_str() else {
            return Ok(result);
        };
        let version = raw["version"].as_str().unwrap_or("");
        for (selector, extension) in self
            .resolution
            .package_extensions
            .as_ref()
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            if !manifest::parent_matches(selector, name, version) {
                continue;
            }
            for field in EXTENSION_GROUPS {
                if let Some(additions) = extension.get(field).and_then(Value::as_object) {
                    let mut merged = additions.clone();
                    // pnpm 12 enumerates extension fields in key order before spreading
                    // the existing manifest over them. Existing keys keep their values.
                    if self.sorted_extension_dependencies() {
                        merged.sort_keys();
                    }
                    if let Some(current) = result.get(field) {
                        merged.extend(
                            current
                                .as_object()
                                .ok_or_else(|| missing(&[name, field], "expected mapping"))?
                                .clone(),
                        );
                    }
                    result.to_mut()[field] = Value::Object(merged);
                }
            }
        }
        Ok(result)
    }
}
