//! pnpm lockfile YAML formatting for fields whose source bytes have changed.
//! Adapted from pnpm v12.14.0 (pnpm/crates/lockfile/src/yaml_emit). See yaml/LICENSE.
mod implicit;
mod scalars;

pub(super) use implicit::resolves_implicitly;

use std::cmp::Ordering;
use std::fmt::Write as _;

use serde_json::{Map, Value};

use super::INDENT;
pub(crate) use crate::model::schema::code_unit_cmp;
use scalars::{write_scalar, write_scalar_into};

const SINGLE_LINE_KEYS: [&str; 4] = ["cpu", "engines", "os", "libc"];

const ORDERED_KEYS: [&str; 20] = [
    "resolution",
    "id",
    "name",
    "version",
    "engines",
    "cpu",
    "os",
    "libc",
    "deprecated",
    "hasBin",
    "prepare",
    "requiresBuild",
    "bundleDependencies",
    "peerDependencies",
    "peerDependenciesMeta",
    "dependencies",
    "optionalDependencies",
    "transitivePeerDependencies",
    "dev",
    "optional",
];

const ROOT_KEYS: [&str; 10] = [
    "lockfileVersion",
    "settings",
    "catalogs",
    "overrides",
    "packageExtensionsChecksum",
    "pnpmfileChecksum",
    "untrackedPnpmfileReadPackageHook",
    "patchedDependencies",
    "importers",
    "packages",
];

const PNPM9_IMPORTER_KEYS: [&str; 13] = [
    "lockfileVersion",
    "settings",
    "catalogs",
    "overrides",
    "packageExtensionsChecksum",
    "pnpmfileChecksum",
    "patchedDependencies",
    "dependencies",
    "optionalDependencies",
    "devDependencies",
    "dependenciesMeta",
    "importers",
    "packages",
];

const SETTINGS_KEYS: [&str; 6] = [
    "autoInstallPeers",
    "dedupePeers",
    "projectScopedOptionalPeers",
    "excludeLinksFromLockfile",
    "peersSuffixMaxLength",
    "injectWorkspacePackages",
];

/// Top-level sections whose direct keys are ordered in code-unit lexicographic order.
/// `overrides` preserves its original key order.
pub(crate) const LEXICOGRAPHIC_SECTIONS: [&str; 6] = [
    "importers",
    "packages",
    "snapshots",
    "catalogs",
    "time",
    "patchedDependencies",
];

/// YAML caps a simple key at 1024 UTF-16 code units; longer keys use explicit `?` / `:`.
const EXPLICIT_KEY_THRESHOLD: usize = 1024;

pub(crate) fn root_order(left: &str, right: &str) -> Ordering {
    priority_cmp(&ROOT_KEYS, left, right)
}

pub(crate) fn record_order(left: &str, right: &str) -> Ordering {
    priority_cmp(&ORDERED_KEYS, left, right)
}

pub(crate) fn is_map_sorted_by(map: &Map<String, Value>, cmp: fn(&str, &str) -> Ordering) -> bool {
    map.keys().is_sorted_by(|a, b| cmp(a, b).is_le())
}

fn importer_order_pnpm9(left: &str, right: &str) -> Ordering {
    priority_cmp(&PNPM9_IMPORTER_KEYS, left, right)
}

fn settings_rank(key: &str) -> Option<usize> {
    SETTINGS_KEYS.iter().position(|entry| *entry == key)
}

fn is_settings_sorted(map: &Map<String, Value>) -> bool {
    map.keys().filter_map(|k| settings_rank(k)).is_sorted()
}

fn sort_settings_map(map: &Map<String, Value>) -> Map<String, Value> {
    let mut known: Vec<_> = map
        .iter()
        .filter_map(|(k, v)| settings_rank(k).map(|rank| (rank, k, v)))
        .collect();
    known.sort_by_key(|(rank, _, _)| *rank);
    let mut known = known.into_iter();
    let mut sorted = Map::with_capacity(map.len());
    for (k, v) in map {
        let (next_k, next_v) = if settings_rank(k).is_some() {
            let (_, nk, nv) = known.next().expect("matching known key count");
            (nk, nv)
        } else {
            (k, v)
        };
        sorted.insert(next_k.clone(), next_v.clone());
    }
    sorted
}

pub(crate) fn validate_order(
    document: &Value,
    kind: crate::DocumentKind,
    pnpm9: bool,
) -> Vec<crate::ValidationIssue> {
    let mut issues = Vec::new();
    let Some(root) = document.as_object() else {
        return issues;
    };
    let mut push = |path: &[&str], msg: &str| {
        issues.push(crate::model::error::issue(kind, path, msg));
    };
    if !is_map_sorted_by(root, root_order) {
        push(&[], "top-level keys are not in canonical order");
    }
    if root
        .get("settings")
        .and_then(Value::as_object)
        .is_some_and(|s| !is_settings_sorted(s))
    {
        push(&["settings"], "keys are not in canonical order");
    }
    for section in LEXICOGRAPHIC_SECTIONS {
        let Some(map) = root.get(section).and_then(Value::as_object) else {
            continue;
        };
        if !is_map_sorted_by(map, code_unit_cmp) {
            push(&[section], "keys are not in sorted order");
        }
        let (cmp, msg): (fn(&str, &str) -> Ordering, &str) = match section {
            "importers" => (
                if pnpm9 {
                    importer_order_pnpm9
                } else {
                    root_order
                },
                "fields are not in canonical order",
            ),
            "catalogs" => (code_unit_cmp, "keys are not in sorted order"),
            "packages" | "snapshots" => (record_order, "fields are not in canonical order"),
            _ => continue,
        };
        for (entry, record) in map {
            if record
                .as_object()
                .is_some_and(|m| !is_map_sorted_by(m, cmp))
            {
                push(&[section, entry], msg);
            }
        }
    }
    issues
}

pub(crate) fn render_document(document: &Value, output: &mut String, pnpm9: bool) {
    let mut fields: Vec<_> = document
        .as_object()
        .expect("validated document is a mapping")
        .iter()
        .collect();
    fields.sort_unstable_by(|(a, _), (b, _)| root_order(a, b));
    for (i, (key, value)) in fields.into_iter().enumerate() {
        if i > 0 {
            output.push_str(if output.ends_with('\n') { "\n" } else { "\n\n" });
        }
        if super::document::SECTIONS.contains(&key.as_str())
            && let Some(map) = value.as_object().filter(|m| !m.is_empty())
        {
            output.push_str(key);
            output.push_str(":\n\n");
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_unstable_by(|(a, _), (b, _)| code_unit_cmp(a, b));
            for (j, (entry, val)) in entries.into_iter().enumerate() {
                if j > 0 {
                    output.push_str(if output.ends_with('\n') { "\n" } else { "\n\n" });
                }
                write_entry_with_version(output, Some(key), entry, val, pnpm9);
            }
        } else if key == "settings"
            && let Some(map) = value.as_object().filter(|m| !is_settings_sorted(m))
        {
            write_entry_with_version(
                output,
                None,
                key,
                &Value::Object(sort_settings_map(map)),
                pnpm9,
            );
        } else {
            write_entry_with_version(output, None, key, value, pnpm9);
        }
    }
    if !output.is_empty() {
        output.push('\n');
    }
}

pub(super) fn write_entry(output: &mut String, section: Option<&str>, key: &str, value: &Value) {
    write_entry_with_version(output, section, key, value, false);
}

pub(super) fn render_entry_into(output: &mut String, key: &str, value: &Value, level: usize) {
    Writer {
        out: output,
        priority: None,
    }
    .entry(key, value, level);
}

pub(super) fn scalar(value: &str) -> String {
    write_scalar(value, 0, true, true)
}

fn write_entry_with_version(
    output: &mut String,
    section: Option<&str>,
    key: &str,
    value: &Value,
    pnpm9: bool,
) {
    let priority: Option<&[&str]> = match (section, key) {
        (Some("importers"), _) => Some(if pnpm9 {
            &PNPM9_IMPORTER_KEYS
        } else {
            &ROOT_KEYS
        }),
        (Some("packages" | "snapshots"), _) => Some(&ORDERED_KEYS),
        (None, "catalogs" | "time" | "patchedDependencies") => Some(&[]),
        _ => None,
    };
    let level = usize::from(section.is_some());
    if level == 1 {
        output.push_str("  ");
    }
    Writer {
        out: output,
        priority,
    }
    .entry(key, value, level);
}

/// Array-index keys first (matching JS `Object.keys`), then prioritized keys,
/// then remaining keys in UTF-16 code-unit order.
fn priority_cmp(priority: &[&str], left: &str, right: &str) -> Ordering {
    match (
        crate::model::schema::array_index(left),
        crate::model::schema::array_index(right),
    ) {
        (Some(a), Some(b)) => return a.cmp(&b),
        (Some(_), None) => return Ordering::Less,
        (None, Some(_)) => return Ordering::Greater,
        (None, None) => {}
    }
    let rank = |key: &str| priority.iter().position(|entry| *entry == key);
    match (rank(left), rank(right)) {
        (Some(a), Some(b)) => a.cmp(&b),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => code_unit_cmp(left, right),
    }
}

fn is_single_line_map(object_key: Option<&str>, map: &Map<String, Value>) -> bool {
    match object_key {
        Some(key) if SINGLE_LINE_KEYS.contains(&key) => true,
        Some("resolution") => !matches!(
            map.get("type").and_then(Value::as_str),
            Some("variations" | "binary")
        ),
        _ => false,
    }
}

struct Writer<'a> {
    out: &'a mut String,
    priority: Option<&'a [&'a str]>,
}

impl Writer<'_> {
    fn next_line(&mut self, level: usize, double_line: bool) {
        self.out.push('\n');
        if double_line {
            self.out.push('\n');
        }
        self.out.extend(std::iter::repeat_n(' ', INDENT * level));
    }

    fn for_entries<'v>(
        &mut self,
        map: &'v Map<String, Value>,
        mut visit: impl FnMut(&mut Self, &'v str, &'v Value),
    ) {
        if let Some(priority) = self.priority
            && map.len() > 1
            && !(priority.is_empty() && is_map_sorted_by(map, code_unit_cmp))
        {
            let mut entries: Vec<(&str, &Value)> =
                map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            entries.sort_unstable_by(|(a, _), (b, _)| priority_cmp(priority, a, b));
            for (k, v) in entries {
                visit(self, k, v);
            }
        } else {
            for (k, v) in map {
                visit(self, k, v);
            }
        }
    }

    fn entry(&mut self, key: &str, value: &Value, level: usize) {
        let key_start = self.out.len();
        write_scalar_into(self.out, key, level + 1, true, true);
        let explicit = self.out.len() - key_start > EXPLICIT_KEY_THRESHOLD
            && self.out[key_start..].encode_utf16().count() > EXPLICIT_KEY_THRESHOLD;
        if explicit {
            self.out.insert_str(key_start, "? ");
            self.next_line(level, false);
        }
        self.out.push(':');
        self.node(value, level + 1, true, explicit, Some(key), false, true);
    }

    #[allow(clippy::too_many_arguments)]
    fn node(
        &mut self,
        value: &Value,
        level: usize,
        block: bool,
        compact: bool,
        object_key: Option<&str>,
        force_single_line: bool,
        space: bool,
    ) {
        match value {
            Value::Object(map) => {
                let single_line = is_single_line_map(object_key, map);
                if !block || map.is_empty() || single_line {
                    if space {
                        self.out.push(' ');
                    }
                    self.out.push('{');
                    let mut first = true;
                    self.for_entries(map, |w, k, v| {
                        if !first {
                            w.out.push_str(", ");
                        }
                        first = false;
                        write_scalar_into(w.out, k, level, single_line, false);
                        w.out.push_str(": ");
                        w.node(v, level, false, false, None, single_line, false);
                    });
                    self.out.push('}');
                } else {
                    let double_line = level == 0
                        || matches!(object_key, Some("packages" | "importers" | "snapshots"));
                    let mut first = true;
                    self.for_entries(map, |w, k, v| {
                        if !compact || !first {
                            w.next_line(level, double_line);
                        } else {
                            // Compact block nodes always start after a sequence or key indicator.
                            w.out.push(' ');
                        }
                        first = false;
                        w.entry(k, v, level);
                    });
                }
            }
            Value::Array(seq) => {
                let single_line = object_key.is_some_and(|k| SINGLE_LINE_KEYS.contains(&k));
                if block && !seq.is_empty() && !single_line {
                    for (i, v) in seq.iter().enumerate() {
                        if !compact || i > 0 {
                            self.next_line(level, false);
                        } else {
                            self.out.push(' ');
                        }
                        self.out.push('-');
                        self.node(v, level + 1, true, true, None, false, true);
                    }
                } else {
                    if space {
                        self.out.push(' ');
                    }
                    self.out.push('[');
                    for (i, v) in seq.iter().enumerate() {
                        if i > 0 {
                            self.out.push_str(", ");
                        }
                        self.node(v, level, false, false, None, false, false);
                    }
                    self.out.push(']');
                }
            }
            Value::String(s) => {
                if space {
                    self.out.push(' ');
                }
                write_scalar_into(self.out, s, level, force_single_line, block);
            }
            Value::Bool(b) => {
                if space {
                    self.out.push(' ');
                }
                self.out.push_str(if *b { "true" } else { "false" });
            }
            Value::Number(n) => {
                if space {
                    self.out.push(' ');
                }
                let _ = write!(self.out, "{n}");
            }
            Value::Null => {
                if space {
                    self.out.push(' ');
                }
                self.out.push_str("null");
            }
        }
    }
}
