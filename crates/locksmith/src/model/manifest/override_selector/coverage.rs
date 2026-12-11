//! Strict selector containment compares unions of release intervals and
//! prerelease intervals for explicitly admitted version cores.
use super::{Comparator, ComparatorSets, Operator, VersionCore, core};
use node_semver::Identifier;
use std::collections::{BTreeMap, BTreeSet};

type ReleasePoint = (u64, u64, u128);
type PrePoint = Vec<Identifier>;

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
    pub(super) fn new(sets: &ComparatorSets) -> Self {
        let mut releases = Vec::new();
        let mut prereleases: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for set in sets {
            let bounds: Vec<_> = set.iter().flatten().collect();
            if let Some(interval) = release_interval(&bounds) {
                releases.push(interval);
            }
            let admitted: BTreeSet<_> = bounds
                .iter()
                .filter(|c| !c.version.pre_release.is_empty())
                .map(|c| core(&c.version))
                .collect();
            for tuple in admitted {
                if let Some(interval) = prerelease_interval(tuple, &bounds) {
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

fn prerelease_interval(tuple: VersionCore, bounds: &[&Comparator]) -> Option<Interval<PrePoint>> {
    use std::cmp::Ordering;
    let mut result = Interval {
        low: vec![Identifier::Numeric(0)],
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
            .map(|part| {
                if (part == "0" || !part.starts_with('0'))
                    && let Ok(n) = part.parse::<u64>()
                {
                    Identifier::Numeric(n)
                } else {
                    Identifier::AlphaNumeric(part.to_owned())
                }
            })
            .collect();
        let mut next = point.clone();
        next.push(Identifier::Numeric(0));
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
        Coverage::new(&NpmRange::parse(text).unwrap().parsed)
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
        ] {
            assert_eq!(
                coverage(dom).covers(&coverage(sub)),
                expected,
                "{sub} ⊆ {dom}"
            );
        }
    }
}
