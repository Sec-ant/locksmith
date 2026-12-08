#[path = "../../crates/locksmith/src/yaml/format/implicit.rs"]
mod implicit;
use self::implicit::resolves_implicitly;
#[path = "../../crates/locksmith/src/yaml/fast/tokens.rs"]
mod tokens;

/// Every valid UTF-8 prefix of up to four arbitrary bytes. A plain mapping key
/// ends at its separator and cannot include an unquoted YAML comment.
#[kani::proof]
#[kani::unwind(6)]
fn block_key_preserves_utf8_boundaries() {
    let bytes: [u8; 4] = kani::any();
    let len = usize::from(kani::any::<u8>());
    kani::assume(len <= bytes.len());
    let Ok(line) = std::str::from_utf8(&bytes[..len]) else {
        return;
    };
    if let Some((key, rest)) = tokens::plain_block_key(line) {
        let end = line.len() - rest.len();
        assert_eq!(line.as_bytes()[end - 1], b':');
        assert_eq!(&line[end..], rest);
        assert_eq!(key, line[..end - 1].trim_end_matches(' '));
        assert!(!key.as_bytes().windows(2).any(|pair| pair == b" #"));
        kani::cover!(key == "猫", "three-byte plain key");
        kani::cover!(line == "a: x", "nonempty value");
    } else {
        kani::cover!(line == "a #:", "colon inside a comment");
    }
}

/// Every valid UTF-8 input up to four bytes with a single or double opening
/// quote. At this bound the body can contain any supported two-byte escape,
/// an ordinary ASCII pair, or a two-byte Unicode character.
fn check_quoted<const QUOTE: u8>() {
    let quote = QUOTE;
    let bytes = [quote, kani::any(), kani::any(), kani::any()];
    let len = usize::from(kani::any::<u8>());
    kani::assume((1..=4).contains(&len));
    let Ok(input) = std::str::from_utf8(&bytes[..len]) else {
        return;
    };
    let mut emitted = None;
    let parsed = tokens::scan_quoted(input, |prefix, ch| {
        // Four bytes cannot contain two complete two-byte escapes after an opener.
        assert!(emitted.replace((prefix, ch)).is_none());
    });
    if let Some((tail, rest)) = parsed {
        let end = len - rest.len();
        assert_eq!(bytes[end - 1], quote);
        assert_eq!(&input[end..], rest);
        if let Some((prefix, ch)) = emitted {
            assert_eq!((prefix, tail, rest), ("", "", ""));
            assert_eq!(len, 4);
            assert_eq!(Some(ch), decoded_escape(quote, bytes[1], bytes[2]));
        } else {
            assert_eq!(tail, &input[1..end - 1]);
        }
        kani::cover!(
            len == 4 && bytes == [quote, 0xc3, 0xa9, quote],
            "quoted UTF-8"
        );
        let escape = if quote == b'\'' {
            [quote; 4]
        } else {
            [quote, b'\\', b'n', quote]
        };
        kani::cover!(len == 4 && bytes == escape, "decoded escape");
    } else {
        kani::cover!(len == 2 && bytes[1] == b'\\', "unterminated scalar");
    }
    if len >= 2 && bytes[len - 1] == quote {
        let body = &input[1..len - 1];
        let plain = body.bytes().all(|b| {
            (b == b'\t' || (b' '..=b'~').contains(&b))
                && b != quote
                && (quote == b'\'' || b != b'\\')
        });
        if plain {
            assert!(emitted.is_none());
            assert_eq!(parsed, Some((body, "")));
            kani::cover!(body == "\t", "literal tab");
        }
    }
    if len == 4 && bytes[0] == bytes[3] {
        if let Some(ch) = decoded_escape(quote, bytes[1], bytes[2]) {
            assert_eq!(emitted, Some(("", ch)));
            assert_eq!(parsed, Some(("", "")));
        }
    }
}

fn decoded_escape(quote: u8, first: u8, second: u8) -> Option<char> {
    match (quote, first, second) {
        (b'\'', b'\'', b'\'') => Some('\''),
        (b'"', b'\\', b'"') => Some('"'),
        (b'"', b'\\', b'\\') => Some('\\'),
        (b'"', b'\\', b'/') => Some('/'),
        (b'"', b'\\', b'b') => Some('\x08'),
        (b'"', b'\\', b'f') => Some('\x0c'),
        (b'"', b'\\', b'n') => Some('\n'),
        (b'"', b'\\', b'r') => Some('\r'),
        (b'"', b'\\', b't') => Some('\t'),
        _ => None,
    }
}

#[kani::proof]
#[kani::unwind(5)]
fn quoted_scalars_single() {
    check_quoted::<b'\''>();
}

#[kani::proof]
#[kani::unwind(5)]
fn quoted_scalars_double() {
    check_quoted::<b'"'>();
}

/// All valid UTF-8 inputs of up to four bytes, starting at a flow value.
/// A successful scan stops at a collection delimiter or the end and returns
/// the same UTF-8 slice with only trailing ASCII spaces removed.
#[kani::proof]
#[kani::unwind(6)]
fn flow_values_stop_at_utf8_boundaries() {
    let bytes: [u8; 4] = kani::any();
    let len = usize::from(kani::any::<u8>());
    kani::assume(len <= bytes.len());
    let Ok(input) = std::str::from_utf8(&bytes[..len]) else {
        return;
    };
    let mut cursor = tokens::Flow::new(input);
    if let Some(value) = cursor.plain_token() {
        let rest = cursor.rest();
        assert!(
            !value
                .as_bytes()
                .iter()
                .any(|b| matches!(b, b',' | b']' | b'}'))
        );
        assert!(rest.is_empty() || rest.starts_with([',', ']', '}']));
        assert_eq!(
            value,
            input[..input.len() - rest.len()].trim_end_matches(' ')
        );
        kani::cover!(
            value == "猫" && rest == ",",
            "three-byte value before separator"
        );
    } else {
        kani::cover!(input == "é #", "comment after Unicode value");
    }
}

/// The final byte determines whether each whole spelling is loaded as a
/// number or date. A nonnumeric suffix must remain part of a string.
fn digit_or_suffix() -> u8 {
    let byte: u8 = kani::any();
    kani::assume(byte.is_ascii_digit() || byte == b'x');
    byte
}

fn check_typed_spelling(bytes: &[u8], final_byte: u8) {
    let typed = final_byte.is_ascii_digit();
    assert_eq!(resolves_implicitly(crate::ascii(bytes)), typed);
    kani::cover!(typed, "implicit scalar");
    kani::cover!(!typed, "string scalar");
}

#[kani::proof]
#[kani::unwind(6)]
fn implicit_exponent() {
    let d = digit_or_suffix();
    check_typed_spelling(&[b'-', b'1', b'e', b'+', d], d);
}

#[kani::proof]
#[kani::unwind(6)]
fn implicit_hex() {
    let d = digit_or_suffix();
    check_typed_spelling(&[b'0', b'x', b'F', d], d);
}

#[kani::proof]
#[kani::unwind(6)]
fn implicit_date() {
    let d = digit_or_suffix();
    check_typed_spelling(
        &[b'2', b'0', b'2', b'4', b'-', b'1', b'2', b'-', b'1', d],
        d,
    );
}
