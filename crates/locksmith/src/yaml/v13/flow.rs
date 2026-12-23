//! Canonical v13 output is a YAML flow document. JSON strings and trailing
//! commas keep diffs local. Only platform constraints and simple resolutions
//! are inlined at package depth.
use super::{Object, RECORDS};
use crate::Value;
use std::fmt::Write;

fn order(map: &mut Object, priority: &[&str]) {
    let mut sorted = Object::new();
    for &field in priority {
        if let Some(value) = map.remove(field) {
            sorted.insert(field.into(), value);
        }
    }
    map.sort_keys();
    sorted.append(map);
    *map = sorted;
}

fn sort_entry(entry: &mut Value, project: bool) {
    let map = entry.as_object_mut().expect("entry mapping");
    order(
        map,
        if project {
            &["name"]
        } else {
            &[
                "resolution",
                "integrity",
                "version",
                "engines",
                "cpu",
                "os",
                "libc",
                "hasBin",
                "prepare",
                "bundledDependencies",
                "peerDependencies",
                "specifiers",
                "id",
                "optional",
                "dependencies",
                "optionalDependencies",
                "snapshots",
            ]
        },
    );
    for (field, value) in map {
        match (field.as_str(), value) {
            ("snapshots", Value::Array(variants)) if !project => {
                for child in variants {
                    sort_entry(child, false);
                }
            }
            (
                "dependencies" | "optionalDependencies" | "devDependencies" | "peerDependencies",
                Value::Object(entries),
            ) => {
                entries.sort_keys();
                for dep in entries.values_mut() {
                    if let Some(details) = dep.as_object_mut() {
                        order(
                            details,
                            &[
                                "specifier",
                                "version",
                                "with",
                                "injected",
                                "optional",
                                "tool",
                                "below",
                            ],
                        );
                    }
                }
            }
            (_, other) => other.sort_all_objects(),
        }
    }
}

pub(super) fn render(mut doc: Value, out: &mut String) {
    let root = doc.as_object_mut().unwrap();
    order(
        root,
        &[
            "lockfileVersion",
            "settings",
            "untrackedPnpmfileReadPackageHook",
            "projects",
            "packages",
        ],
    );
    if let Some(settings) = root.get_mut("settings").and_then(Value::as_object_mut) {
        settings.sort_keys();
        for field in RECORDS {
            if let Some(mut value) = settings.shift_remove(field) {
                if matches!(field, "catalogs" | "patchedDependencies") {
                    value.sort_all_objects();
                }
                settings.insert(field.into(), value);
            }
        }
    }
    if let Some(time) = root.get_mut("time").and_then(Value::as_object_mut) {
        time.sort_keys();
    }
    for section in ["projects", "packages"] {
        if let Some(entries) = root.get_mut(section).and_then(Value::as_object_mut) {
            entries.sort_keys();
            for entry in entries.values_mut() {
                sort_entry(entry, section == "projects");
            }
        }
    }
    emit(out, &doc, 0, "", false);
    out.push('\n');
}

fn quoted(out: &mut String, text: &str) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}') => {
                write!(out, "\\u{:04x}", c as u32).unwrap()
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn newline(out: &mut String, depth: usize) {
    out.push('\n');
    out.extend(std::iter::repeat_n('\t', depth));
}

fn emit(out: &mut String, value: &Value, depth: usize, key: &str, inline: bool) {
    let inline = inline
        || depth == 3
            && (matches!(key, "engines" | "cpu" | "os" | "libc")
                || key == "resolution"
                    && !matches!(value["type"].as_str(), Some("binary" | "variations")));
    let spaced = depth == 0 || (depth == 1 && matches!(key, "packages" | "projects"));
    let item = |out: &mut String, index: usize, name: Option<&str>, child: &Value| {
        if inline {
            if index != 0 {
                out.push_str(", ");
            }
        } else {
            if index != 0 && spaced {
                out.push('\n');
            }
            newline(out, depth + 1);
        }
        if let Some(name) = name {
            quoted(out, name);
            out.push_str(": ");
        }
        emit(out, child, depth + 1, name.unwrap_or(""), inline);
        if !inline {
            out.push(',');
        }
    };
    match value {
        Value::Object(map) => {
            out.push('{');
            for (i, (field, v)) in map.iter().enumerate() {
                item(out, i, Some(field), v);
            }
            if !inline && !map.is_empty() {
                newline(out, depth);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, v) in items.iter().enumerate() {
                item(out, i, None, v);
            }
            if !inline && !items.is_empty() {
                newline(out, depth);
            }
            out.push(']');
        }
        Value::String(text) => quoted(out, text),
        _ => write!(out, "{value}").unwrap(),
    }
}
