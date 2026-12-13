use std::borrow::Cow;

use super::resolves_implicitly;

#[inline]
pub(super) const fn is_reserved_start(b: u8) -> bool {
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

pub(super) fn split_block_key(line: &str) -> Option<(Cow<'_, str>, &str)> {
    if line.starts_with(['\'', '"']) {
        let (key, rest) = parse_quoted(line)?;
        if line.len() - rest.len() > 1024 {
            return None;
        }
        let after = rest.trim_start_matches(' ').strip_prefix(':')?;
        return (after.is_empty() || after.starts_with(' ')).then_some((key, after));
    }
    let (key, tail) = plain_block_key(line)?;
    (!resolves_implicitly(key)).then_some((Cow::Borrowed(key), tail))
}

pub(super) fn plain_block_key(line: &str) -> Option<(&str, &str)> {
    let bytes = line.as_bytes();
    let first = *bytes.first()?;
    if is_reserved_start(first)
        || (matches!(first, b'-' | b':') && bytes.get(1).is_none_or(|b| matches!(b, b' ' | b'\t')))
    {
        return None;
    }
    let mut colon = None;
    for (i, &b) in bytes.iter().enumerate() {
        if matches!(b, b'\t' | b'[' | b']' | b'{' | b'}' | b',')
            || (b == b'#' && bytes[..i].ends_with(b" "))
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
    (!raw_key.is_empty()).then_some((raw_key, &line[colon + 1..]))
}

pub(super) fn parse_quoted(input: &str) -> Option<(Cow<'_, str>, &str)> {
    let mut decoded: Option<String> = None;
    let (tail, rest) = scan_quoted(input, |prefix, escaped| {
        let value = decoded.get_or_insert_with(|| String::with_capacity(prefix.len() + 1));
        value.push_str(prefix);
        value.push(escaped);
    })?;
    let value = match decoded {
        None => Cow::Borrowed(tail),
        Some(mut value) => {
            value.push_str(tail);
            Cow::Owned(value)
        }
    };
    Some((value, rest))
}

/// Emit the raw prefix and decoded character at each escape. Return the final
/// raw segment before the closing quote and the unconsumed document suffix.
pub(super) fn scan_quoted<'a>(
    input: &'a str,
    mut emit: impl FnMut(&'a str, char),
) -> Option<(&'a str, &'a str)> {
    // The line scanner has checked printability; callers dispatch on the opening quote.
    let bytes = input.as_bytes();
    let quote = bytes[0];
    let mut i = 1;
    let mut segment = 1;
    while i < bytes.len() {
        let escaped = match bytes[i] {
            b'\n' => return None, // Multiline scalars require YAML folding.
            byte if byte == quote => {
                if quote == b'\'' && bytes.get(i + 1) == Some(&quote) {
                    '\''
                } else {
                    return Some((&input[segment..i], &input[i + 1..]));
                }
            }
            b'\\' if quote == b'"' => match *bytes.get(i + 1)? {
                b'"' => '"',
                b'\\' => '\\',
                b'/' => '/',
                b'b' => '\x08',
                b'f' => '\x0c',
                b'n' => '\n',
                b'r' => '\r',
                b't' => '\t',
                _ => return None,
            },
            _ => {
                i += 1;
                continue;
            }
        };
        emit(&input[segment..i], escaped);
        i += 2;
        segment = i;
    }
    None
}

pub(super) struct Flow<'a> {
    pub(super) src: &'a str,
    pub(super) bytes: &'a [u8],
    pub(super) pos: usize,
}

impl<'a> Flow<'a> {
    pub(super) fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }
    #[inline]
    pub(super) fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }
    #[inline]
    pub(super) fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }
    pub(super) fn plain_token(&mut self) -> Option<&'a str> {
        let start = self.pos;
        while let Some(b) = self.peek() {
            if matches!(b, b',' | b']' | b'}') {
                break;
            }
            // The scalar classifier handles colons in the complete token.
            if matches!(b, b'\n' | b'\t' | b'[' | b'{')
                || (b == b'#'
                    && self.bytes[start..self.pos]
                        .last()
                        .is_none_or(|&previous| previous == b' '))
            {
                return None;
            }
            self.pos += 1;
        }
        let raw = self.src[start..self.pos].trim_end_matches(' ');
        (!raw.is_empty()).then_some(raw)
    }
}
