//! Fast-path single-pass YAML parser, streaming verifier, and block scanner for
//! ordinary pnpm lockfiles. Any syntax outside the fast subset bails out with
//! `None` so callers fall back to `serde_saphyr`.
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashSet},
    ops::Range,
    sync::Arc,
};

use serde_json::{Map, Number, Value};

use super::{
    document::{SECTIONS, has_document_prefix, is_document_end},
    format::resolves_implicitly,
    source::Layout,
    verify::{ExpectedKind, OverrideOrder},
};
use crate::LockfileError;

const MAX_FAST_DEPTH: usize = 64;

/// Parse a standard block-root pnpm YAML document and its source `Layout` in one pass.
pub(super) fn parse_document(
    text: &Arc<String>,
    range: Range<usize>,
) -> Option<(Map<String, Value>, Layout)> {
    let part = &text[range.clone()];
    if part.is_empty() || has_document_prefix(part) {
        return None;
    }
    let mut parser = Parser::new(part, false);
    let first = parser.peek()?;
    if first.indent != 0
        || first.rest.starts_with(['{', '['])
        || is_block_sequence_item(first.rest)
        || parser.failed
    {
        return None;
    }
    let base = range.start;
    let mut root = Map::new();
    let mut layout = Layout {
        text: Arc::clone(text),
        range: range.clone(),
        prefix: base..base + first.start,
        ..Layout::default()
    };
    let mut field_spans = Vec::new();
    let mut section_entries = Vec::new();
    while let Some(line) = parser.peek() {
        if line.indent != 0 {
            return None;
        }
        let (key, after_colon) = split_block_key(line.rest)?;
        let key_owned = key.into_owned();
        if root.contains_key(&key_owned) {
            return None;
        }
        parser.advance(line.next);
        let val = if SECTIONS.contains(&key_owned.as_str()) {
            let trimmed = strip_comment(after_colon)?;
            if trimmed.is_empty() {
                let next = parser.peek()?;
                if next.indent != 2 || next.rest.starts_with(['-', '{', '[']) {
                    return None;
                }
                let mut entries = Vec::new();
                let map = parser.block_map(Build, 2, 2, Some(&mut entries)).ok()?;
                section_entries.push((key_owned.clone(), entries));
                map
            } else {
                let val = parser.block_value(Build, 0, after_colon, 1).ok()?;
                if val.as_object()?.is_empty() {
                    section_entries.push((key_owned.clone(), Vec::new()));
                }
                val
            }
        } else {
            parser.block_value(Build, 0, after_colon, 1).ok()?
        };
        root.insert(key_owned.clone(), val);
        field_spans.push((key_owned, line.start));
    }
    if root.is_empty() || parser.failed {
        return None;
    }
    let doc_end = parser.doc_end;
    layout.suffix = base + doc_end..range.end;
    let mut field_end = BTreeMap::new();
    for i in 0..field_spans.len() {
        let (ref key, start) = field_spans[i];
        let end = field_spans.get(i + 1).map_or(doc_end, |n| n.1);
        field_end.insert(key.as_str(), end);
        layout.fields.insert(key.clone(), base + start..base + end);
    }
    for (sec_key, entries) in section_entries {
        let sec_end = field_end[sec_key.as_str()];
        let items = (0..entries.len()).map(|i| {
            let (ref key, start, hdr_end) = entries[i];
            let end = entries.get(i + 1).map_or(sec_end, |n| n.1);
            (
                key.clone(),
                base + start..base + end,
                base + start + 2..base + hdr_end,
            )
        });
        layout.push_section_entries(sec_key, items);
    }
    Some((root, layout))
}

/// Fast-path block range scanner for `yaml::edit::blocks` (allows duplicate keys).
pub(super) fn block_ranges(text: &str, level: usize) -> Option<Vec<(String, Range<usize>)>> {
    if text.is_empty() || has_document_prefix(text) {
        return None;
    }
    let indent = level * 2;
    let mut parser = Parser::new(text, true);
    let mut starts = Vec::new();
    while let Some(line) = parser.peek() {
        if line.indent != indent
            || line
                .rest
                .starts_with(['{', '[', '-', '?', '|', '>', '&', '*', '!', '%'])
        {
            return None;
        }
        let (key, after_colon) = split_block_key(line.rest)?;
        validate_block_inline(strip_comment(after_colon)?)?;
        starts.push((key.into_owned(), line.start));
        parser.advance(line.next);
        while let Some(body) = parser.peek() {
            if body.indent <= indent {
                break;
            }
            if body.rest.starts_with(['?', '&', '*', '!', '|', '>']) || body.rest == "-" {
                return None;
            }
            let val = if let Some(rest) = body.rest.strip_prefix("- ") {
                let item = strip_comment(rest.trim_start_matches(' '))?;
                (!item.is_empty()).then_some(item)?
            } else {
                strip_comment(split_block_key(body.rest)?.1)?
            };
            validate_block_inline(val)?;
            parser.advance(body.next);
        }
    }
    if parser.failed || parser.saw_doc_end {
        return None;
    }
    Some(
        (0..starts.len())
            .map(|i| {
                let end = starts.get(i + 1).map_or(text.len(), |n| n.1);
                (starts[i].0.clone(), starts[i].1..end)
            })
            .collect(),
    )
}

fn validate_block_inline(val: &str) -> Option<()> {
    if val.starts_with(['|', '>', '&', '*', '!']) {
        return None;
    }
    if val.starts_with(['{', '[']) {
        let mut cursor = Flow::new(val);
        cursor.value(Skip, false, 0).ok()?;
        rest_is_blank_or_comment(cursor.rest()).then_some(())
    } else if val.starts_with(['\'', '"']) {
        rest_is_blank_or_comment(parse_quoted(val)?.1).then_some(())
    } else {
        Some(())
    }
}

/// Zero-allocation streaming fast-path verifier for `yaml::verify::verify`.
pub(super) fn verify(text: &str, expected: &Value) -> Option<Result<(), LockfileError>> {
    if text.contains('\r')
        || text.starts_with('\u{feff}')
        || has_document_prefix(text)
        || !expected.is_object()
    {
        return None;
    }
    let mut parser = Parser::new(text, false);
    let first = parser.peek()?;
    if first.indent != 0 || parser.failed {
        return None;
    }
    let sink = Verify {
        expected,
        kind: ExpectedKind::Root,
    };
    let result = if first.rest.starts_with('{') {
        let mut cursor = Flow::new(first.rest);
        cursor.map(sink, 0).and_then(|()| {
            parser.advance(first.next);
            if rest_is_blank_or_comment(cursor.rest()) && parser.peek().is_none() && !parser.failed
            {
                Ok(())
            } else {
                Err(Stop::Bail)
            }
        })
    } else if first.rest.starts_with('[') || is_block_sequence_item(first.rest) {
        Err(Stop::Mismatch)
    } else {
        parser.block_map(sink, 0, 0, None).and_then(|()| {
            if parser.peek().is_none() && !parser.failed {
                Ok(())
            } else {
                Err(Stop::Bail)
            }
        })
    };
    match result {
        Ok(()) => Some(Ok(())),
        Err(Stop::Mismatch) => Some(Err(LockfileError::OutputMismatch)),
        Err(Stop::Bail) => None,
    }
}

// ---------------------------------------------------------------------------
// Zero-cost Sink abstraction (Build / Verify / Skip)
// ---------------------------------------------------------------------------

enum Stop {
    Bail,
    Mismatch,
}

enum Scalar<'a> {
    Null,
    Bool(bool),
    Int(i64),
    Uint(u64),
    Float(f64),
    Str(Cow<'a, str>),
}

trait Sink: Sized {
    type Out;
    type Map;
    type Seq;
    fn scalar(self, s: Scalar<'_>) -> Result<Self::Out, Stop>;
    fn begin_map(self) -> Result<Self::Map, Stop>;
    fn map_entry(state: &mut Self::Map, key: &str) -> Result<Self, Stop>;
    fn insert_entry(state: &mut Self::Map, key: Cow<'_, str>, val: Self::Out) -> Result<(), Stop>;
    fn finish_map(state: Self::Map) -> Result<Self::Out, Stop>;
    fn begin_seq(self) -> Result<Self::Seq, Stop>;
    fn seq_item(state: &mut Self::Seq) -> Result<Self, Stop>;
    fn push_item(state: &mut Self::Seq, val: Self::Out);
    fn finish_seq(state: Self::Seq) -> Result<Self::Out, Stop>;
}

struct Build;
impl Sink for Build {
    type Out = Value;
    type Map = Map<String, Value>;
    type Seq = Vec<Value>;
    fn scalar(self, s: Scalar<'_>) -> Result<Value, Stop> {
        Ok(match s {
            Scalar::Null => Value::Null,
            Scalar::Bool(b) => Value::Bool(b),
            Scalar::Int(n) => Value::Number(n.into()),
            Scalar::Uint(n) => Value::Number(n.into()),
            Scalar::Float(f) => Value::Number(Number::from_f64(f).ok_or(Stop::Bail)?),
            Scalar::Str(s) => Value::String(s.into_owned()),
        })
    }
    fn begin_map(self) -> Result<Self::Map, Stop> {
        Ok(Map::new())
    }
    fn map_entry(_: &mut Self::Map, _: &str) -> Result<Self, Stop> {
        Ok(Build)
    }
    fn insert_entry(m: &mut Self::Map, k: Cow<'_, str>, v: Value) -> Result<(), Stop> {
        let k = k.into_owned();
        if m.contains_key(&k) {
            return Err(Stop::Bail);
        }
        m.insert(k, v);
        Ok(())
    }
    fn finish_map(m: Self::Map) -> Result<Value, Stop> {
        Ok(Value::Object(m))
    }
    fn begin_seq(self) -> Result<Self::Seq, Stop> {
        Ok(Vec::new())
    }
    fn seq_item(_: &mut Self::Seq) -> Result<Self, Stop> {
        Ok(Build)
    }
    fn push_item(s: &mut Self::Seq, v: Value) {
        s.push(v);
    }
    fn finish_seq(s: Self::Seq) -> Result<Value, Stop> {
        Ok(Value::Array(s))
    }
}

struct Skip;
impl Sink for Skip {
    type Out = ();
    type Map = ();
    type Seq = ();
    fn scalar(self, _: Scalar<'_>) -> Result<(), Stop> {
        Ok(())
    }
    fn begin_map(self) -> Result<(), Stop> {
        Ok(())
    }
    fn map_entry(_: &mut (), _: &str) -> Result<Self, Stop> {
        Ok(Skip)
    }
    fn insert_entry(_: &mut (), _: Cow<'_, str>, (): ()) -> Result<(), Stop> {
        Ok(())
    }
    fn finish_map((): ()) -> Result<(), Stop> {
        Ok(())
    }
    fn begin_seq(self) -> Result<(), Stop> {
        Ok(())
    }
    fn seq_item(_: &mut ()) -> Result<Self, Stop> {
        Ok(Skip)
    }
    fn push_item(_: &mut (), (): ()) {}
    fn finish_seq((): ()) -> Result<(), Stop> {
        Ok(())
    }
}

struct Verify<'e> {
    expected: &'e Value,
    kind: ExpectedKind,
}

enum SeenKeys<'e> {
    Small(Vec<&'e str>),
    Large(HashSet<&'e str>),
}

impl<'e> SeenKeys<'e> {
    fn new(cap: usize) -> Self {
        if cap <= 16 {
            Self::Small(Vec::with_capacity(cap))
        } else {
            Self::Large(HashSet::with_capacity(cap))
        }
    }
    fn insert(&mut self, key: &'e str) -> bool {
        match self {
            Self::Small(v) => {
                !v.contains(&key) && {
                    v.push(key);
                    true
                }
            }
            Self::Large(s) => s.insert(key),
        }
    }
}

struct VerifyMap<'e> {
    expected: &'e Map<String, Value>,
    kind: ExpectedKind,
    seen: SeenKeys<'e>,
    count: usize,
    override_order: Option<OverrideOrder<'e>>,
}

impl<'e> Sink for Verify<'e> {
    type Out = ();
    type Map = VerifyMap<'e>;
    type Seq = std::slice::Iter<'e, Value>;

    fn scalar(self, s: Scalar<'_>) -> Result<(), Stop> {
        let eq = match s {
            Scalar::Null => self.expected.is_null(),
            Scalar::Bool(b) => self.expected.as_bool() == Some(b),
            Scalar::Int(n) => {
                (self.kind == ExpectedKind::LockfileVersion && n == 9)
                    || self.expected == &Value::from(n)
            }
            Scalar::Uint(n) => {
                (self.kind == ExpectedKind::LockfileVersion && n == 9)
                    || self.expected == &Value::from(n)
            }
            Scalar::Float(f) => {
                (self.kind == ExpectedKind::LockfileVersion && f == 9.0)
                    || Number::from_f64(f).is_some_and(|n| self.expected == &Value::Number(n))
            }
            Scalar::Str(s) => self.expected.as_str() == Some(s.as_ref()),
        };
        eq.then_some(()).ok_or(Stop::Mismatch)
    }

    fn begin_map(self) -> Result<Self::Map, Stop> {
        let expected = self.expected.as_object().ok_or(Stop::Mismatch)?;
        Ok(VerifyMap {
            expected,
            kind: self.kind,
            seen: SeenKeys::new(expected.len()),
            count: 0,
            override_order: (self.kind == ExpectedKind::Overrides)
                .then(|| OverrideOrder::build(expected)),
        })
    }

    fn map_entry(state: &mut Self::Map, key: &str) -> Result<Self, Stop> {
        if let Some(order) = &mut state.override_order
            && !order.accept(key)
        {
            return Err(Stop::Mismatch);
        }
        let (exp_key, val) = state.expected.get_key_value(key).ok_or(Stop::Mismatch)?;
        if !state.seen.insert(exp_key.as_str()) {
            return Err(Stop::Mismatch);
        }
        state.count += 1;
        Ok(Verify {
            expected: val,
            kind: state.kind.child(key),
        })
    }

    fn insert_entry(_: &mut Self::Map, _: Cow<'_, str>, (): ()) -> Result<(), Stop> {
        Ok(())
    }
    fn finish_map(s: Self::Map) -> Result<(), Stop> {
        (s.count == s.expected.len())
            .then_some(())
            .ok_or(Stop::Mismatch)
    }
    fn begin_seq(self) -> Result<Self::Seq, Stop> {
        Ok(self.expected.as_array().ok_or(Stop::Mismatch)?.iter())
    }
    fn seq_item(s: &mut Self::Seq) -> Result<Self, Stop> {
        Ok(Verify {
            expected: s.next().ok_or(Stop::Mismatch)?,
            kind: ExpectedKind::Value,
        })
    }
    fn push_item(_: &mut Self::Seq, (): ()) {}
    fn finish_seq(mut s: Self::Seq) -> Result<(), Stop> {
        s.next().is_none().then_some(()).ok_or(Stop::Mismatch)
    }
}

// ---------------------------------------------------------------------------
// Line-oriented block parser
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Line<'a> {
    start: usize,
    next: usize,
    indent: usize,
    rest: &'a str,
}

struct Parser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    doc_end: usize,
    saw_doc_end: bool,
    failed: bool,
    allow_crlf: bool,
    peeked: Option<Option<Line<'a>>>,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str, allow_crlf: bool) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            doc_end: src.len(),
            saw_doc_end: false,
            failed: false,
            allow_crlf,
            peeked: None,
        }
    }

    #[inline]
    fn advance(&mut self, next: usize) {
        self.pos = next;
        self.peeked = None;
    }

    #[inline]
    fn peek(&mut self) -> Option<Line<'a>> {
        if let Some(line) = self.peeked {
            return line;
        }
        let line = self.scan_line();
        self.peeked = Some(line);
        line
    }

    fn scan_line(&mut self) -> Option<Line<'a>> {
        let mut cur = self.pos;
        let len = self.bytes.len();
        while cur < len {
            let start = cur;
            let (mut end, next) = match self.bytes[cur..].iter().position(|&b| b == b'\n') {
                Some(rel) => (cur + rel, cur + rel + 1),
                None => (len, len),
            };
            if end > start && self.bytes[end - 1] == b'\r' {
                if self.allow_crlf {
                    end -= 1;
                } else {
                    self.failed = true;
                    return None;
                }
            }
            let raw = &self.src[start..end];
            if !is_printable_line(raw) {
                self.failed = true;
                return None;
            }
            let indent = raw.bytes().take_while(|&b| b == b' ').count();
            let rest = &raw[indent..];
            if rest.is_empty() || rest.starts_with('#') {
                cur = next;
                continue;
            }
            if rest.as_bytes()[0] == b'\t' {
                let t = rest.trim_start_matches([' ', '\t']);
                if t.is_empty() || t.starts_with('#') {
                    cur = next;
                    continue;
                }
                self.failed = true;
                return None;
            }
            if self.saw_doc_end {
                self.failed = true;
                return None;
            }
            if is_document_end(raw) {
                self.doc_end = start;
                self.saw_doc_end = true;
                cur = next;
                continue;
            }
            if raw.starts_with("---")
                && raw
                    .as_bytes()
                    .get(3)
                    .is_none_or(|b| matches!(b, b' ' | b'\t'))
            {
                self.failed = true;
                return None;
            }
            return Some(Line {
                start,
                next,
                indent,
                rest,
            });
        }
        None
    }

    fn block_map<S: Sink>(
        &mut self,
        sink: S,
        indent: usize,
        depth: usize,
        mut record: Option<&mut Vec<(String, usize, usize)>>,
    ) -> Result<S::Out, Stop> {
        if depth > MAX_FAST_DEPTH {
            return Err(Stop::Bail);
        }
        let mut state = sink.begin_map()?;
        while let Some(line) = self.peek() {
            if line.indent < indent {
                break;
            }
            if line.indent > indent {
                return Err(Stop::Bail);
            }
            let (key, after_colon) = split_block_key(line.rest).ok_or(Stop::Bail)?;
            let child = S::map_entry(&mut state, key.as_ref())?;
            self.advance(line.next);
            let val = self.block_value(child, indent, after_colon, depth + 1)?;
            if let Some(entries) = record.as_deref_mut() {
                entries.push((key.as_ref().to_owned(), line.start, line.next));
            }
            S::insert_entry(&mut state, key, val)?;
        }
        if self.failed {
            return Err(Stop::Bail);
        }
        S::finish_map(state)
    }

    fn block_seq<S: Sink>(&mut self, sink: S, indent: usize, depth: usize) -> Result<S::Out, Stop> {
        if depth > MAX_FAST_DEPTH {
            return Err(Stop::Bail);
        }
        let mut state = sink.begin_seq()?;
        while let Some(line) = self.peek() {
            if line.indent < indent {
                break;
            }
            if line.indent > indent {
                return Err(Stop::Bail);
            }
            let item =
                strip_comment(line.rest.strip_prefix("- ").ok_or(Stop::Bail)?).ok_or(Stop::Bail)?;
            if item.is_empty() {
                return Err(Stop::Bail);
            }
            let child = S::seq_item(&mut state)?;
            self.advance(line.next);
            if self.peek().is_some_and(|n| n.indent > indent) || self.failed {
                return Err(Stop::Bail);
            }
            let val = parse_inline(child, item, true, depth + 1)?;
            S::push_item(&mut state, val);
        }
        if self.failed {
            return Err(Stop::Bail);
        }
        S::finish_seq(state)
    }

    fn block_value<S: Sink>(
        &mut self,
        sink: S,
        parent_indent: usize,
        after_colon: &'a str,
        depth: usize,
    ) -> Result<S::Out, Stop> {
        if depth > MAX_FAST_DEPTH {
            return Err(Stop::Bail);
        }
        let trimmed = strip_comment(after_colon).ok_or(Stop::Bail)?;
        if trimmed.is_empty() {
            let next = self.peek();
            if self.failed {
                return Err(Stop::Bail);
            }
            return match next {
                Some(n) if n.indent > parent_indent && is_block_sequence_item(n.rest) => {
                    self.block_seq(sink, n.indent, depth + 1)
                }
                Some(n) if n.indent > parent_indent && n.rest.starts_with(['{', '[']) => {
                    self.advance(n.next);
                    if self.peek().is_some_and(|m| m.indent > parent_indent) || self.failed {
                        return Err(Stop::Bail);
                    }
                    parse_inline(
                        sink,
                        strip_comment(n.rest).ok_or(Stop::Bail)?,
                        false,
                        depth + 1,
                    )
                }
                Some(n) if n.indent > parent_indent => {
                    if split_block_key(n.rest).is_none() {
                        return Err(Stop::Bail);
                    }
                    self.block_map(sink, n.indent, depth + 1, None)
                }
                Some(n) if n.indent == parent_indent && is_block_sequence_item(n.rest) => {
                    self.block_seq(sink, n.indent, depth + 1)
                }
                _ => sink.scalar(Scalar::Null),
            };
        }
        if self.peek().is_some_and(|n| n.indent > parent_indent) || self.failed {
            return Err(Stop::Bail);
        }
        parse_inline(sink, trimmed, false, depth)
    }
}

// ---------------------------------------------------------------------------
// Scalar, key & single-line flow scanning primitives
// ---------------------------------------------------------------------------

fn is_printable_line(line: &str) -> bool {
    line.bytes().all(|b| matches!(b, b'\t' | b' '..=b'~'))
        || line.chars().all(|c| {
            matches!(c, '\t' | ' '..='~' | '\u{85}' | '\u{a0}'..='\u{fffd}' | '\u{10000}'..='\u{10ffff}')
        })
}

fn is_block_sequence_item(line: &str) -> bool {
    line.strip_prefix('-')
        .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', '\t']))
}

#[inline]
const fn is_reserved_start(b: u8) -> bool {
    matches!(
        b,
        b'&' | b'*'
            | b'!'
            | b'|'
            | b'>'
            | b'%'
            | b'@'
            | b'`'
            | b'?'
            | b','
            | b'['
            | b']'
            | b'{'
            | b'}'
            | b'#'
            | b'\t'
    )
}

#[inline]
fn rest_is_blank_or_comment(rest: &str) -> bool {
    rest.is_empty()
        || rest.strip_prefix(' ').is_some_and(|r| {
            let t = r.trim_start_matches(' ');
            t.is_empty() || t.starts_with('#')
        })
}

fn strip_comment(mut s: &str) -> Option<&str> {
    s = s.trim_start_matches(' ');
    if s.is_empty() || s.starts_with('#') {
        return Some("");
    }
    if s.starts_with(['\'', '"', '{', '[']) {
        return Some(s);
    }
    let bytes = s.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\t' {
            return None;
        }
        if b == b'#' && i > 0 && bytes[i - 1] == b' ' {
            return Some(s[..i].trim_end_matches(' '));
        }
    }
    Some(s.trim_end_matches(' '))
}

fn split_block_key(line: &str) -> Option<(Cow<'_, str>, &str)> {
    let bytes = line.as_bytes();
    let first = *bytes.first()?;
    if matches!(first, b'\'' | b'"') {
        let (key, rest) = parse_quoted(line)?;
        if line.len() - rest.len() > 1024 {
            return None;
        }
        let after = rest.trim_start_matches(' ').strip_prefix(':')?;
        return (after.is_empty() || after.starts_with(' ')).then_some((key, after));
    }
    if is_reserved_start(first)
        || (matches!(first, b'-' | b':') && bytes.get(1).is_none_or(|b| matches!(b, b' ' | b'\t')))
    {
        return None;
    }
    let mut colon = None;
    for (i, &b) in bytes.iter().enumerate() {
        if matches!(b, b'\t' | b'[' | b']' | b'{' | b'}' | b',')
            || (b == b'#' && i > 0 && bytes[i - 1] == b' ')
        {
            return None;
        }
        if b == b':' && bytes.get(i + 1).is_none_or(|&n| n == b' ') {
            colon = Some(i);
            break;
        }
    }
    let colon = colon.filter(|&c| c <= 1024)?;
    let raw_key = line[..colon].trim_end_matches(' ');
    (!raw_key.is_empty() && !resolves_implicitly(raw_key))
        .then_some((Cow::Borrowed(raw_key), &line[colon + 1..]))
}

fn parse_quoted(input: &str) -> Option<(Cow<'_, str>, &str)> {
    let bytes = input.as_bytes();
    match *bytes.first()? {
        b'\'' => {
            let mut i = 1;
            let mut escaped = false;
            while i < bytes.len() {
                if bytes[i] == b'\'' {
                    if bytes.get(i + 1) == Some(&b'\'') {
                        escaped = true;
                        i += 2;
                        continue;
                    }
                    let body = &input[1..i];
                    let val = if escaped {
                        Cow::Owned(body.replace("''", "'"))
                    } else {
                        Cow::Borrowed(body)
                    };
                    return Some((val, &input[i + 1..]));
                }
                i += 1;
            }
            None
        }
        b'"' => {
            let mut i = 1;
            let mut seg = 1;
            let mut owned: Option<String> = None;
            while i < bytes.len() {
                match bytes[i] {
                    b'"' => {
                        let rest = &input[i + 1..];
                        return Some(match owned {
                            None => (Cow::Borrowed(&input[1..i]), rest),
                            Some(mut s) => {
                                s.push_str(&input[seg..i]);
                                (Cow::Owned(s), rest)
                            }
                        });
                    }
                    b'\\' => {
                        let ch = match *bytes.get(i + 1)? {
                            b'"' => '"',
                            b'\\' => '\\',
                            b'/' => '/',
                            b'b' => '\x08',
                            b'f' => '\x0c',
                            b'n' => '\n',
                            b'r' => '\r',
                            b't' => '\t',
                            _ => return None,
                        };
                        let s = owned.get_or_insert_with(|| String::with_capacity(i));
                        s.push_str(&input[seg..i]);
                        s.push(ch);
                        i += 2;
                        seg = i;
                    }
                    0..=0x1f => return None,
                    _ => i += 1,
                }
            }
            None
        }
        _ => None,
    }
}

fn classify_plain(s: &str, in_seq: bool) -> Option<Scalar<'_>> {
    if s.is_empty() {
        return Some(Scalar::Null);
    }
    let bytes = s.as_bytes();
    let first = bytes[0];
    if is_reserved_start(first)
        || matches!(first, b'\'' | b'"')
        || (matches!(first, b'-' | b':') && bytes.get(1).is_none_or(|b| matches!(b, b' ' | b'\t')))
        || matches!(s, "---" | "...")
    {
        return None;
    }
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\t'
            || (b == b':' && bytes.get(i + 1) == Some(&b' '))
            || (in_seq && b == b':' && i + 1 == bytes.len())
        {
            return None;
        }
    }
    if !resolves_implicitly(s) {
        return Some(Scalar::Str(Cow::Borrowed(s)));
    }
    match s {
        "~" | "null" | "Null" | "NULL" => return Some(Scalar::Null),
        "true" | "True" | "TRUE" => return Some(Scalar::Bool(true)),
        "false" | "False" | "FALSE" => return Some(Scalar::Bool(false)),
        _ => {}
    }
    let unsigned = s.strip_prefix('-').unwrap_or(s);
    if unsigned.is_empty() || !unsigned.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return None;
    }
    match unsigned.bytes().filter(|&b| b == b'.').count() {
        0 => {
            if unsigned.len() > 1 && unsigned.starts_with('0') {
                return None;
            }
            Some(if first == b'-' {
                Scalar::Int(s.parse().ok()?)
            } else {
                Scalar::Uint(s.parse().ok()?)
            })
        }
        1 => {
            if unsigned.starts_with('.')
                || unsigned.ends_with('.')
                || s == "-0.0"
                || (unsigned.starts_with('0') && !unsigned.starts_with("0."))
            {
                return None;
            }
            let f: f64 = s.parse().ok()?;
            f.is_finite().then_some(Scalar::Float(f))
        }
        _ => None,
    }
}

fn parse_inline<S: Sink>(
    sink: S,
    trimmed: &str,
    in_seq: bool,
    depth: usize,
) -> Result<S::Out, Stop> {
    match *trimmed.as_bytes().first().ok_or(Stop::Bail)? {
        b'{' | b'[' => {
            let mut cursor = Flow::new(trimmed);
            let val = if trimmed.starts_with('{') {
                cursor.map(sink, depth)?
            } else {
                cursor.seq(sink, depth)?
            };
            rest_is_blank_or_comment(cursor.rest())
                .then_some(val)
                .ok_or(Stop::Bail)
        }
        b'\'' | b'"' => {
            let (s, rest) = parse_quoted(trimmed).ok_or(Stop::Bail)?;
            if !rest_is_blank_or_comment(rest) {
                return Err(Stop::Bail);
            }
            sink.scalar(Scalar::Str(s))
        }
        _ => sink.scalar(classify_plain(trimmed, in_seq).ok_or(Stop::Bail)?),
    }
}

struct Flow<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Flow<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }
    #[inline]
    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }
    #[inline]
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }
    #[inline]
    fn skip_spaces(&mut self) -> Result<(), Stop> {
        while let Some(b) = self.peek() {
            match b {
                b' ' => self.pos += 1,
                b'\t' => return Err(Stop::Bail),
                _ => break,
            }
        }
        Ok(())
    }

    fn key(&mut self) -> Option<Cow<'a, str>> {
        self.skip_spaces().ok()?;
        let start = self.pos;
        let first = self.peek()?;
        if matches!(first, b'\'' | b'"') {
            let (s, rest) = parse_quoted(self.rest())?;
            let end = self.src.len() - rest.len();
            return (end - start <= 1024).then(|| {
                self.pos = end;
                s
            });
        }
        if is_reserved_start(first) {
            return None;
        }
        while let Some(b) = self.peek() {
            if matches!(b, b'\t' | b',' | b'[' | b']' | b'{' | b'}')
                || (b == b'#' && self.pos > start && self.bytes[self.pos - 1] == b' ')
            {
                return None;
            }
            if b == b':'
                && self
                    .bytes
                    .get(self.pos + 1)
                    .is_none_or(|n| matches!(n, b' ' | b',' | b'}' | b']'))
            {
                break;
            }
            self.pos += 1;
        }
        if self.pos - start > 1024 {
            return None;
        }
        let raw = self.src[start..self.pos].trim_end_matches(' ');
        (!raw.is_empty() && !resolves_implicitly(raw)).then_some(Cow::Borrowed(raw))
    }

    fn plain(&mut self) -> Option<Scalar<'a>> {
        let start = self.pos;
        while let Some(b) = self.peek() {
            if matches!(b, b',' | b']' | b'}') {
                break;
            }
            if matches!(b, b'\t' | b'[' | b'{')
                || (b == b'#' && (self.pos == start || self.bytes[self.pos - 1] == b' '))
                || (b == b':'
                    && self
                        .bytes
                        .get(self.pos + 1)
                        .is_none_or(|n| matches!(n, b' ' | b',' | b'}' | b']')))
            {
                return None;
            }
            self.pos += 1;
        }
        let raw = self.src[start..self.pos].trim_end_matches(' ');
        (!raw.is_empty())
            .then(|| classify_plain(raw, false))
            .flatten()
    }

    fn delim(&mut self, close: u8) -> Result<bool, Stop> {
        self.skip_spaces()?;
        match self.peek().ok_or(Stop::Bail)? {
            b',' => {
                self.pos += 1;
                self.skip_spaces()?;
                if self.peek() == Some(close) {
                    self.pos += 1;
                    Ok(true)
                } else {
                    Ok(false)
                }
            }
            b if b == close => {
                self.pos += 1;
                Ok(true)
            }
            _ => Err(Stop::Bail),
        }
    }

    fn value<S: Sink>(&mut self, sink: S, allow_empty: bool, depth: usize) -> Result<S::Out, Stop> {
        if depth > MAX_FAST_DEPTH {
            return Err(Stop::Bail);
        }
        self.skip_spaces()?;
        match self.peek().ok_or(Stop::Bail)? {
            b'{' => self.map(sink, depth + 1),
            b'[' => self.seq(sink, depth + 1),
            b'\'' | b'"' => {
                let (s, rest) = parse_quoted(self.rest()).ok_or(Stop::Bail)?;
                self.pos = self.src.len() - rest.len();
                self.skip_spaces()?;
                if self.peek() == Some(b':') {
                    return Err(Stop::Bail);
                }
                sink.scalar(Scalar::Str(s))
            }
            b',' | b'}' | b']' if allow_empty => sink.scalar(Scalar::Null),
            b',' | b'}' | b']' => Err(Stop::Bail),
            _ => sink.scalar(self.plain().ok_or(Stop::Bail)?),
        }
    }

    fn map<S: Sink>(&mut self, sink: S, depth: usize) -> Result<S::Out, Stop> {
        if depth > MAX_FAST_DEPTH || self.peek() != Some(b'{') {
            return Err(Stop::Bail);
        }
        self.pos += 1;
        let mut state = sink.begin_map()?;
        self.skip_spaces()?;
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return S::finish_map(state);
        }
        loop {
            let key = self.key().ok_or(Stop::Bail)?;
            self.skip_spaces()?;
            if self.peek() != Some(b':') {
                return Err(Stop::Bail);
            }
            self.pos += 1;
            let child = S::map_entry(&mut state, key.as_ref())?;
            let val = self.value(child, true, depth + 1)?;
            S::insert_entry(&mut state, key, val)?;
            if self.delim(b'}')? {
                return S::finish_map(state);
            }
        }
    }

    fn seq<S: Sink>(&mut self, sink: S, depth: usize) -> Result<S::Out, Stop> {
        if depth > MAX_FAST_DEPTH || self.peek() != Some(b'[') {
            return Err(Stop::Bail);
        }
        self.pos += 1;
        let mut state = sink.begin_seq()?;
        self.skip_spaces()?;
        if self.peek() == Some(b']') {
            self.pos += 1;
            return S::finish_seq(state);
        }
        loop {
            let child = S::seq_item(&mut state)?;
            let val = self.value(child, false, depth + 1)?;
            S::push_item(&mut state, val);
            if self.delim(b']')? {
                return S::finish_seq(state);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;

    #[test]
    fn fast_path_handles_standard_pnpm_lockfiles() {
        let sample = include_str!("../../../../examples/converge/before/pnpm-lock.yaml");
        let text = Arc::new(sample.to_owned());
        let (fast_map, _) = parse_document(&text, 0..text.len()).expect("fast path parses sample");
        let opts = super::super::document::options(sample.len());
        let slow: Map<String, Value> = serde_saphyr::from_str_with_options(sample, opts).unwrap();
        assert_eq!(fast_map, slow);
        assert!(verify(sample, &Value::Object(fast_map)).unwrap().is_ok());
    }

    #[test]
    fn fast_path_normalizes_block_sequence_items() {
        let yaml = "os:\n  - linux # supported platform\n  - darwin   \n  - 'win#32' # comment\n  - \"a # b\"  \n  - foo#bar\n";
        let expected = json!({"os": ["linux", "darwin", "win#32", "a # b", "foo#bar"]});
        let text = Arc::new(yaml.to_owned());
        let (fast, _) = parse_document(&text, 0..text.len()).unwrap();
        let slow: Value =
            serde_saphyr::from_str_with_options(yaml, super::super::document::options(yaml.len()))
                .unwrap();
        assert_eq!(Value::Object(fast), expected);
        assert_eq!(slow, expected);
        assert!(matches!(verify(yaml, &expected), Some(Ok(()))));
    }

    #[test]
    fn fast_path_checks_content_after_document_end() {
        let expected = json!({"lockfileVersion": "9.0"});
        let yaml = "lockfileVersion: '9.0'\n...\n\n # trailing comment\n\t# another\n";
        let text = Arc::new(yaml.to_owned());
        let (fast, _) = parse_document(&text, 0..text.len()).unwrap();
        assert_eq!(Value::Object(fast), expected);
        assert!(matches!(verify(yaml, &expected), Some(Ok(()))));
        let yaml = "lockfileVersion: '9.0'\n...\n# comment\nlockfileVersion: '9.0'\n";
        let text = Arc::new(yaml.to_owned());
        assert!(parse_document(&text, 0..text.len()).is_none());
        assert!(verify(yaml, &expected).is_none());
        assert!(super::super::verify::verify(yaml, &expected).is_err());
    }

    #[test]
    fn fast_verifier_defers_unsupported_value_syntax() {
        for (yaml, expected) in [
            ("marker:\n  hello\n", json!({"marker": "hello"})),
            (
                "extra: ['name': value]\n",
                json!({"extra": [{"name": "value"}]}),
            ),
            (
                "extra: [\"name\" : value]\n",
                json!({"extra": [{"name": "value"}]}),
            ),
        ] {
            assert!(verify(yaml, &expected).is_none());
            assert!(super::super::verify::verify(yaml, &expected).is_ok());
        }
        assert!(matches!(
            verify("extra: ['name']\n", &json!({"extra": ["name"]})),
            Some(Ok(()))
        ));
        assert!(matches!(
            verify(
                "marker:\n  key: value\n",
                &json!({"marker": {"key": "value"}})
            ),
            Some(Ok(()))
        ));
    }

    #[test]
    fn fast_path_defers_raw_nonprintable_characters() {
        for ch in ['\u{1}', '\u{7f}', '\u{9f}', '\u{fffe}', '\u{ffff}'] {
            let yaml = format!("extra: a{ch}b\n");
            let text = Arc::new(yaml.clone());
            assert!(parse_document(&text, 0..text.len()).is_none());
            assert!(verify(&yaml, &json!({"extra": format!("a{ch}b")})).is_none());
        }
        let yaml = "extra: \"a\\bb\"\n";
        let expected = json!({"extra": "a\u{8}b"});
        let text = Arc::new(yaml.to_owned());
        let (fast, _) = parse_document(&text, 0..text.len()).unwrap();
        assert_eq!(Value::Object(fast), expected);
        assert!(matches!(verify(yaml, &expected), Some(Ok(()))));
    }

    #[test]
    fn fast_verifier_distinguishes_root_keys_from_sequences() {
        let yaml = "-custom: true\n";
        let expected = json!({"-custom": true});
        let text = Arc::new(yaml.to_owned());
        let (fast, _) = parse_document(&text, 0..text.len()).unwrap();
        assert_eq!(Value::Object(fast), expected);
        assert!(matches!(verify(yaml, &expected), Some(Ok(()))));
        assert!(matches!(
            verify("- custom\n", &expected),
            Some(Err(LockfileError::OutputMismatch))
        ));
    }

    fn pnpm_key() -> impl Strategy<Value = String> {
        prop_oneof![
            "[a-z][a-z0-9_.-]{0,10}",
            "@[a-z]{1,6}/[a-z]{1,6}@[0-9]\\.[0-9]\\.[0-9]",
            "[a-z]{1,6}@[0-9]\\.[0-9]\\.[0-9]\\([a-z]{1,5}@[0-9]\\.[0-9]\\.[0-9]\\)",
            "[a-zA-Z0-9_@./-]{1,12}",
        ]
    }

    fn pnpm_scalar() -> impl Strategy<Value = String> {
        prop_oneof![
            Just("true".into()),
            Just("false".into()),
            Just("null".into()),
            Just("~".into()),
            (0u64..10_000).prop_map(|n| n.to_string()),
            (-1000i64..-1).prop_map(|n| n.to_string()),
            "[a-zA-Z][a-zA-Z0-9._/@+-]{0,12}",
            "'((\\^|~|>=)?[0-9]\\.[0-9]\\.[0-9]|sha512-[a-zA-Z0-9+/=]{8}|a''b|true|0x10)'",
            "\"[a-zA-Z0-9 /._-]{0,10}\"",
        ]
    }

    /// Generates documents strictly inside pnpm's lockfile YAML subset.
    fn pnpm_subset_doc() -> impl Strategy<Value = String> {
        (
            any::<bool>(),
            prop::collection::btree_map("[a-z]{1,6}", pnpm_scalar(), 0..4),
            prop::collection::btree_map(
                pnpm_key(),
                (
                    0..3,
                    prop::collection::btree_map("[a-z]{1,5}", pnpm_scalar(), 0..3),
                ),
                0..4,
            ),
            prop::collection::vec("[a-z]{1,6}", 1..4),
            prop::collection::btree_map("[a-z]{1,5}", pnpm_scalar(), 0..3),
        )
            .prop_map(|(auto_peers, overrides, pkgs, os_list, flow_res)| {
                let mut out = String::from("lockfileVersion: '9.0'\n\nsettings:\n");
                out.push_str(&format!("  autoInstallPeers: {auto_peers}\n"));
                out.push_str("  excludeLinksFromLockfile: false\n\n");
                if !overrides.is_empty() {
                    out.push_str("overrides:\n");
                    for (k, v) in &overrides {
                        let k = super::super::format::scalar(k);
                        out.push_str(&format!("  {k}: {v}\n"));
                    }
                    out.push('\n');
                }
                out.push_str("importers:\n  .:\n    dependencies:\n");
                out.push_str("      app:\n        specifier: ^1.0.0\n        version: 1.0.0\n\n");
                out.push_str("packages:\n");
                if pkgs.is_empty() {
                    out.push_str("  a@1.0.0:\n    resolution: {integrity: sha512-abc}\n");
                } else {
                    for (k, (style, deps)) in &pkgs {
                        let k = match style {
                            0 => super::super::format::scalar(k),
                            1 => format!("'{k}'"),
                            _ => format!("\"{k}\""),
                        };
                        out.push_str(&format!("  {k}:\n"));
                        let res: Vec<_> = flow_res
                            .iter()
                            .map(|(rk, rv)| format!("{}: {rv}", super::super::format::scalar(rk)))
                            .collect();
                        out.push_str(&format!("    resolution: {{{}}}\n", res.join(", ")));
                        out.push_str(&format!("    os: [{}]\n", os_list.join(", ")));
                        if !deps.is_empty() {
                            out.push_str("    dependencies:\n");
                            for (dk, dv) in deps {
                                let dk = super::super::format::scalar(dk);
                                out.push_str(&format!("      {dk}: {dv}\n"));
                            }
                        }
                    }
                }
                out.push_str("\nsnapshots:\n  a@1.0.0:\n    transitivePeerDependencies:\n");
                for item in &os_list {
                    out.push_str(&format!("      - {item}\n"));
                }
                out
            })
    }

    fn adversarial_scalar() -> impl Strategy<Value = String> {
        prop_oneof![
            pnpm_scalar(),
            Just("yes".into()),
            Just("no".into()),
            Just("on".into()),
            Just("off".into()),
            Just(".nan".into()),
            Just(".inf".into()),
            Just("-.inf".into()),
            Just("0x10".into()),
            Just("0X10".into()),
            Just("0o17".into()),
            Just("0b101".into()),
            Just("007".into()),
            Just("-0.0".into()),
            Just("2024-01-02".into()),
            Just("1e5".into()),
            Just("1_000".into()),
            Just("{}".into()),
            Just("[]".into()),
            Just("{a: 1, b: [true, 'x']}".into()),
            Just("foo # comment".into()),
            Just("foo:bar".into()),
        ]
    }

    fn adversarial_doc() -> impl Strategy<Value = String> {
        prop::collection::btree_map("[a-z]{1,6}", adversarial_scalar(), 1..8).prop_map(|entries| {
            let mut out = String::from("lockfileVersion: '9.0'\n");
            for (k, v) in entries {
                out.push_str(&format!("{k}: {v}\n"));
            }
            out
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        /// 0%-bailout differential proof over pnpm's lockfile YAML subset:
        /// fast path MUST accept every generated document and agree with serde_saphyr.
        #[test]
        fn fast_path_zero_bailout_matches_serde_saphyr(yaml in pnpm_subset_doc()) {
            let text = Arc::new(yaml.clone());
            let (fast_map, _) = parse_document(&text, 0..text.len())
                .unwrap_or_else(|| panic!("unexpected bail-out on pnpm subset:\n{yaml}"));
            let opts = super::super::document::options(yaml.len());
            let slow: Map<String, Value> = serde_saphyr::from_str_with_options(&yaml, opts)
                .expect("serde_saphyr parses pnpm subset");
            prop_assert_eq!(&fast_map, &slow);
            prop_assert!(matches!(verify(&yaml, &Value::Object(fast_map)), Some(Ok(()))));
            prop_assert!(block_ranges(&yaml, 0).is_some());
        }

        /// Soundness over adversarial YAML: whenever fast path accepts, it MUST agree with serde_saphyr.
        #[test]
        fn fast_path_sound_on_adversarial_yaml(yaml in adversarial_doc(), mutate in any::<bool>()) {
            let text = Arc::new(yaml.clone());
            let opts = super::super::document::options(yaml.len());
            let slow: Result<Map<String, Value>, _> = serde_saphyr::from_str_with_options(&yaml, opts);
            if let Some((fast_map, _)) = parse_document(&text, 0..text.len()) {
                let slow_map = slow.as_ref().expect("fast path accepted YAML rejected by serde_saphyr");
                prop_assert_eq!(&fast_map, slow_map);
            }
            if let Ok(mut expected) = slow {
                if mutate {
                    expected.insert("__mutated__".into(), Value::Bool(true));
                }
                let expected_val = Value::Object(expected);
                if let Some(res) = verify(&yaml, &expected_val) {
                    prop_assert_eq!(res.is_ok(), !mutate);
                }
            }
        }
    }
}
