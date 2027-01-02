//! Parse ordinary lockfiles and preserve source ranges when rendering edits.
use super::{
    document::{
        FLOW_MAP_OPEN, SECTIONS, document_kind, document_options, document_ranges,
        has_document_prefix, is_document_end, needs_document_end, normalize_text,
    },
    format as yaml,
};

use std::{collections::BTreeMap, fmt, ops::Range, sync::Arc};

use serde::{
    Deserialize, Deserializer,
    de::{MapAccess, Visitor},
};
use serde_json::Map;
use serde_saphyr::Spanned;

use crate::{DocumentKind, LockfileError, Value, model::schema};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SourceRole {
    Current,
    Repair,
    Baseline,
}

#[derive(Debug)]
pub(crate) struct Source {
    pub(crate) text: Arc<String>,
    pub(crate) documents: BTreeMap<DocumentKind, Arc<Value>>,
    layouts: BTreeMap<DocumentKind, Layout>,
    pub(super) v13: BTreeMap<DocumentKind, super::v13::Hints>,
}

#[derive(Debug, Default)]
pub(super) struct Layout {
    pub(super) text: Arc<String>,
    pub(super) range: Range<usize>,
    pub(super) prefix: Range<usize>,
    pub(super) suffix: Range<usize>,
    pub(super) fields: BTreeMap<String, Range<usize>>,
    pub(super) entries: BTreeMap<String, Vec<(EntryKey, Range<usize>)>>,
    pub(super) rewritten_sections: Vec<String>,
    pub(super) original_spelling: BTreeMap<String, BTreeMap<String, Range<usize>>>,
}

impl Layout {
    pub(super) fn push_section_entries<'a>(
        &mut self,
        section: String,
        items: impl Iterator<Item = (&'a str, Range<usize>, Range<usize>)>,
    ) {
        let (minimum, maximum) = items.size_hint();
        let mut blocks = Vec::with_capacity(maximum.unwrap_or(minimum));
        let mut rewritten = false;
        let check_spelling = matches!(section.as_str(), "packages" | "snapshots");
        let is_packages = section == "packages";
        for (entry, block, header) in items {
            // Other YAML writers can expand pnpm's inline resolution or use
            // double quotes for scoped package IDs. Re-render these records
            // when composing a lock so a subsequent pnpm write is stable.
            if check_spelling {
                let raw = &self.text[block.clone()];
                if raw.starts_with("  \"@")
                    || raw.contains("\n      \"@")
                    || (is_packages && raw.contains("\n    resolution:\n      integrity:"))
                {
                    self.original_spelling
                        .entry(section.clone())
                        .or_default()
                        .insert(entry.to_owned(), block);
                    rewritten = true;
                    continue;
                }
            }
            let name = EntryKey::from_source(entry, &self.text, header);
            blocks.push((name, block));
        }
        if !blocks.iter().map(|(k, _)| k.text(&self.text)).is_sorted() {
            blocks.sort_unstable_by(|a, b| a.0.text(&self.text).cmp(b.0.text(&self.text)));
        }
        if rewritten {
            self.rewritten_sections.push(section.clone());
        }
        self.entries.insert(section, blocks);
    }
}

#[derive(Debug)]
pub(super) enum EntryKey {
    Source(Range<usize>),
    Decoded(Box<str>),
}

impl EntryKey {
    pub(super) fn from_source(key: &str, text: &str, header: Range<usize>) -> Self {
        let spelling = &text[header.clone()];
        for quote in ["", "'", "\""] {
            if spelling
                .strip_prefix(quote)
                .and_then(|s| s.strip_prefix(key))
                .and_then(|s| s.strip_prefix(quote))
                .is_some_and(|s| s.starts_with(':'))
            {
                let start = header.start + quote.len();
                return Self::Source(start..start + key.len());
            }
        }
        Self::Decoded(key.into())
    }
    pub(super) fn text<'a>(&'a self, source: &'a str) -> &'a str {
        match self {
            Self::Source(range) => &source[range.clone()],
            Self::Decoded(key) => key,
        }
    }
}

#[derive(Default)]
struct ParsedMap {
    value: Map<String, Value>,
    lines: Vec<usize>,
    sections: BTreeMap<String, Vec<usize>>,
}

struct MapVisitor {
    root: bool,
}

impl<'de> Visitor<'de> for MapVisitor {
    type Value = ParsedMap;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("a lockfile mapping")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<ParsedMap, M::Error> {
        let mut parsed = ParsedMap::default();
        while let Some(key) = map.next_key::<Spanned<String>>()? {
            let name = key.value;
            parsed.lines.push(key.referenced.line() as usize);
            let value = if self.root && SECTIONS.contains(&name.as_str()) {
                let entries = map.next_value::<Entries>()?.0;
                parsed.sections.insert(name.clone(), entries.lines);
                Value::Object(entries.value)
            } else {
                map.next_value::<Value>()?
            };
            parsed.value.insert(name, value);
        }
        Ok(parsed)
    }
}

impl<'de> Deserialize<'de> for ParsedMap {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(MapVisitor { root: true })
    }
}

struct Entries(ParsedMap);

impl<'de> Deserialize<'de> for Entries {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer
            .deserialize_map(MapVisitor { root: false })
            .map(Self)
    }
}

fn v13_range(text: &str, normalized: &str, mut range: Range<usize>) -> Range<usize> {
    // v13 reuses only complete documents. Include a separator
    // removed by document_ranges and restore original byte offsets.
    let prefix = &normalized[..range.start];
    let before = prefix.strip_suffix('\n').unwrap_or(prefix);
    if let Some(last) = before.lines().next_back()
        && last
            .strip_prefix("---")
            .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', '\t']))
    {
        range.start = before.len() - last.len();
    }
    if !std::ptr::eq(text, normalized) {
        let offset = |n: usize| {
            let mut pos = n + (text.len() - text.trim_start_matches('\u{feff}').len());
            for (cr, _) in text.match_indices("\r\n") {
                if cr >= pos {
                    break;
                }
                pos += 1;
            }
            pos
        };
        return offset(range.start)..offset(range.end);
    }
    range
}

impl Source {
    pub(crate) fn unresolved_project_edges(&self) -> &[crate::model::graph::CompactReference] {
        self.v13
            .get(&DocumentKind::Project)
            .map_or(&[], |h| &h.unresolved)
    }

    pub(crate) fn incompatible_catalog(
        &self,
        kind: DocumentKind,
        policy: crate::model::patch::RangePolicy,
    ) -> Option<&str> {
        if policy == crate::model::patch::RangePolicy::Native {
            return None;
        }
        self.v13.get(&kind)?.legacy_catalog.as_deref()
    }

    // A duplicate v9 snapshot invalidates only its own document. The v13
    // companion has no alternatives and can keep its layout and selections.
    pub(super) fn recovered_v13(
        text: &str,
        normalized: &str,
        range: Range<usize>,
        kind: DocumentKind,
        document: Arc<Value>,
        hints: super::v13::Hints,
    ) -> Self {
        let text = Arc::new(text[v13_range(text, normalized, range)].to_owned());
        let layout = Layout {
            text: text.clone(),
            range: 0..text.len(),
            ..Layout::default()
        };
        Self {
            text,
            documents: BTreeMap::from([(kind, document)]),
            layouts: BTreeMap::from([(kind, layout)]),
            v13: BTreeMap::from([(kind, hints)]),
        }
    }

    pub(crate) fn parse(
        text: String,
        patch_policy: crate::model::patch::RangePolicy,
        role: SourceRole,
    ) -> Result<Self, LockfileError> {
        let text = Arc::new(text);
        let normalized = match normalize_text(&text) {
            std::borrow::Cow::Borrowed(_) => Arc::clone(&text),
            std::borrow::Cow::Owned(s) => Arc::new(s),
        };
        let mut documents = BTreeMap::new();
        let mut layouts = BTreeMap::new();
        let mut v13 = BTreeMap::new();
        for range in document_ranges(&normalized) {
            let (mut value, mut layout) = if let Some((value, layout)) =
                super::fast::parse_document(&normalized, range.clone())
            {
                (value, layout)
            } else {
                let part = &normalized[range.clone()];
                let opts = document_options(part)?;
                let parsed: ParsedMap = serde_saphyr::from_str_with_options(part, opts)?;
                let explicit = has_document_prefix(part);
                let layout = if explicit {
                    // The prefix and the mapping are only safe to reuse as a complete document.
                    Layout {
                        text: Arc::clone(&normalized),
                        range,
                        ..Layout::default()
                    }
                } else {
                    layout(Arc::clone(&normalized), range, &parsed)
                };
                (parsed.value, layout)
            };
            let (kind, hints) = document_kind(&mut value, &documents, patch_policy, role)?;
            if value["lockfileVersion"] == "13.0" {
                layout = Layout {
                    text: Arc::clone(&text),
                    range: v13_range(&text, &normalized, layout.range),
                    ..Layout::default()
                };
                v13.insert(kind, hints);
            }
            crate::model::schema::check_document_declarations(kind, &value)?;
            layouts.insert(kind, layout);
            documents.insert(kind, Arc::new(Value::Object(value)));
        }
        if documents.is_empty() {
            return Err(LockfileError::InvalidDocument("empty lockfile".into()));
        }
        Ok(Self {
            text,
            documents,
            layouts,
            v13,
        })
    }
}

pub(super) fn standalone_block(raw: &str, indent: usize) -> bool {
    !raw.is_empty()
        && raw.bytes().take_while(|byte| *byte == b' ').count() == indent
        && !raw.trim_start().starts_with(FLOW_MAP_OPEN)
}

/// Key locations come from the YAML parser, including quoted and explicit keys.
/// Only block mappings with standalone keys can be copied as independent text.
fn layout(text: Arc<String>, range: Range<usize>, parsed: &ParsedMap) -> Layout {
    let mut offsets = Vec::new();
    offsets.push(range.start);
    for line in text[range.clone()].split_inclusive('\n') {
        if is_document_end(line) {
            break;
        }
        offsets.push(offsets.last().expect("initial offset exists") + line.len());
    }
    let standalone = |positions: &[usize], indent: usize| {
        positions.windows(2).all(|pair| pair[0] < pair[1])
            && positions.iter().all(|line| {
                *line > 0
                    && offsets.get(*line).is_some_and(|end| {
                        let raw = &text[offsets[line - 1]..*end];
                        standalone_block(raw, indent)
                    })
            })
    };
    if parsed.lines.is_empty() || !standalone(&parsed.lines, 0) {
        return Layout {
            text,
            range,
            ..Layout::default()
        };
    }
    let mut result = Layout {
        text: Arc::clone(&text),
        prefix: range.start..offsets[parsed.lines[0] - 1],
        suffix: offsets[offsets.len() - 1]..range.end,
        range: range.clone(),
        ..Layout::default()
    };
    for (index, (key, start)) in parsed.value.keys().zip(&parsed.lines).enumerate() {
        let end = parsed
            .lines
            .get(index + 1)
            .map_or(offsets.len() - 1, |line| line - 1);
        result
            .fields
            .insert(key.clone(), offsets[start - 1]..offsets[end]);
        if let Some(entries) = parsed.sections.get(key)
            && standalone(entries, 2)
        {
            let keys = parsed.value[key]
                .as_object()
                .expect("parsed section")
                .keys();
            let items = keys
                .zip(entries)
                .enumerate()
                .filter(|&(_, (_, &line))| line > *start)
                .map(|(index, (entry, &line))| {
                    let entry_end = entries.get(index + 1).map_or(end, |next| next - 1);
                    let block = offsets[line - 1]..offsets[entry_end];
                    let header = block.start + 2..offsets[line];
                    (entry.as_str(), block, header)
                });
            result.push_section_entries(key.clone(), items);
        }
    }
    result
}

fn ordered_importer(record: &Value) -> bool {
    schema::DEPENDENCY_GROUPS.into_iter().all(|group| {
        record
            .get(group)
            .and_then(Value::as_object)
            .is_none_or(|deps| {
                deps.keys()
                    .is_sorted_by(|a, b| yaml::root_order(a, b).is_le())
            })
    })
}

/// Use the installed order when it preserves the relative order of projects
/// from the baseline, including when a project was added or removed.
pub(crate) fn importer_order<'a>(
    sources: &'a [Arc<Source>],
    kind: DocumentKind,
    doc: &Value,
) -> Option<&'a Map<String, Value>> {
    let output = doc["importers"].as_object()?;
    let maps = || {
        sources
            .iter()
            .filter_map(|s| s.documents.get(&kind)?["importers"].as_object())
    };
    maps().rev().find(|order| {
        order.len() == output.len()
            && order.keys().all(|k| output.contains_key(k))
            && maps().all(|source| {
                source
                    .keys()
                    .filter(|k| order.contains_key(*k))
                    .eq(order.keys().filter(|k| source.contains_key(*k)))
            })
    })
}

impl Source {
    pub(crate) fn reusable_field(
        &self,
        kind: DocumentKind,
        key: &str,
        preserve_spelling: bool,
        keep_importer_order: bool,
    ) -> bool {
        if crate::model::schema::is_v13(&self.documents[&kind])
            || !SECTIONS.contains(&key) && key != "catalogs"
        {
            return true;
        }
        if !preserve_spelling
            && self.layouts.get(&kind).is_some_and(|layout| {
                layout
                    .rewritten_sections
                    .iter()
                    .any(|section| section == key)
            })
        {
            return false;
        }
        self.documents[&kind][key]
            .as_object()
            .is_none_or(|entries| {
                (key == "importers" && keep_importer_order
                    || entries
                        .keys()
                        .is_sorted_by(|a, b| yaml::code_unit_cmp(a, b).is_le()))
                    && match key {
                        "importers" => entries.values().all(ordered_importer),
                        "catalogs" => entries.values().all(|v| {
                            v.as_object().is_none_or(|m| {
                                m.keys()
                                    .is_sorted_by(|a, b| yaml::code_unit_cmp(a, b).is_le())
                            })
                        }),
                        _ => true,
                    }
            })
    }
}

/// Append one document and return the slice to verify. An explicit end
/// belongs to the previous document, outside this slice.
pub(crate) fn render<'out>(
    kind: DocumentKind,
    document: &Value,
    sources: &[Arc<Source>],
    bindings: &super::v13::Bindings,
    patch_policy: crate::model::patch::RangePolicy,
    preserve_baseline: bool,
    output: &'out mut String,
) -> Result<&'out str, LockfileError> {
    let start = output.len();
    #[cfg(feature = "bench-profile")]
    let _span = crate::profile::span("render_source_yaml");
    if let Some(layout) = sources.iter().find_map(|source| {
        let original = source.documents.get(&kind)?;
        let layout = source.layouts.get(&kind)?;
        let raw = &layout.text[layout.range.clone()];
        // Preserve explicit project roots when an independent environment edit
        // forces composition. Directive documents may need a preceding explicit end.
        ((kind == DocumentKind::Environment
            || schema::is_v13(document)
            || (raw.starts_with("---") && has_document_prefix(raw)))
            && source.incompatible_catalog(kind, patch_policy).is_none()
            && bindings.matches(kind, document, source)
            && original.as_ref() == document
            && schema::same_override_order(original, document))
        .then_some(layout)
    }) {
        let raw = &layout.text[layout.range.clone()];
        if needs_document_end(output, raw) {
            output.push_str("...\n");
        }
        let start = output.len();
        if (kind == DocumentKind::Environment || !output.is_empty()) && !has_document_prefix(raw) {
            output.push_str("---\n");
        }
        output.push_str(raw);
        if !output.ends_with('\n')
            && (kind == DocumentKind::Environment || !schema::is_v13(document))
        {
            output.push('\n');
        }
        return Ok(&output[start..]);
    }
    if crate::model::schema::is_v13(document) {
        if !output.is_empty() && !output.ends_with("\n\n") {
            output.push('\n');
        }
        if kind == DocumentKind::Environment || !output.is_empty() {
            output.push_str("---\n");
        }
        super::v13::render(document, kind, sources, bindings, patch_policy, output)?;
        return Ok(&output[start..]);
    }
    if kind == DocumentKind::Environment || !output.is_empty() {
        output.push_str("---\n");
    }
    // Normalized v13 fields may equal v9 values, but their wire spans use
    // different keys and shapes, even for a single package entry.
    let v9_sources = || {
        sources
            .iter()
            .enumerate()
            .filter(|(_, source)| !source.v13.contains_key(&kind))
    };
    let layout = v9_sources().find_map(|(_, source)| source.layouts.get(&kind));
    if let Some(layout) = layout {
        output.push_str(&layout.text[layout.prefix.clone()]);
    }
    let mut fields: Vec<_> = document
        .as_object()
        .expect("validated document is a mapping")
        .iter()
        .collect();
    fields.sort_unstable_by(|(a, _), (b, _)| yaml::root_order(a, b));
    let order = preserve_baseline
        .then(|| importer_order(sources, kind, document))
        .flatten();
    for (key, value) in fields {
        let original = v9_sources().find_map(|(i, source)| {
            let original = source.documents.get(&kind)?;
            if original.get(key)? != value
                || !source.reusable_field(kind, key, preserve_baseline && i == 0, order.is_some())
                || (key == "overrides" && !schema::same_override_order(original, document))
            {
                return None;
            }
            let layout = source.layouts.get(&kind)?;
            Some(&layout.text[layout.fields.get(key)?.clone()])
        });
        if let Some(original) = original {
            output.push_str(original.trim_end_matches('\n'));
            output.push_str("\n\n");
        } else if SECTIONS.contains(&key.as_str())
            && value.as_object().is_some_and(|map| !map.is_empty())
        {
            output.push_str(key);
            output.push_str(":\n\n");
            let map = value.as_object().expect("section is a mapping");
            let entries = if let Some(order) = order.filter(|_| key == "importers") {
                order.keys().map(|k| (k, &map[k])).collect()
            } else {
                let mut entries: Vec<_> = map.iter().collect();
                entries.sort_unstable_by(|(a, _), (b, _)| yaml::code_unit_cmp(a, b));
                entries
            };
            for (entry, value) in entries {
                let original = v9_sources().find_map(|(i, source)| {
                    let record = source.documents.get(&kind)?.get(key)?.get(entry)?;
                    if record != value || (key == "importers" && !ordered_importer(record)) {
                        return None;
                    }
                    let layout = source.layouts.get(&kind)?;
                    if preserve_baseline
                        && i == 0
                        && let Some(range) =
                            layout.original_spelling.get(key).and_then(|m| m.get(entry))
                    {
                        return Some(&layout.text[range.clone()]);
                    }
                    let entries = layout.entries.get(key)?;
                    let index = entries
                        .binary_search_by(|(name, _)| name.text(&layout.text).cmp(entry))
                        .ok()?;
                    Some(&layout.text[entries[index].1.clone()])
                });
                if let Some(original) = original {
                    output.push_str(original.trim_end_matches('\n'));
                    output.push_str("\n\n");
                } else {
                    yaml::write_entry(output, Some(key), entry, value);
                    output.push_str("\n\n");
                }
            }
        } else {
            yaml::write_entry(output, None, key, value);
            output.push_str("\n\n");
        }
    }
    output.truncate(output.trim_end_matches('\n').len());
    output.push('\n');
    if let Some(layout) = layout {
        output.push_str(&layout.text[layout.suffix.clone()]);
        if !output.ends_with('\n') {
            output.push('\n');
        }
    }
    Ok(&output[start..])
}
