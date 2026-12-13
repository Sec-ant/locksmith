/// Split the last balanced parenthesized group, including nested peer contexts.
pub(super) fn trailing_group(reference: &str) -> Option<(&str, &str)> {
    let before_close = reference.strip_suffix(')')?;
    let mut depth = 1;
    for (i, byte) in before_close.bytes().enumerate().rev() {
        match byte {
            b')' => depth += 1,
            b'(' => {
                depth -= 1;
                if depth == 0 {
                    return (i > 0).then(|| (&reference[..i], &before_close[i + 1..]));
                }
            }
            _ => {}
        }
    }
    None
}
