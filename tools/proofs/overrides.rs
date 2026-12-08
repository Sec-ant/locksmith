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

#[kani::proof]
#[kani::unwind(12)]
fn tight_comparators_remain_in_the_scoped_range() {
    let check = |rule: &str, range: &str| {
        let actual = production::split_override(rule, |_| {
            panic!("tight comparator requested a semver probe")
        });
        assert_eq!(actual, (Some("p"), "@s/a", Some(range)));
    };
    if kani::any() {
        check("p>@s/a@~>1", "~>1");
        kani::cover!(true, "tilde comparator");
    } else {
        check("p>@s/a@>=1", ">=1");
        kani::cover!(true, "inclusive bound");
    }
}

/// At an ambiguous space-delimited operator after a parent range, the same
/// rule must take either interpretation depending on the upstream decision.
#[kani::proof]
#[kani::unwind(7)]
fn spaced_override_disambiguates_semver() {
    let rule = "p@1 >x";
    let comparator = kani::any();
    let actual = production::split_override(rule, |after| {
        assert_eq!(after, "x");
        comparator
    });
    let expected = if comparator {
        (None, "p", Some("1 >x"))
    } else {
        (Some("p@1"), "x", None)
    };
    assert_eq!(actual, expected);
    kani::cover!(comparator, "semver comparison");
    kani::cover!(!comparator, "parent separator");
}
