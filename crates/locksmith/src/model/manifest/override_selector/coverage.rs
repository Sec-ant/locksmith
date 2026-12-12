//! Strict selector containment compares unions of release intervals and
//! prerelease intervals for explicitly admitted version cores.
use super::{Comparator, ComparatorSets, Operator, VersionCore, core};
use std::{cmp::Ordering, collections::BTreeMap};

type ReleasePoint = (u64, u64, u128);
type PrePoint = Vec<PreIdentifier>;

/// The JS backport compares digit strings as Number (IEEE-754), while
/// native pnpm's subset implementation parses u64 and otherwise treats a
/// segment as alphanumeric. Keep each runner's actual ordering, including
/// numeric-before-alphanumeric and the distinct overflow boundary.
#[derive(Clone, Copy)]
pub(super) enum IdentifierPolicy {
    Js,
    Native,
}

#[derive(Clone, Eq, PartialEq, Ord, PartialOrd)]
enum PreIdentifier {
    /// Native integers or positive IEEE-754 bit patterns under one policy.
    Numeric(u64),
    AlphaNumeric(String),
}

impl PreIdentifier {
    fn parse(part: &str, policy: IdentifierPolicy) -> Self {
        if !part.is_empty()
            && (part == "0" || !part.starts_with('0'))
            && part.bytes().all(|b| b.is_ascii_digit())
        {
            match policy {
                IdentifierPolicy::Native => {
                    if let Ok(n) = part.parse::<u64>() {
                        return Self::Numeric(n);
                    }
                }
                IdentifierPolicy::Js => {
                    return Self::Numeric(
                        part.parse::<f64>()
                            .expect("validated decimal digits")
                            .to_bits(),
                    );
                }
            }
        }
        Self::AlphaNumeric(part.to_owned())
    }
}

#[derive(Clone)]
struct Interval<P> {
    low: P,
    high: Option<P>,
}

impl<P: Ord> Interval<P> {
    fn lower(&mut self, point: P) {
        if point > self.low {
            self.low = point;
        }
    }

    fn upper(&mut self, point: P) {
        if self.high.as_ref().is_none_or(|old| point < *old) {
            self.high = Some(point);
        }
    }

    fn nonempty(&self) -> bool {
        self.high.as_ref().is_none_or(|high| self.low < *high)
    }
}

fn coalesce<P: Ord>(mut intervals: Vec<Interval<P>>) -> Vec<Interval<P>> {
    intervals.sort_unstable_by(|a, b| a.low.cmp(&b.low));
    let mut merged: Vec<Interval<P>> = Vec::new();
    for interval in intervals.into_iter().filter(Interval::nonempty) {
        if let Some(last) = merged.last_mut()
            && last.high.as_ref().is_none_or(|high| interval.low <= *high)
        {
            last.high = match (last.high.take(), interval.high) {
                (Some(a), Some(b)) => Some(a.max(b)),
                _ => None,
            };
        } else {
            merged.push(interval);
        }
    }
    merged
}

fn contains<P: Ord>(dom: &[Interval<P>], sub: &[Interval<P>]) -> bool {
    let mut cursor = 0;
    for interval in sub {
        while dom
            .get(cursor)
            .is_some_and(|d| d.high.as_ref().is_some_and(|high| *high <= interval.low))
        {
            cursor += 1;
        }
        let Some(d) = dom.get(cursor) else {
            return false;
        };
        if d.low > interval.low
            || d.high
                .as_ref()
                .is_some_and(|high| interval.high.as_ref().is_none_or(|end| end > high))
        {
            return false;
        }
    }
    true
}

pub(super) struct Coverage {
    releases: Vec<Interval<ReleasePoint>>,
    prereleases: BTreeMap<VersionCore, Vec<Interval<PrePoint>>>,
}

impl Coverage {
    pub(super) fn new(sets: &ComparatorSets, policy: IdentifierPolicy) -> Self {
        let mut releases = Vec::new();
        let mut prereleases: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for set in sets {
            let bounds: Vec<_> = set.iter().flatten().collect();
            if let Some(interval) = release_interval(&bounds) {
                releases.push(interval);
            }
            // Core constraints are independent of prerelease identifiers.
            // Summarize them once, then examine only bounds at each admitted
            // core. The interval evaluator retains the identifier policy.
            let mut by_core: BTreeMap<_, Vec<_>> = BTreeMap::new();
            let mut lower = None;
            let mut upper = None;
            let mut impossible = false;
            for bound in &bounds {
                let tuple = core(&bound.version);
                let pre = !bound.version.pre_release.is_empty();
                if pre {
                    by_core.entry(tuple).or_default().push(*bound);
                }
                match bound.operator {
                    Operator::Equal if !pre => {
                        impossible = true;
                        break;
                    }
                    Operator::Equal | Operator::Greater | Operator::GreaterEqual => {
                        let limit = (tuple, !pre);
                        lower =
                            Some(lower.map_or(limit, |old: (VersionCore, bool)| old.max(limit)));
                    }
                    _ => {}
                }
                if matches!(
                    bound.operator,
                    Operator::Equal | Operator::Less | Operator::LessEqual
                ) {
                    upper = Some(upper.map_or(tuple, |old: VersionCore| old.min(tuple)));
                }
            }
            if impossible {
                continue;
            }
            for (tuple, local) in by_core {
                if lower.is_some_and(|limit| (tuple, false) < limit)
                    || upper.is_some_and(|limit| tuple > limit)
                {
                    continue;
                }
                if let Some(interval) = prerelease_interval(tuple, &local, policy) {
                    prereleases.entry(tuple).or_default().push(interval);
                }
            }
        }
        Self {
            releases: coalesce(releases),
            prereleases: prereleases
                .into_iter()
                .map(|(tuple, ranges)| (tuple, coalesce(ranges)))
                .collect(),
        }
    }

    pub(super) fn covers(&self, sub: &Self) -> bool {
        contains(&self.releases, &sub.releases)
            && sub.prereleases.iter().all(|(tuple, ranges)| {
                self.prereleases
                    .get(tuple)
                    .is_some_and(|dom| contains(dom, ranges))
            })
    }
}

fn release_interval(bounds: &[&Comparator]) -> Option<Interval<ReleasePoint>> {
    let mut result = Interval {
        low: (0, 0, 0),
        high: None,
    };
    for bound in bounds {
        let (major, minor, patch) = core(&bound.version);
        let point = (major, minor, u128::from(patch));
        let next = (major, minor, u128::from(patch) + 1);
        let pre = !bound.version.pre_release.is_empty();
        match bound.operator {
            Operator::Equal if pre => return None,
            Operator::Equal => {
                result.lower(point);
                result.upper(next);
            }
            Operator::Greater => result.lower(if pre { point } else { next }),
            Operator::GreaterEqual => result.lower(point),
            Operator::Less => result.upper(point),
            Operator::LessEqual => result.upper(if pre { point } else { next }),
        }
    }
    result.nonempty().then_some(result)
}

fn prerelease_interval(
    tuple: VersionCore,
    bounds: &[&Comparator],
    policy: IdentifierPolicy,
) -> Option<Interval<PrePoint>> {
    let mut result = Interval {
        low: vec![PreIdentifier::parse("0", policy)],
        high: None,
    };
    for bound in bounds {
        let compared = tuple.cmp(&core(&bound.version));
        // An ordinary release is greater than every prerelease at its core.
        let compared = if compared == Ordering::Equal && bound.version.pre_release.is_empty() {
            Ordering::Less
        } else {
            compared
        };
        if compared != Ordering::Equal {
            let satisfied = match bound.operator {
                Operator::Equal => false,
                Operator::Greater | Operator::GreaterEqual => compared == Ordering::Greater,
                Operator::Less | Operator::LessEqual => compared == Ordering::Less,
            };
            if !satisfied {
                return None;
            }
            continue;
        }
        let point: Vec<_> = bound
            .version
            .pre_release
            .to_string()
            .split('.')
            .map(|part| PreIdentifier::parse(part, policy))
            .collect();
        let mut next = point.clone();
        next.push(PreIdentifier::parse("0", policy));
        match bound.operator {
            Operator::Equal => {
                result.lower(point);
                result.upper(next);
            }
            Operator::Greater => result.lower(next),
            Operator::GreaterEqual => result.lower(point),
            Operator::Less => result.upper(point),
            Operator::LessEqual => result.upper(next),
        }
    }
    result.nonempty().then_some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::manifest::override_selector::NpmRange;

    fn coverage(text: &str) -> Coverage {
        Coverage::new(&NpmRange::parse(text).unwrap().parsed, IdentifierPolicy::Js)
    }

    proptest::proptest! {
        #[test]
        fn summarized_prerelease_bounds_equal_full_conjunction(
            sets in proptest::collection::vec(proptest::collection::vec(
                (0usize..5, 0usize..4, 0usize..4), 1..14), 1..5)
        ) {
            let ops = ["", ">", ">=", "<", "<="];
            let pre = ["", "-alpha", "-alpha.1", "-beta"];
            let text = sets.iter().map(|set| set.iter().map(|(op, patch, suffix)| {
                format!("{}1.2.{}{}", ops[*op], patch, pre[*suffix])
            }).collect::<Vec<_>>().join(" ")).collect::<Vec<_>>().join(" || ");
            let parsed = NpmRange::parse(&text).unwrap();
            for policy in [IdentifierPolicy::Js, IdentifierPolicy::Native] {
                let actual = Coverage::new(&parsed.parsed, policy);
                let mut releases = Vec::new();
                let mut prereleases: BTreeMap<_, Vec<_>> = BTreeMap::new();
                for set in &parsed.parsed {
                    let bounds: Vec<_> = set.iter().flatten().collect();
                    releases.extend(release_interval(&bounds));
                    let admitted: std::collections::BTreeSet<_> = bounds.iter().filter(|bound| !bound.version.pre_release.is_empty()).map(|bound| core(&bound.version)).collect();
                    for tuple in admitted {
                        if let Some(interval) = prerelease_interval(tuple, &bounds, policy) {
                            prereleases.entry(tuple).or_default().push(interval);
                        }
                    }
                }
                let oracle = Coverage { releases: coalesce(releases), prereleases: prereleases.into_iter().map(|(core, ranges)| (core, coalesce(ranges))).collect() };
                proptest::prop_assert!(actual.covers(&oracle) && oracle.covers(&actual), "{}", text);
            }
        }
    }

    #[test]
    fn intersecting_bounds_never_widen_an_interval() {
        let mut interval = Interval {
            low: 2,
            high: Some(8),
        };
        for (lower, upper, expected) in [(1, 9, (2, 8)), (3, 7, (3, 7)), (0, 10, (3, 7))] {
            interval.lower(lower);
            interval.upper(upper);
            assert_eq!((interval.low, interval.high.unwrap()), expected);
        }
    }

    #[test]
    fn arbitrary_unions_of_exact_releases_have_set_containment() {
        let sets: Vec<_> = (0_u32..64)
            .map(|mask| {
                let text = (0..6)
                    .filter(|n| mask & (1 << n) != 0)
                    .map(|patch| format!("1.2.{patch}"))
                    .collect::<Vec<_>>()
                    .join(" || ");
                coverage(if text.is_empty() { "<0.0.0-0" } else { &text })
            })
            .collect();
        for (dom, broad) in sets.iter().enumerate() {
            for (sub, narrow) in sets.iter().enumerate() {
                assert_eq!(broad.covers(narrow), sub & !dom == 0);
            }
        }
    }

    #[test]
    fn containment_respects_discrete_boundaries_and_prerelease_admission() {
        for (dom, sub, expected) in [
            ("1.x || 2.x", ">=1 <3", true),
            ("1.x || 3.x", ">=1 <3", false),
            (">=1.0.0 <=1.0.1", "1.0.0 || 1.0.1", true),
            ("1.0.0 || 1.0.1", ">=1.0.0 <=1.0.1", true),
            ("^1.0.0", "^1.0.0-alpha", false),
            ("^1.0.0-alpha", "~1.0.0-alpha", true),
            ("*", "1.0.0-alpha.1", false),
            ("1.0.0-alpha.1", "1.0.0-alpha.1", true),
            (">=1.0.0-alpha <1.0.0", "1.0.0-alpha.1", true),
            ("<1.0.0", ">=1.0.0-alpha <1.0.0", false),
            ("<1.0.0", ">2.0.0 <1.0.0", true),
            ("^1", "^2", false),
            (">=1 || >=2", ">=1.5", true),
            (">=1 >=0 <3 <4", ">=1 <3", true),
            (">1.0.0-alpha <=1.0.0-alpha.0", "1.0.0-alpha.0", true),
            ("1.0.0-alpha.0", ">1.0.0-alpha <=1.0.0-alpha.0", true),
            ("^1", "1.0.0-alpha 2.0.0-alpha", true),
            ("^1", ">=1.0.0-alpha >=2.0.0-alpha <2", true),
            (
                ">=1.0.0-18446744073709551616 <1.0.0",
                ">=1.0.0-0a <1.0.0",
                true,
            ),
            (
                ">=1.0.0-0a <1.0.0",
                ">=1.0.0-18446744073709551616 <1.0.0",
                false,
            ),
            (
                ">=1.0.0-99999999999999999999 <1.0.0",
                ">=1.0.0-100000000000000000000 <1.0.0",
                true,
            ),
        ] {
            assert_eq!(
                coverage(dom).covers(&coverage(sub)),
                expected,
                "{sub} ⊆ {dom}"
            );
        }
    }

    #[test]
    fn prerelease_overflow_matches_each_runners_identifier_domain() {
        let large = ">=1.0.0-18446744073709551616 <1.0.0";
        let alpha = ">=1.0.0-0a <1.0.0";
        let parsed =
            |text: &str, policy| Coverage::new(&NpmRange::parse(text).unwrap().parsed, policy);
        assert!(parsed(large, IdentifierPolicy::Js).covers(&parsed(alpha, IdentifierPolicy::Js)));
        assert!(!parsed(alpha, IdentifierPolicy::Js).covers(&parsed(large, IdentifierPolicy::Js)));
        assert!(
            parsed(alpha, IdentifierPolicy::Native)
                .covers(&parsed(large, IdentifierPolicy::Native))
        );
        assert!(
            !parsed(large, IdentifierPolicy::Native)
                .covers(&parsed(alpha, IdentifierPolicy::Native))
        );
        let lower = ">=1.0.0-99999999999999999999 <1.0.0";
        let higher = ">=1.0.0-100000000000000000000 <1.0.0";
        assert!(parsed(lower, IdentifierPolicy::Js).covers(&parsed(higher, IdentifierPolicy::Js)));
        assert!(parsed(higher, IdentifierPolicy::Js).covers(&parsed(lower, IdentifierPolicy::Js)));
    }
}
