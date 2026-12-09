pub(crate) fn selector(value: &str) -> (&str, Option<&str>) {
    value
        .bytes()
        .enumerate()
        .skip(1)
        .find(|(_, c)| *c == b'@')
        .map_or((value, None), |(i, _)| (&value[..i], Some(&value[i + 1..])))
}

pub(crate) fn split_override(
    rule: &str,
    is_comparator: impl Fn(&str) -> bool,
) -> (Option<&str>, &str, Option<&str>) {
    // nodejs-semver uses JavaScript's whitespace definition.
    let whitespace = |c: char| (c.is_whitespace() && c != '\u{0085}') || c == '\u{feff}';
    let mut delimiter: Option<std::ops::Range<usize>> = None;
    for (start, operator) in rule.match_indices('>') {
        let (before, tail) = rule.split_at(start);
        let Some(prev) = before.chars().next_back() else {
            continue;
        };
        if tail.starts_with(">=") {
            continue;
        }
        let end = start + operator.len();
        let segment_start = delimiter.as_ref().map_or(0, |span| span.end);
        let segment = || before[segment_start..].trim_matches(whitespace);
        if !whitespace(prev) {
            let tilde_range = prev == '~' && selector(segment()).1.is_some();
            if !matches!(prev, '|' | '@' | ',') && !tilde_range {
                delimiter = Some(start..end);
            }
            continue;
        }
        let before = before.trim_end_matches(whitespace);
        let after = rule[end..].trim_start_matches(whitespace);
        if before.is_empty()
            || after.is_empty()
            || before.ends_with(['|', '@', ','])
            || after.starts_with('=')
        {
            continue;
        }
        // Only treat `> <after>` as a semver comparator when the active package
        // segment since the previous parent delimiter has an `@<range>` and
        // `><after>` parses as a semver range.
        if selector(segment()).1.is_some() && is_comparator(after) {
            continue;
        }
        delimiter = Some(start..end);
    }
    let (parent, target) = delimiter.map_or((None, rule), |span| {
        (
            Some(rule[..span.start].trim_end_matches(whitespace)),
            rule[span.end..].trim_start_matches(whitespace),
        )
    });
    let (name, range) = selector(target);
    (parent, name, range)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::split_override;

    #[test]
    fn comparator_disambiguation_respects_scoped_ranges_and_probe() {
        for (rule, comparator, expected, expected_probes) in [
            ("p>@s/a@~>1", false, (Some("p"), "@s/a", Some("~>1")), 0),
            ("p>@s/a@>=1", false, (Some("p"), "@s/a", Some(">=1")), 0),
            ("p@1 >x", true, (None, "p", Some("1 >x")), 1),
            ("p@1 >x", false, (Some("p@1"), "x", None), 1),
        ] {
            let probes = Cell::new(0);
            let actual = split_override(rule, |after| {
                assert_eq!(after, "x");
                probes.set(probes.get() + 1);
                comparator
            });
            assert_eq!(actual, expected, "{rule}");
            assert_eq!(probes.get(), expected_probes, "{rule}");
        }
    }
}
