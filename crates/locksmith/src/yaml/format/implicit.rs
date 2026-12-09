/// Whether a plain scalar would be reinterpreted as a non-string type and so
/// must be quoted (YAML default schema: null, bool, int, float, timestamp, merge).
pub(in crate::yaml) fn resolves_implicitly(string: &str) -> bool {
    matches!(
        string,
        "~" | "null"
            | "Null"
            | "NULL"
            | "true"
            | "True"
            | "TRUE"
            | "false"
            | "False"
            | "FALSE"
            | "<<"
    ) || resolves_int(string)
        || resolves_float(string)
        || resolves_timestamp(string)
}

fn resolves_int(string: &str) -> bool {
    let bytes = string.strip_prefix(['-', '+']).unwrap_or(string).as_bytes();
    let Some(&first) = bytes.first() else {
        return false;
    };
    if first == b'0' {
        if bytes.len() == 1 {
            return true;
        }
        return match bytes[1] {
            b'b' | b'B' => digits_match(&bytes[2..], |b| matches!(b, b'0' | b'1')),
            b'x' | b'X' => digits_match(&bytes[2..], |b| b.is_ascii_hexdigit()),
            b'o' | b'O' => digits_match(&bytes[2..], |b| matches!(b, b'0'..=b'7')),
            b'_' => false,
            _ => digits_match(&bytes[1..], |b| b.is_ascii_digit()),
        };
    }
    first != b'_' && digits_match(bytes, |b| b.is_ascii_digit())
}

fn digits_match(bytes: &[u8], predicate: impl Fn(u8) -> bool) -> bool {
    let mut has_digits = false;
    for &byte in bytes {
        if byte == b'_' {
            continue;
        }
        if !predicate(byte) {
            return false;
        }
        has_digits = true;
    }
    has_digits && bytes.last() != Some(&b'_')
}

fn resolves_float(string: &str) -> bool {
    if string.ends_with('_') {
        return false;
    }
    let unsigned = string.strip_prefix(['-', '+']).unwrap_or(string);
    if matches!(
        unsigned,
        ".inf" | ".Inf" | ".INF" | ".nan" | ".NaN" | ".NAN"
    ) {
        return true;
    }
    let rest = if let Some(after_dot) = unsigned.strip_prefix('.') {
        let len = after_dot
            .bytes()
            .take_while(|b| b.is_ascii_digit() || *b == b'_')
            .count();
        if len == 0 {
            return false;
        }
        &after_dot[len..]
    } else if unsigned.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        let int_len = unsigned
            .bytes()
            .take_while(|b| b.is_ascii_digit() || *b == b'_')
            .count();
        let after_int = &unsigned[int_len..];
        if let Some(after_dot) = after_int.strip_prefix('.') {
            let frac_len = after_dot
                .bytes()
                .take_while(|b| b.is_ascii_digit() || *b == b'_')
                .count();
            &after_dot[frac_len..]
        } else {
            after_int
        }
    } else {
        return false;
    };
    if rest.is_empty() {
        return true;
    }
    let Some(exp) = rest.strip_prefix(['e', 'E']) else {
        return false;
    };
    let exp = exp.strip_prefix(['-', '+']).unwrap_or(exp);
    !exp.is_empty() && exp.bytes().all(|b| b.is_ascii_digit())
}

fn resolves_timestamp(string: &str) -> bool {
    let b = string.as_bytes();
    if b.len() == 10
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
    {
        return true;
    }
    let mut cur = b;
    let eat = |s: &mut &[u8], expected: u8| -> bool {
        if s.first() == Some(&expected) {
            *s = &s[1..];
            true
        } else {
            false
        }
    };
    let digits = |s: &mut &[u8], min: usize, max: usize| -> bool {
        let n = s
            .iter()
            .take(max)
            .take_while(|c| c.is_ascii_digit())
            .count();
        *s = &s[n..];
        n >= min
    };
    let skip_ws = |s: &mut &[u8]| {
        let n = s.iter().take_while(|c| matches!(c, b' ' | b'\t')).count();
        *s = &s[n..];
    };
    if !(digits(&mut cur, 4, 4)
        && eat(&mut cur, b'-')
        && digits(&mut cur, 1, 2)
        && eat(&mut cur, b'-')
        && digits(&mut cur, 1, 2))
    {
        return false;
    }
    match cur.first() {
        Some(b'T' | b't') => cur = &cur[1..],
        Some(b' ' | b'\t') => skip_ws(&mut cur),
        _ => return false,
    }
    if !(digits(&mut cur, 1, 2)
        && eat(&mut cur, b':')
        && digits(&mut cur, 2, 2)
        && eat(&mut cur, b':')
        && digits(&mut cur, 2, 2))
    {
        return false;
    }
    if eat(&mut cur, b'.') {
        digits(&mut cur, 0, usize::MAX);
    }
    skip_ws(&mut cur);
    match cur.first() {
        None => true,
        Some(b'Z') => cur.len() == 1,
        Some(b'-' | b'+') => {
            cur = &cur[1..];
            digits(&mut cur, 1, 2)
                && (!eat(&mut cur, b':') || digits(&mut cur, 2, 2))
                && cur.is_empty()
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::resolves_implicitly;

    #[test]
    fn implicit_scalar_spellings_require_a_valid_final_digit() {
        for prefix in ["-1e+", "0xF", "2024-12-1"] {
            for suffix in '0'..='9' {
                let spelling = format!("{prefix}{suffix}");
                assert!(resolves_implicitly(&spelling), "{spelling}");
            }
            let spelling = format!("{prefix}x");
            assert!(!resolves_implicitly(&spelling), "{spelling}");
        }
    }
}
