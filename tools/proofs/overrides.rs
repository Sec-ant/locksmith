#[path = "../../crates/locksmith/src/model/pin/selectors.rs"]
mod production;

/// The first non-leading at-sign separates a package name (possibly scoped)
/// from its range. Compare the production byte scan with Unicode characters.
#[kani::proof]
#[kani::unwind(6)]
fn package_name_and_range_preserve_utf8() {
    let bytes: [u8; 4] = kani::any();
    let len = usize::from(kani::any::<u8>());
    kani::assume(len <= bytes.len());
    let Ok(rule) = std::str::from_utf8(&bytes[..len]) else {
        return;
    };
    let (name, range) = production::selector(rule);
    let separator = rule.char_indices().skip(1).find(|(_, ch)| *ch == '@');
    let expected = separator.map_or((rule, None), |(at, _)| (&rule[..at], Some(&rule[at + 1..])));
    assert_eq!((name, range), expected);
    kani::cover!(rule == "@a@1", "scoped name with range");
    kani::cover!(rule == "é@1", "Unicode name with range");
    kani::cover!(rule == "@a", "leading at-sign");
}
