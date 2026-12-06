use std::fmt::Write as _;

use super::implicit::resolves_implicitly;
use crate::yaml::INDENT;

enum ScalarStyle {
    Plain,
    Single,
    Double,
    Literal,
}

/// Render a string scalar under pnpm's lockfile options (`quotingType: '\''`,
/// `noCompatMode`, `lineWidth: -1`, `forceQuotes: false`).
pub(super) fn write_scalar(string: &str, level: usize, single_line: bool, inblock: bool) -> String {
    let mut out = String::new();
    write_scalar_into(&mut out, string, level, single_line, inblock);
    out
}

pub(super) fn write_scalar_into(
    out: &mut String,
    string: &str,
    level: usize,
    single_line: bool,
    inblock: bool,
) {
    if string.is_empty() {
        out.push_str("''");
        return;
    }
    match choose_scalar_style(string, single_line, inblock) {
        ScalarStyle::Plain => out.push_str(string),
        ScalarStyle::Single => {
            out.push('\'');
            if !string.contains('\'') {
                out.push_str(string);
            } else {
                for ch in string.chars() {
                    if ch == '\'' {
                        out.push_str("''");
                    } else {
                        out.push(ch);
                    }
                }
            }
            out.push('\'');
        }
        ScalarStyle::Double => {
            out.push('"');
            for ch in string.chars() {
                if let Some(seq) = escape_sequence(ch) {
                    out.push_str(seq);
                } else if is_printable(ch) {
                    out.push(ch);
                } else {
                    let code = ch as u32;
                    let (handle, width) = if code <= 0xFF {
                        ('x', 2)
                    } else if code <= 0xFFFF {
                        ('u', 4)
                    } else {
                        ('U', 8)
                    };
                    let _ = write!(out, r"\{handle}{code:0width$X}");
                }
            }
            out.push('"');
        }
        ScalarStyle::Literal => {
            let indent = INDENT * level.max(1);
            out.push('|');
            if string.trim_start_matches('\n').starts_with(' ') {
                let _ = write!(out, "{INDENT}");
            }
            out.push_str(if string.ends_with("\n\n") || string == "\n" {
                "+"
            } else if string.ends_with('\n') {
                ""
            } else {
                "-"
            });
            out.push('\n');
            let body_start = out.len();
            for line in string.split_inclusive('\n') {
                if line != "\n" {
                    out.extend(std::iter::repeat_n(' ', indent));
                }
                out.push_str(line);
            }
            if out.len() > body_start && out.ends_with('\n') {
                out.pop();
            }
        }
    }
}

fn choose_scalar_style(string: &str, single_line_only: bool, inblock: bool) -> ScalarStyle {
    let scan = if string.is_ascii() {
        let bytes = string.as_bytes();
        scan_chars(
            bytes.iter().map(|&b| b as char),
            bytes[0] as char,
            *bytes.last().unwrap() as char,
            single_line_only,
            inblock,
        )
    } else {
        let mut chars = string.chars();
        let first = chars.next().unwrap();
        let last = chars.next_back().unwrap_or(first);
        scan_chars(string.chars(), first, last, single_line_only, inblock)
    };
    match scan {
        None => ScalarStyle::Double,
        Some((_, true)) => ScalarStyle::Literal,
        Some((true, false)) if !resolves_implicitly(string) => ScalarStyle::Plain,
        Some(_) => ScalarStyle::Single,
    }
}

fn scan_chars(
    chars: impl Iterator<Item = char>,
    first: char,
    last: char,
    single_line_only: bool,
    inblock: bool,
) -> Option<(bool, bool)> {
    let mut plain = is_plain_safe_first(first) && !matches!(last, ' ' | '\t' | ':');
    let mut has_line_break = false;
    let mut prev: Option<char> = None;
    for ch in chars {
        if ch == '\n' && !single_line_only {
            has_line_break = true;
        } else if !is_printable(ch) {
            return None;
        }
        plain = plain && is_plain_safe(ch, prev, inblock);
        prev = Some(ch);
    }
    Some((plain, has_line_break))
}

fn is_printable(ch: char) -> bool {
    let code = ch as u32;
    (0x00020..=0x0007E).contains(&code)
        || ((0x000A1..=0x0D7FF).contains(&code) && code != 0x2028 && code != 0x2029)
        || ((0x0E000..=0x0FFFD).contains(&code) && code != 0xFEFF)
        || (0x10000..=0x10FFFF).contains(&code)
}

fn is_plain_safe_first(ch: char) -> bool {
    is_printable(ch)
        && !matches!(
            ch,
            ' ' | '\t'
                | '-'
                | '?'
                | ':'
                | ','
                | '['
                | ']'
                | '{'
                | '}'
                | '#'
                | '&'
                | '*'
                | '!'
                | '|'
                | '='
                | '>'
                | '\''
                | '"'
                | '%'
                | '@'
                | '`'
        )
}

fn is_plain_safe(ch: char, prev: Option<char>, inblock: bool) -> bool {
    let printable = is_printable(ch);
    let non_space = printable && !matches!(ch, ' ' | '\t');
    let base = printable && (inblock || !matches!(ch, ',' | '[' | ']' | '{' | '}'));
    let prev_ns = prev.is_some_and(|p| is_printable(p) && !matches!(p, ' ' | '\t'));
    (prev_ns && ch == '#') || (base && ch != '#' && (prev != Some(':') || non_space))
}

fn escape_sequence(ch: char) -> Option<&'static str> {
    Some(match ch {
        '\x00' => r"\0",
        '\x07' => r"\a",
        '\x08' => r"\b",
        '\t' => r"\t",
        '\n' => r"\n",
        '\x0B' => r"\v",
        '\x0C' => r"\f",
        '\r' => r"\r",
        '\x1B' => r"\e",
        '"' => r#"\""#,
        '\\' => r"\\",
        '\u{85}' => r"\N",
        '\u{A0}' => r"\_",
        '\u{2028}' => r"\L",
        '\u{2029}' => r"\P",
        _ => return None,
    })
}
