//! In v13 each package holds metadata, edges shared by all its installed
//! instances, and an optional list of the differences between those instances.
use super::{DEPS, Object, PEERS, Result, invalid, object, put, take_map};
use crate::{Value, model::pin};
use serde_json::json;

fn relocate(record: &mut Object, resolution: &mut Object, field: &str) -> Result<()> {
    if let Some(value) = record.remove(field) {
        if resolution.get(field).is_some_and(|old| old != &value) {
            return Err(invalid(format!(
                "conflicting {field} in package and resolution"
            )));
        }
        resolution.insert(field.into(), value);
    }
    Ok(())
}

fn expand_resolution(key: &str, package: &mut Object) -> Result<bool> {
    let (_, locator) =
        pin::package_parts(key).ok_or_else(|| invalid(format!("invalid package key {key}")))?;
    let mut resolution = take_map(package, "resolution")?;
    if resolution.is_empty() {
        if !package.contains_key("integrity") {
            let directory = locator
                .strip_prefix("file:")
                .ok_or_else(|| invalid(format!("missing resolution for {key}")))?;
            resolution.insert("type".into(), "directory".into());
            resolution.insert("directory".into(), directory.into());
        } else if locator.starts_with("crate:") {
            resolution.insert("type".into(), "crate".into());
        }
    }
    for key in ["integrity", "revision"] {
        relocate(package, &mut resolution, key)?;
    }
    // Platform archives are opaque to graph operations. pnpm 12.29 moved
    // integrity from variant.resolution to variant; retain either spelling.
    if let Some(variants) = resolution.get("variants").and_then(Value::as_array) {
        for variant in variants {
            if let (Some(outer), Some(inner)) = (
                variant.get("integrity"),
                variant["resolution"].get("integrity"),
            ) && outer != inner
            {
                return Err(invalid(format!("conflicting variant integrity for {key}")));
            }
        }
    }
    let directory = resolution.get("type").is_some_and(|v| v == "directory");
    package.insert("resolution".into(), resolution.into());
    Ok(directory)
}

fn split_peers(package: &mut Object, shared: &mut Object) -> Result<()> {
    let mut ranges = Object::new();
    let mut meta = Object::new();
    let mut bindings = Object::new();
    for (name, peer) in take_map(package, PEERS)? {
        if peer.is_string() {
            ranges.insert(name, peer);
            continue;
        }
        let mut details = object(peer, &name)?;
        if let Some(range) = details.remove("specifier") {
            ranges.insert(name.clone(), range);
        }
        if let Some(optional) = details.remove("optional") {
            meta.insert(name.clone(), json!({"optional":optional}));
        }
        if !details.is_empty() {
            bindings.insert(name, details.into());
        }
    }
    put(package, PEERS, ranges);
    put(package, "peerDependenciesMeta", meta);
    put(shared, PEERS, bindings);
    Ok(())
}

fn split_dependencies(directory: bool, package: &mut Object, shared: &mut Object) -> Result<()> {
    // Converted v9 directory records without declared ranges use version-only
    // maps (or an explicit empty map). A bare string records both fields.
    let recorded = directory
        && !package.contains_key("specifiers")
        && (DEPS.iter().all(|&g| !package.contains_key(g))
            || DEPS
                .iter()
                .filter_map(|&g| package.get(g)?.as_object())
                .flat_map(|m| m.values())
                .any(|v| v.is_string() || v.get("specifier").is_some()));
    let mut specifiers = Object::new();
    let mut injected = Vec::new();
    for group in DEPS {
        let mut declared = Object::new();
        let mut edges = Object::new();
        for (name, mut dep) in take_map(package, group)? {
            if let Some(map) = dep.as_object_mut() {
                let spec = map.remove("specifier");
                let inject = map.remove("injected");
                if !recorded && (spec.is_some() || inject.is_some()) {
                    return Err(invalid(format!(
                        "unexpected local dependency fields for {name}"
                    )));
                }
                if inject.as_ref().is_some_and(|v| {
                    !v.is_boolean() || !map.contains_key("version") && spec.is_none()
                }) || spec.as_ref().is_some_and(|v| !v.is_string())
                {
                    return Err(invalid(format!("invalid directory dependency {name}")));
                }
                if inject.is_some_and(|v| v == true) {
                    injected.push(name.clone());
                }
                if let Some(spec) = spec {
                    declared.insert(name.clone(), spec);
                    if map.is_empty() {
                        continue;
                    }
                }
            } else if recorded {
                declared.insert(name.clone(), dep.clone());
            }
            edges.insert(name, dep);
        }
        put(&mut specifiers, group, declared);
        put(shared, group, edges);
    }
    if recorded {
        if !injected.is_empty() {
            injected.sort_unstable();
            specifiers.insert("injected".into(), injected.into());
        }
        package.insert("specifiers".into(), specifiers.into());
    }
    Ok(())
}

fn valid_specifiers(specs: &Value) -> bool {
    specs.as_object().is_some_and(|map| {
        map.iter().all(|(field, value)| match field.as_str() {
            "manifestSource" => matches!(value.as_str(), Some("path" | "workspace")),
            "dependencies" | "optionalDependencies" => value
                .as_object()
                .is_some_and(|deps| deps.values().all(Value::is_string)),
            "dependenciesMeta" => value.is_object(),
            _ => false,
        })
    })
}

// Charge the owned payload of additional copies. A compact input can
// otherwise multiply a shared map by thousands of snapshot variants.
fn map_bytes(map: &Object) -> usize {
    map.iter()
        .map(|(k, v)| size_of::<String>() + k.len() + value_bytes(v))
        .sum()
}

fn value_bytes(value: &Value) -> usize {
    size_of::<Value>()
        + match value {
            Value::Array(list) => list.iter().map(value_bytes).sum(),
            Value::Object(map) => map_bytes(map),
            Value::String(s) => s.len(),
            _ => 0,
        }
}

pub(super) fn split(
    key: &str,
    mut package: Object,
    remaining: &mut usize,
) -> Result<(Object, Vec<Value>)> {
    let directory = expand_resolution(key, &mut package)?;
    if package.contains_key("peerDependenciesMeta") {
        return Err(invalid(format!("unexpected peerDependenciesMeta in {key}")));
    }
    // 12.20 and 12.21 stored directory declarations separately. In these
    // records a bare dependency string is just the installed version.
    if package
        .get("specifiers")
        .is_some_and(|specs| !directory || !valid_specifiers(specs))
    {
        return Err(invalid(format!("invalid directory specifiers in {key}")));
    }
    let mut shared = Object::new();
    split_peers(&mut package, &mut shared)?;
    split_dependencies(directory, &mut package, &mut shared)?;
    for field in ["id", "optional", "unboundPeerDependencies"] {
        if let Some(value) = package.remove(field) {
            shared.insert(field.into(), value);
        }
    }
    let Some(variants) = package.remove("snapshots") else {
        return Ok((package, vec![shared.into()]));
    };
    let Value::Array(variants) = variants else {
        return Err(invalid(format!("{key}/snapshots must be a list")));
    };
    if variants.is_empty() {
        return Err(invalid(format!("no snapshots for {key}")));
    }
    let copies = variants.len() - 1;
    if copies > 0 {
        let cost = (key.len() + map_bytes(&shared)).saturating_mul(copies);
        *remaining = remaining
            .checked_sub(cost)
            .ok_or_else(|| invalid("shared snapshot expansion exceeds 64 MiB"))?;
    }
    let mut records = Vec::with_capacity(variants.len());
    for (index, variant) in variants.into_iter().enumerate() {
        let mut record = if index == copies {
            std::mem::take(&mut shared)
        } else {
            shared.clone()
        };
        for (field, value) in object(variant, key)? {
            if matches!(
                field.as_str(),
                "dependencies" | "optionalDependencies" | PEERS
            ) {
                // NextSnapshotEntry::over adds shared bindings last.
                let mut edges = object(value, &field)?;
                edges.extend(take_map(&mut record, &field)?);
                put(&mut record, &field, edges);
            } else {
                if !matches!(
                    field.as_str(),
                    "id" | "optional" | "unboundPeerDependencies"
                ) {
                    return Err(invalid(format!("unexpected snapshot field {key}/{field}")));
                }
                if field != "optional" || record.get("optional").is_none_or(|v| v != true) {
                    record.insert(field, value);
                }
            }
        }
        records.push(record.into());
    }
    Ok((package, records))
}

fn compact_resolution(key: &str, package: &mut Object) -> Result<()> {
    let mut resolution = take_map(package, "resolution")?;
    let locator = pin::package_parts(key).expect("package key").1;
    // A crate locator with top-level integrity implies type: crate. An
    // explicit, untyped resolution must stay explicit to suppress inference.
    if (!resolution.contains_key("type") && !locator.starts_with("crate:"))
        || resolution
            .get("type")
            .is_some_and(|kind| kind == "binary" || kind == "crate")
    {
        for field in ["integrity", "revision"] {
            // A revision alone cannot reconstruct a registry resolution.
            if field == "revision" && resolution.len() == 1 && !package.contains_key("integrity") {
                break;
            }
            if let Some(value) = resolution.remove(field) {
                package.insert(field.into(), value);
            }
        }
    }
    let implied = resolution.get("type").is_some_and(|kind| {
        (kind == "directory"
            && resolution.len() == 2
            && locator
                .strip_prefix("file:")
                .is_some_and(|path| resolution.get("directory").is_some_and(|v| v == path)))
            || (kind == "crate"
                && resolution.len() == 1
                && locator.starts_with("crate:")
                && package.contains_key("integrity"))
    });
    if !implied {
        put(package, "resolution", resolution);
    }
    Ok(())
}

// Hoist only entries present with the same value in *every* instance.
// Absence matters for optional dependencies and unbound peer sets.
fn common(variants: &mut [Value]) -> Object {
    let mut shared = Object::new();
    let (first, rest) = variants.split_first().expect("nonempty instance group");
    for (key, value) in first.as_object().unwrap() {
        if let Some(entries) = value.as_object() {
            let equal = entries
                .iter()
                .filter(|(k, v)| rest.iter().all(|s| s[key].get(*k) == Some(*v)))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            put(&mut shared, key, equal);
        } else if rest.iter().all(|s| s.get(key) == Some(value)) {
            shared.insert(key.clone(), value.clone());
        }
    }
    for variant in variants {
        let data = variant.as_object_mut().unwrap();
        for (key, value) in &shared {
            if let Some(fields) = value.as_object() {
                let rest = data.get_mut(key).unwrap().as_object_mut().unwrap();
                rest.retain(|name, _| !fields.contains_key(name));
                if !rest.is_empty() {
                    continue;
                }
            }
            data.remove(key);
        }
    }
    shared
}

fn join_peers(metadata: &mut Object, fields: &mut Object) -> Result<()> {
    let mut peers = take_map(fields, PEERS)?;
    let mut ranges = take_map(metadata, PEERS)?;
    let meta = take_map(metadata, "peerDependenciesMeta")?;
    for name in ranges.keys().chain(meta.keys()) {
        peers.entry(name.clone()).or_insert(Value::Null);
    }
    for (name, entry) in &mut peers {
        let mut details = Object::new();
        if let Some(range) = ranges.remove(name) {
            details.insert("specifier".into(), range);
        }
        if let Some(binding) = entry.as_object_mut() {
            for field in ["version", "with"] {
                if let Some(v) = binding.remove(field) {
                    details.insert(field.into(), v);
                }
            }
        }
        if let Some(flag) = meta.get(name).and_then(|m| m.get("optional")) {
            details.insert("optional".into(), flag.clone());
        }
        if entry["below"] == true {
            details.insert("below".into(), true.into());
        }
        *entry = if details.len() == 1 && details.contains_key("specifier") {
            details.remove("specifier").unwrap()
        } else {
            details.into()
        };
    }
    put(metadata, PEERS, peers);
    Ok(())
}

fn join_local(metadata: &mut Object, fields: &mut Object) -> Result<()> {
    let specifiers = metadata.remove("specifiers");
    let empty = specifiers.is_none() && !DEPS.iter().any(|&g| fields.contains_key(g));
    let specs = specifiers.unwrap_or(Value::Null);
    for group in DEPS {
        let mut deps = take_map(fields, group)?;
        for (name, _) in super::entries(&specs, group) {
            deps.entry(name.clone()).or_insert(Value::Null);
        }
        for (name, dep) in &mut deps {
            let injected = specs["injected"]
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v == name));
            let spec = &specs[group][name];
            if !injected && dep.is_string() && spec == dep {
                continue;
            }
            let mut details = Object::new();
            if !spec.is_null() {
                details.insert("specifier".into(), spec.clone());
            }
            match dep.take() {
                Value::Object(map) => details.extend(map),
                Value::Null => (),
                pin => {
                    details.insert("version".into(), pin);
                }
            }
            if injected {
                details.insert("injected".into(), true.into());
            }
            *dep = details.into();
        }
        put(fields, group, deps);
    }
    if empty {
        fields.insert("dependencies".into(), json!({}));
    }
    Ok(())
}

pub(super) fn join(
    key: &str,
    mut metadata: Object,
    mut variants: Vec<Value>,
    separate_specifiers: bool,
) -> Result<Value> {
    let mut fields = if variants.len() == 1 {
        object(variants.pop().unwrap(), key)?
    } else {
        let shared = common(&mut variants);
        metadata.insert("snapshots".into(), variants.into());
        shared
    };
    let legacy = metadata.get("specifiers").is_some_and(|specs| {
        specs.get("manifestSource").is_some()
            || specs.get("dependenciesMeta").is_some()
            || (separate_specifiers && specs.get("injected").is_none())
    });
    if !legacy
        && metadata
            .get("resolution")
            .is_some_and(|r| r["type"] == "directory")
    {
        join_local(&mut metadata, &mut fields)?;
    }
    compact_resolution(key, &mut metadata)?;
    join_peers(&mut metadata, &mut fields)?;
    metadata.extend(fields);
    Ok(metadata.into())
}
