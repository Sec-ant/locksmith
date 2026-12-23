//! Edit only changed mappings in a parsed lock, retaining the original text of siblings.
use std::{collections::BTreeMap, fmt, ops::Range};

use serde::{
    Deserialize, Deserializer,
    de::{IgnoredAny, MapAccess, Visitor},
};
use serde_json::Map;
use serde_saphyr::{
    Spanned,
    granit_parser::{self, Scanner, StrInput, TokenType},
};

use super::document::{
    FLOW_MAP_OPEN, SECTIONS, document_kind, document_options, document_ranges, is_document_end,
    normalize_lone_cr, options,
};
use super::format as yaml;
use super::source::standalone_block;
use crate::{DocumentKind, LockfileError, Value};

struct Locations(Vec<Spanned<String>>);

impl<'de> Deserialize<'de> for Locations {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Keys;
        impl<'de> Visitor<'de> for Keys {
            type Value = Locations;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a block mapping")
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Locations, M::Error> {
                let mut keys = Vec::with_capacity(map.size_hint().unwrap_or(0));
                while let Some(key) = map.next_key::<Spanned<String>>()? {
                    keys.push(key);
                    map.next_value::<IgnoredAny>()?;
                }
                Ok(Locations(keys))
            }
        }
        deserializer.deserialize_map(Keys)
    }
}

// Keep the explicit end and trailing comments outside any changed or removed entry.
fn mapping_end(text: &str) -> usize {
    let text = normalize_lone_cr(text);
    text.match_indices("\n...")
        .map(|(offset, _)| offset + 1)
        .find(|&offset| text[offset..].lines().next().is_some_and(is_document_end))
        .unwrap_or(text.len())
}

fn blocks(text: &str, level: usize) -> Option<Vec<(String, Range<usize>)>> {
    if let Some(ranges) = super::fast::block_ranges(text, level) {
        return Some(ranges);
    }
    let mut opts = options(text.len());
    opts.duplicate_keys = serde_saphyr::DuplicateKeyPolicy::PassThrough;
    let Locations(keys) = serde_saphyr::from_str_with_options(text, opts).ok()?;
    let normalized = normalize_lone_cr(text);
    let offsets: Vec<_> = std::iter::once(0)
        .chain(normalized.match_indices('\n').map(|(offset, _)| offset + 1))
        .collect();
    let mut result = Vec::with_capacity(keys.len());
    let mut end = text.len();
    for key in keys.into_iter().rev() {
        let line = usize::try_from(key.referenced.line()).ok()?;
        let start = *offsets.get(line.checked_sub(1)?)?;
        let raw = text.get(start..end)?;
        if !standalone_block(raw, level * 2) {
            return None;
        }
        result.push((key.value, start..end));
        end = start;
    }
    result.reverse();
    Some(result)
}

fn header_end(text: &str) -> Option<usize> {
    let line_break = text.find(['\r', '\n'])?;
    let end = line_break
        + if text[line_break..].starts_with("\r\n") {
            2
        } else {
            1
        };
    let header = text[..end]
        .split_once(" #")
        .map_or(&text[..end], |(key, _)| key);
    header.trim_end().ends_with(':').then_some(end)
}

// Only independent block entries may be removed. The strict parser checks both
// copies separately, including nested keys, then checks the whole edited file.
pub(crate) fn strip_duplicates(
    text: &str,
    reference: Option<&Value>,
) -> Result<Option<String>, LockfileError> {
    let bom = text.len() - text.trim_start_matches('\u{feff}').len();
    let mut removals = Vec::new();
    let documents = document_ranges(&text[bom..]);
    for doc in &documents {
        let start = bom + doc.start;
        let raw = &text[start..bom + doc.end];
        let raw = &raw[..mapping_end(raw)];
        let Some(fields) = blocks(raw, 0) else {
            continue;
        };
        let mut opts = document_options(raw)?;
        let strict_booleans = opts.strict_booleans;
        let kind = reference.and_then(|_| {
            opts.duplicate_keys = serde_saphyr::DuplicateKeyPolicy::PassThrough;
            let mut value = serde_saphyr::from_str_with_options::<Value>(raw, opts).ok()?;
            document_kind(
                value.as_object_mut()?,
                &BTreeMap::new(),
                Default::default(),
                super::source::SourceRole::Current,
            )
            .ok()
            .map(|(kind, _)| kind)
        });
        let reference = reference.filter(|_| kind == Some(DocumentKind::Project));
        for (section, field) in fields {
            duplicate_entries(
                raw,
                &section,
                field,
                start,
                strict_booleans,
                reference,
                &mut removals,
            )?;
        }
    }
    if removals.is_empty() {
        return Ok(None);
    }
    removals.sort_unstable_by_key(|range| range.start);
    let mut output = String::with_capacity(text.len());
    let mut cursor = 0;
    for range in removals {
        output.push_str(&text[cursor..range.start]);
        cursor = range.end;
    }
    output.push_str(&text[cursor..]);
    Ok(Some(output))
}

fn duplicate_entries(
    raw: &str,
    section: &str,
    field: Range<usize>,
    document_start: usize,
    strict_booleans: bool,
    reference: Option<&Value>,
    removals: &mut Vec<Range<usize>>,
) -> Result<(), LockfileError> {
    if !matches!(section, "packages" | "snapshots") {
        return Ok(());
    }
    let field_text = &raw[field.clone()];
    let Some(header) = header_end(field_text) else {
        return Ok(());
    };
    let body = &field_text[header..];
    let Some(mut entries) = blocks(body, 1) else {
        return Ok(());
    };
    let reference = reference.filter(|_| section == "snapshots");
    entries.sort_by(|(a, _), (b, _)| a.cmp(b));
    for copies in entries
        .chunk_by(|(a, _), (b, _)| a == b)
        .filter(|c| c.len() > 1)
    {
        let key = &copies[0].0;
        let values = copies
            .iter()
            .map(|(_, range)| {
                let raw = &body[range.clone()];
                let mut opts = options(raw.len());
                opts.strict_booleans = strict_booleans;
                serde_saphyr::from_str_with_options::<Value>(raw, opts)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let keep = if values[1..].iter().all(|value| value == &values[0]) {
            0
        } else {
            reference
                .and_then(|doc| doc["snapshots"].get(key))
                .and_then(|witness| {
                    values
                        .iter()
                        .position(|value| value.get(key) == Some(witness))
                })
                .ok_or_else(|| LockfileError::ResolutionRequired {
                    path: vec![section.into(), key.clone()],
                    message: "duplicate records have different contents".into(),
                    request: None,
                })?
        };
        let offset = document_start + field.start + header;
        removals.extend(copies.iter().enumerate().filter_map(|(i, (_, range))| {
            (i != keep).then_some(offset + range.start..offset + range.end)
        }));
    }
    Ok(())
}

pub(crate) fn rewrite_project_text(
    text: &str,
    before: &Value,
    after: &Value,
) -> Result<String, LockfileError> {
    let bom = text.len() - text.trim_start_matches('\u{feff}').len();
    // A project is last when a separate package-manager environment is present.
    let range = document_ranges(&text[bom..]).pop().ok_or_else(|| {
        LockfileError::InvalidDocument(
            "cannot isolate the changed project mapping in the original YAML".into(),
        )
    })?;
    let start = bom + range.start;
    let end = start + mapping_end(&text[start..bom + range.end]);
    let raw = &text[start..end];
    let mut output = String::with_capacity(text.len());
    output.push_str(&text[..start]);
    let eol = if raw.contains("\r\n") {
        "\r\n"
    } else if raw.contains('\r') {
        "\r"
    } else {
        "\n"
    };
    if !edit_map(&mut output, raw, before, after, &mut Vec::new(), eol) {
        return Err(LockfileError::InvalidDocument(
            "cannot isolate the changed project mapping in the original YAML".into(),
        ));
    }
    output.push_str(&text[end..]);
    Ok(output)
}

fn edit_map<'a>(
    out: &mut String,
    raw: &str,
    before: &Value,
    after: &'a Value,
    path: &mut Vec<&'a str>,
    eol: &str,
) -> bool {
    let (Some(old), Some(new)) = (before.as_object(), after.as_object()) else {
        return false;
    };
    let first = raw.trim_start();
    if first.starts_with(FLOW_MAP_OPEN)
        || (path.is_empty() && first.starts_with(['%', '-', '#', '&', '!']) && has_flow_root(raw))
    {
        return edit_flow(out, raw, old, new).is_some();
    }
    let Some(entries) = blocks(raw, path.len()) else {
        return false;
    };
    if entries.is_empty()
        || entries.len() != old.len()
        || entries.iter().any(|(key, _)| !old.contains_key(key))
    {
        return false;
    }
    out.push_str(&raw[..entries[0].1.start]);
    let mut additions: Vec<_> = new.keys().filter(|k| !old.contains_key(*k)).collect();
    let order = |a: &str, b: &str| {
        if path.is_empty() {
            yaml::root_order(a, b)
        } else {
            yaml::code_unit_cmp(a, b)
        }
    };
    additions.sort_by(|a, b| order(a, b));
    let mut additions = additions.into_iter().peekable();
    let top = path.is_empty();
    let spaced = top || (path.len() == 1 && SECTIONS.contains(&path[0]));
    for (key, range) in entries {
        while let Some(k) = additions.next_if(|k| {
            if top {
                yaml::root_order(k, &key).is_lt()
            } else {
                yaml::code_unit_cmp(k, &key).is_lt()
            }
        }) {
            insert(out, path, k, &new[k], eol, spaced);
        }
        let Some((name, value)) = new.get_key_value(&key) else {
            continue;
        };
        edit_entry(out, &raw[range], name, &old[&key], value, path, eol);
    }
    for k in additions {
        if !out.ends_with(eol) {
            out.push_str(eol);
        }
        if spaced && !out.ends_with(&format!("{eol}{eol}")) {
            out.push_str(eol);
        }
        insert(out, path, k, &new[k], eol, false);
    }
    true
}

fn edit_entry<'a>(
    out: &mut String,
    source: &str,
    name: &'a str,
    before: &Value,
    value: &'a Value,
    path: &mut Vec<&'a str>,
    eol: &str,
) {
    if *before == *value {
        out.push_str(source);
        return;
    }
    let header = header_end(source);
    if let Some(header) = header
        && value.as_object().is_some_and(|map| !map.is_empty())
    {
        let offset = out.len();
        out.push_str(&source[..header]);
        path.push(name);
        let edited = edit_map(out, &source[header..], before, value, path, eol);
        path.pop();
        if edited {
            return;
        }
        out.truncate(offset);
    }
    if let Some(start) = source[..header.unwrap_or(source.len())].find(FLOW_MAP_OPEN)
        && let (Some(old), Some(new)) = (before.as_object(), value.as_object())
    {
        let saved = out.len();
        out.push_str(&source[..start]);
        if edit_flow(out, &source[start..], old, new).is_some() {
            return;
        }
        out.truncate(saved);
    }
    if value.is_string()
        && before.is_string()
        && let Ok(map) = serde_saphyr::from_str::<BTreeMap<String, Spanned<String>>>(source)
        && let Some(range) = map.get(name).and_then(span_range)
        && let Some(token) = source.get(range.clone())
        && serde_saphyr::from_str::<String>(token).is_ok_and(|v| *before == v)
    {
        out.push_str(&source[..range.start]);
        out.push_str(&yaml::scalar(value.as_str().expect("string pin")));
        out.push_str(&source[range.end..]);
        return;
    }
    let end = source.trim_end_matches(['\r', '\n']).len();
    write(out, path, name, value, eol);
    out.push_str(&source[end..]);
}

fn has_flow_root(raw: &str) -> bool {
    let opts = granit_parser::options! { emit_comments: false };
    for token in Scanner::with_options(StrInput::new(raw), opts) {
        match token.map(|token| token.into_parts().1) {
            Ok(
                TokenType::StreamStart
                | TokenType::VersionDirective(..)
                | TokenType::TagDirective(..)
                | TokenType::DocumentStart
                | TokenType::Anchor(_)
                | TokenType::Tag(..),
            ) => {}
            Ok(TokenType::FlowMappingStart) => return true,
            _ => return false,
        }
    }
    false
}

struct FlowEntry {
    start: usize,
    value: Range<usize>,
}

// Key tokens include tags and anchors. The value's tokens exclude the comma and
// surrounding comments so an edit can copy that text directly from the source.
fn flow_entry_ranges(raw: &str, original: &Map<String, Value>) -> Option<(Vec<FlowEntry>, usize)> {
    let mut names = original.keys();
    let mut entries = Vec::with_capacity(original.len());
    let mut key = None;
    let mut pending: Option<FlowEntry> = None;
    let mut depth = 0;
    let mut close = None;
    let options = granit_parser::options! { emit_comments: false };
    for token in Scanner::with_options(StrInput::new(raw), options) {
        let (span, token) = token.ok()?.into_parts();
        if depth == 1 && matches!(token, TokenType::FlowEntry | TokenType::FlowMappingEnd) {
            entries.extend(pending.take());
        } else if let Some(entry) = &mut pending {
            let range = span.byte_range()?;
            if entry.value.is_empty() {
                entry.value.start = range.start;
            }
            entry.value.end = range.end;
        }
        match token {
            TokenType::DocumentEnd | TokenType::StreamEnd => {}
            _ if close.is_some() => return None,
            TokenType::FlowMappingStart | TokenType::FlowSequenceStart => depth += 1,
            TokenType::FlowMappingEnd if depth == 1 => close = Some(span.start.byte_offset()?),
            TokenType::FlowMappingEnd | TokenType::FlowSequenceEnd => depth -= 1,
            TokenType::Key if depth == 1 => {
                key = Some((names.next()?.as_str(), span.start.byte_offset()?))
            }
            // A YAML merge key can expand to names absent from the source mapping.
            TokenType::Scalar(_, text)
                if depth == 1 && key.is_some_and(|(name, _)| name != text) =>
            {
                return None;
            }
            TokenType::Value if depth == 1 => {
                // An implicit null has no token. Insert immediately after the colon
                // so any following whitespace and comments stay together.
                let start = span.start.byte_offset()? + 1;
                pending = Some(FlowEntry {
                    start: key.take()?.1,
                    value: start..start,
                });
            }
            _ => {}
        }
    }
    (entries.len() == original.len()).then_some((entries, close?))
}

fn edit_flow(
    out: &mut String,
    raw: &str,
    old: &Map<String, Value>,
    new: &Map<String, Value>,
) -> Option<()> {
    let (entries, close) = flow_entry_ranges(raw, old)?;
    let mut result = String::new();
    let first = entries.first().map_or(close, |entry| entry.start);
    result.push_str(raw.get(..first)?);
    let mut written = false;
    let mut separator = ", ";
    let mut trailing = "";
    // The original map retains the source order of its decoded keys.
    for (i, ((name, previous), entry)) in old.iter().zip(&entries).enumerate() {
        let end = entries.get(i + 1).map_or(close, |entry| entry.start);
        let token = raw.get(entry.value.clone())?;
        if let Some(next) = new.get(name) {
            if written {
                result.push_str(separator);
            }
            result.push_str(raw.get(entry.start..entry.value.start)?);
            if previous == next {
                result.push_str(token);
            } else if let (Some(old), Some(new)) = (previous.as_object(), next.as_object()) {
                edit_flow(&mut result, token, old, new)?;
            } else {
                if token.is_empty() {
                    result.push(' ');
                }
                result.push_str(&serde_json::to_string(next).ok()?);
            }
            written = true;
        }
        let suffix = raw.get(entry.value.end..end)?;
        if i + 1 == entries.len() {
            trailing = suffix;
        } else {
            separator = suffix;
        }
    }
    for (key, value) in new.iter().filter(|(k, _)| !old.contains_key(*k)) {
        if written {
            result.push_str(", ");
        }
        result.push_str(&serde_json::to_string(key).ok()?);
        result.push_str(": ");
        result.push_str(&serde_json::to_string(value).ok()?);
        written = true;
    }
    result.push_str(if written {
        trailing
    } else {
        trailing.trim_start_matches(',')
    });
    result.push_str(raw.get(close..)?);
    out.push_str(&result);
    Some(())
}

fn span_range<T>(value: &Spanned<T>) -> Option<Range<usize>> {
    let span = value.referenced.span();
    let start = usize::try_from(span.byte_offset()?).ok()?;
    let len = usize::try_from(span.byte_len()?).ok()?;
    Some(start..start.checked_add(len)?)
}

fn insert(out: &mut String, path: &[&str], name: &str, value: &Value, eol: &str, spaced: bool) {
    write(out, path, name, value, eol);
    out.push_str(eol);
    if spaced {
        out.push_str(eol);
    }
}

fn write(out: &mut String, path: &[&str], name: &str, value: &Value, eol: &str) {
    let mut entry = String::new();
    if path.len() <= 1 {
        yaml::write_entry(&mut entry, path.first().copied(), name, value);
    } else {
        entry.push_str(&"  ".repeat(path.len()));
        yaml::render_entry_into(&mut entry, name, value, path.len());
    }
    if eol == "\n" {
        out.push_str(&entry);
    } else {
        out.push_str(&entry.replace('\n', eol));
    }
}
