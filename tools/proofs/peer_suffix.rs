#[path = "../../crates/locksmith/src/model/pin/suffix.rs"]
mod production;

/// On valid UTF-8 inputs up to eight bytes, independently match parentheses
/// with a forward stack and compare the actual split, including malformed suffixes.
#[kani::proof]
#[kani::unwind(10)]
fn trailing_peer_group_matches_grammar() {
    let bytes: [u8; 8] = kani::any();
    let len = usize::from(kani::any::<u8>());
    kani::assume(len <= bytes.len());
    let bytes = &bytes[..len];
    let Ok(reference) = std::str::from_utf8(bytes) else {
        return;
    };
    let mut openings = [0; 8];
    let mut depth = 0;
    let mut matched = None;
    for (i, byte) in bytes.iter().copied().enumerate() {
        matched = None;
        match byte {
            b'(' => {
                openings[depth] = i;
                depth += 1;
            }
            b')' if depth != 0 => {
                depth -= 1;
                let start = openings[depth];
                if start != 0 {
                    matched = Some((&reference[..start], &reference[start + 1..i]));
                }
            }
            _ => {}
        }
    }
    assert_eq!(production::trailing_group(reference), matched);
    kani::cover!(reference == "p(a(b)c)", "nested group");
    kani::cover!(reference == "pp(a)(b)", "adjacent groups");
    kani::cover!(reference == "p(a(b)))", "extra closing parenthesis");
    kani::cover!(reference == "é(猫)", "multibyte release and peer names");
}
