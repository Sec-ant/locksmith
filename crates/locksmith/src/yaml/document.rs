//! Identify pnpm YAML documents and configure their decoding.
use std::{collections::BTreeMap, ops::Range, sync::Arc};

use serde_json::Map;

use super::source::SourceRole;
use crate::{DocumentKind, LockfileError, Value, model::patch::RangePolicy};

pub(crate) const SECTIONS: [&str; 3] = ["importers", "packages", "snapshots"];

fn blank_or_comment(line: &str) -> bool {
    let content = line.trim_start_matches([' ', '\t', '\r', '\n']);
    content.is_empty() || content.starts_with('#')
}

fn directive_preamble(text: &str) -> Option<usize> {
    let mut offset = text.len();
    let mut first = None;
    for line in text.split_inclusive('\n').rev() {
        offset -= line.len();
        let directive = line.strip_prefix('\u{feff}').unwrap_or(line);
        let content_start = offset + line.len() - directive.len();
        if directive.starts_with('%') {
            first = Some(content_start);
        } else if blank_or_comment(directive) {
            if first.is_some() {
                first = Some(content_start);
            }
        } else {
            // A following directives document needs an explicit end to the preceding document.
            if !is_document_end(line) {
                return None;
            }
            break;
        }
        if directive.len() < line.len() {
            // The BOM starts this document. Earlier comments belong to the preceding
            // document, which still needs an explicit end before the directives.
            let previous = text[..offset].lines().rfind(|line| !blank_or_comment(line));
            return first.filter(|_| previous.is_none_or(is_document_end));
        }
    }
    first
}

pub(super) fn is_document_end(line: &str) -> bool {
    line.strip_prefix("...").is_some_and(|rest| {
        let suffix = rest.trim_end_matches([' ', '\t', '\r', '\n']);
        suffix.is_empty()
            || (suffix.starts_with([' ', '\t'])
                && suffix.trim_start_matches([' ', '\t']).starts_with('#'))
    })
}

pub(super) fn has_document_prefix(part: &str) -> bool {
    part.strip_prefix("---")
        .is_some_and(|rest| rest.starts_with([' ', '\t', '\r', '\n']))
        || begins_with_directives(part)
}

pub(super) fn needs_document_end(previous: &str, next: &str) -> bool {
    !previous.is_empty()
        && begins_with_directives(next)
        && !previous
            .split(['\r', '\n'])
            .rfind(|line| !blank_or_comment(line))
            .is_some_and(is_document_end)
}

fn begins_with_directives(part: &str) -> bool {
    part.split(['\r', '\n'])
        .find(|line| !blank_or_comment(line))
        .is_some_and(|line| line.starts_with('%'))
}

pub(crate) fn document_ranges(text: &str) -> Vec<Range<usize>> {
    let normalized = normalize_lone_cr(text);
    let text = normalized.as_ref();
    let mut parts = Vec::new();
    let mut start = 0;
    let markers = text
        .starts_with("---")
        .then_some(0)
        .into_iter()
        .chain(text.match_indices("\n---").map(|(offset, _)| offset + 1));
    for offset in markers {
        let end = text[offset..]
            .find('\n')
            .map_or(text.len(), |newline| offset + newline + 1);
        let suffix = text[offset + 3..end].trim_end_matches(['\r', '\n']);
        let indicator = suffix.trim_start_matches([' ', '\t']);
        if (suffix.is_empty() || suffix.starts_with([' ', '\t']))
            && let Some(directives) = directive_preamble(&text[start..offset])
        {
            let preamble = start + directives;
            let preceding = text[start..preamble].trim_end_matches('\u{feff}');
            parts.push(start..start + preceding.len());
            start = preamble;
            continue;
        }
        if indicator.is_empty() || (suffix.starts_with([' ', '\t']) && indicator.starts_with('#')) {
            parts.push(start..offset);
            start = end;
        } else if suffix.starts_with([' ', '\t'])
            && indicator.starts_with([FLOW_MAP_OPEN, '&', '!'])
        {
            // A flow mapping or node properties can follow the marker. Keep the marker
            // with properties so the parser enforces placement of the mapping itself.
            parts.push(start..offset);
            start = if indicator.starts_with(FLOW_MAP_OPEN) {
                offset + 3 + suffix.len() - indicator.len()
            } else {
                offset
            };
        }
    }
    parts.push(start..text.len());
    parts.retain(|range| !text[range.clone()].lines().all(blank_or_comment));
    parts
}

pub(super) fn document_kind(
    value: &mut Map<String, Value>,
    documents: &BTreeMap<DocumentKind, Arc<Value>>,
    mut patch_policy: RangePolicy,
    role: SourceRole,
) -> Result<(DocumentKind, super::v13::Hints), LockfileError> {
    let version = value
        .get("lockfileVersion")
        .ok_or_else(|| LockfileError::InvalidDocument("missing lockfileVersion".into()))?;
    let pins = if version.as_str() == Some("13.0") || version.as_f64() == Some(13.0) {
        value.insert("lockfileVersion".into(), Value::String("13.0".into()));
        let mut catalog_policy = patch_policy;
        if (patch_policy == RangePolicy::Unspecified || role == SourceRole::Baseline)
            && value.get("settings").is_some_and(|v| {
                v.get("patchedDependencies").is_some() || v.get("catalogs").is_some()
            })
            && let Some(env) = documents.get(&DocumentKind::Environment)
        {
            let recorded =
                RangePolicy::for_version(crate::model::config::bootstrap_version(env).as_ref());
            if patch_policy == RangePolicy::Unspecified {
                patch_policy = recorded;
                catalog_policy = recorded;
            } else if recorded == RangePolicy::Native {
                // The old writer may have omitted a version only for workspace links.
                catalog_policy = recorded;
            }
        }
        super::v13::decode(
            value,
            patch_policy,
            catalog_policy,
            role == SourceRole::Repair,
        )?
    } else if version.as_str() == Some("9.0") || version.as_f64() == Some(9.0) {
        // Compare one semantic value while keeping the spelling in the source layout.
        value.insert("lockfileVersion".into(), Value::String("9.0".into()));
        Default::default()
    } else {
        return Err(LockfileError::UnsupportedVersion {
            version: version.clone(),
        });
    };
    let root_importer = value.get("importers").and_then(|v| v.get("."));
    let environment = root_importer.is_some_and(|root| {
        root.get("configDependencies").is_some() || root.get("packageManagerDependencies").is_some()
    });
    let kind = if environment {
        DocumentKind::Environment
    } else {
        DocumentKind::Project
    };
    if documents.contains_key(&kind) {
        return Err(LockfileError::InvalidDocument(format!(
            "multiple {kind:?} documents"
        )));
    }
    if kind == DocumentKind::Environment && documents.contains_key(&DocumentKind::Project) {
        return Err(LockfileError::InvalidDocument(
            "environment document must precede project document".into(),
        ));
    }
    Ok((kind, pins))
}

// Large workspaces exceed the default 250k-node budget. Scale raw input budgets
// with the file while retaining depth and alias-expansion limits.
pub(super) fn options(bytes: usize) -> serde_saphyr::Options {
    let mut budget = serde_saphyr::Budget::default();
    budget.max_nodes = budget.max_nodes.max(bytes);
    budget.max_events = budget.max_events.max(bytes.saturating_mul(2));
    budget.max_total_scalar_bytes = budget.max_total_scalar_bytes.max(bytes);
    serde_saphyr::options! { budget: Some(budget), strict_booleans: true }
}

pub(super) fn normalize_text(text: &str) -> std::borrow::Cow<'_, str> {
    if text.contains('\r') || text.starts_with('\u{feff}') {
        let mut rest = text.trim_start_matches('\u{feff}');
        let mut normalized = String::with_capacity(rest.len());
        while let Some((line, after)) = rest.split_once('\r') {
            normalized.push_str(line);
            normalized.push('\n');
            rest = after.strip_prefix('\n').unwrap_or(after);
        }
        normalized.push_str(rest);
        std::borrow::Cow::Owned(normalized)
    } else {
        std::borrow::Cow::Borrowed(text)
    }
}

// Range scanners operate on the original bytes. Keep CRLF unchanged and
// substitute a one-byte LF for each lone CR so their offsets stay valid.
pub(super) fn normalize_lone_cr(text: &str) -> std::borrow::Cow<'_, str> {
    let mut lone = text
        .match_indices('\r')
        .map(|(offset, _)| offset)
        .filter(|&offset| text.as_bytes().get(offset + 1) != Some(&b'\n'));
    let Some(first) = lone.next() else {
        return std::borrow::Cow::Borrowed(text);
    };
    let mut normalized = String::with_capacity(text.len());
    let mut start = 0;
    for offset in std::iter::once(first).chain(lone) {
        normalized.push_str(&text[start..offset]);
        normalized.push('\n');
        start = offset + 1;
    }
    normalized.push_str(&text[start..]);
    std::borrow::Cow::Owned(normalized)
}

pub(super) const FLOW_MAP_OPEN: char = '{';

pub(super) fn document_options(part: &str) -> Result<serde_saphyr::Options, LockfileError> {
    let mut opts = options(part.len());
    let part = normalize_lone_cr(part.trim_start_matches('\u{feff}'));
    let directives = begins_with_directives(&part);
    // Edited submappings are parsed independently, so tag handles cannot
    // refer to declarations outside the edited range.
    if directives {
        for (name, version) in part
            .lines()
            .take_while(|line| !line.starts_with("---"))
            .filter_map(|line| {
                let mut words = line.strip_prefix('%')?.split_ascii_whitespace();
                Some((words.next()?, words.next()))
            })
        {
            if name != "YAML" {
                return Err(LockfileError::InvalidDocument(format!(
                    "unsupported YAML directive %{name}"
                )));
            }
            if version
                .and_then(|version| version.split_once('.'))
                .is_some_and(|(major, minor)| {
                    major.parse::<u32>() == Ok(1) && minor.parse::<u32>() == Ok(1)
                })
            {
                opts.strict_booleans = false;
            }
        }
    }
    opts.reject_unsupported_tags = directives;
    Ok(opts)
}
