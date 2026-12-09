use super::{WorkspaceConfig, intersects, pin};
use std::cell::OnceCell;

pub(super) fn npm_range_grammar(config: &WorkspaceConfig) -> bool {
    config
        .pnpm_version
        .as_ref()
        .is_some_and(|v| matches!(v.major(), 9..=11))
}

/// Parsed once for all selectors competing for the same declaration. npm's
/// intersection with an exact stable release is equivalent to membership.
#[derive(Default)]
pub(super) struct DeclarationRange {
    version: OnceCell<Option<js_semver::Version>>,
    npm: OnceCell<Option<NpmRange>>,
}

pub(super) struct OverrideRange<'a> {
    text: &'a str,
    npm_grammar: bool,
    npm: Option<NpmRange>,
}

impl PartialEq for OverrideRange<'_> {
    fn eq(&self, other: &Self) -> bool {
        // Even exact selectors can intersect a runner-specific declaration
        // differently, so the source declaration grammar is part of identity.
        self.text == other.text && self.npm_grammar == other.npm_grammar
    }
}

impl<'a> OverrideRange<'a> {
    pub(super) fn new(text: &'a str, config: &WorkspaceConfig) -> Self {
        let npm_grammar = npm_range_grammar(config);
        let npm = if npm_grammar {
            NpmRange::parse(text)
        } else {
            None
        };
        Self {
            text,
            npm_grammar,
            npm,
        }
    }

    pub(super) fn intersects(&self, declaration: &str, parsed: &DeclarationRange) -> bool {
        if !self.npm_grammar {
            return intersects(Some(self.text), declaration);
        }
        if self.text.is_empty() || self.text == declaration {
            return true;
        }
        let Some(range) = &self.npm else {
            return false;
        };
        if let Some(version) = parsed.version.get_or_init(|| {
            js_semver::Version::parse(declaration)
                .ok()
                .filter(|v| v.pre_release.is_empty())
        }) {
            return range.satisfies(version);
        }
        parsed
            .npm
            .get_or_init(|| NpmRange::parse(declaration))
            .as_ref()
            .is_some_and(|other| npm_intersects(range, other))
    }

    /// Use the same grammar for applicability and ranking. Keep the
    /// asymmetric treatment of an unconditional selector used by pnpm.
    pub(super) fn intersects_selector(&self, other: Option<&Self>) -> bool {
        if !self.npm_grammar {
            return intersects(Some(self.text), other.map_or("", |r| r.text));
        }
        let Some(other) = other else {
            return self.intersects("", &DeclarationRange::default());
        };
        self.text.is_empty()
            || self.text == other.text
            || self
                .npm
                .as_ref()
                .zip(other.npm.as_ref())
                .is_some_and(|(left, right)| npm_intersects(left, right))
    }

    fn matches_release(&self, version: &str) -> bool {
        if self.npm_grammar {
            self.npm
                .as_ref()
                .zip(js_semver::Version::parse(version).ok())
                .is_some_and(|(range, version)| range.satisfies(&version))
        } else {
            pin::matches_version(self.text, Some(version))
        }
    }
}

// js-semver normalizes npm comparator sets but currently exposes no range
// intersection operation. npm's Range.intersects checks satisfiability within
// each set, then pairwise intersections across two sets. Compare normalized
// comparators with js-semver versions (including the JS-safe integer domain),
// not the native range parser. Unlike membership, a wildcard comparator is
// unrestricted in npm's intersection test even for a prerelease comparator.
#[derive(PartialEq, Eq)]
enum Operator {
    Equal,
    Greater,
    GreaterEqual,
    Less,
    LessEqual,
}

struct Comparator {
    operator: Operator,
    version: js_semver::Version,
}

impl Comparator {
    fn parse(text: &str) -> Option<Self> {
        let (operator, release) = if let Some(v) = text.strip_prefix(">=") {
            (Operator::GreaterEqual, v)
        } else if let Some(v) = text.strip_prefix("<=") {
            (Operator::LessEqual, v)
        } else if let Some(v) = text.strip_prefix('>') {
            (Operator::Greater, v)
        } else if let Some(v) = text.strip_prefix('<') {
            (Operator::Less, v)
        } else {
            (Operator::Equal, text.trim_start_matches('='))
        };
        // The canonical string belongs to a successfully parsed js-semver
        // range, but an expanded upper bound may exceed MAX_SAFE_INTEGER.
        // Keep the operation fallible instead of assuming a second parse.
        Some(Self {
            operator,
            version: js_semver::Version::parse(release).ok()?,
        })
    }

    fn upper(&self) -> bool {
        matches!(self.operator, Operator::Less | Operator::LessEqual)
    }
    fn inclusive(&self) -> bool {
        matches!(self.operator, Operator::GreaterEqual | Operator::LessEqual)
    }
    fn accepts_exact(&self, version: &js_semver::Version) -> bool {
        let v = &self.version;
        if self.operator == Operator::Equal {
            return version == v;
        }
        if !version.pre_release.is_empty()
            && (v.pre_release.is_empty()
                || (v.major, v.minor, v.patch) != (version.major, version.minor, version.patch))
        {
            return false;
        }
        if self.upper() {
            version < v || (self.inclusive() && version == v)
        } else {
            version > v || (self.inclusive() && version == v)
        }
    }

    fn intersects(&self, other: &Self) -> bool {
        if self.operator == Operator::Equal {
            return other.accepts_exact(&self.version);
        }
        if other.operator == Operator::Equal {
            return self.accepts_exact(&other.version);
        }
        // npm excludes bounds below 0.0.0 for default prerelease policy.
        let empty = |c: &Self| {
            c.upper()
                && c.operator == Operator::Less
                && (c.version.major, c.version.minor, c.version.patch) == (0, 0, 0)
        };
        if empty(self) || empty(other) {
            return false;
        }
        if self.upper() == other.upper() {
            return true;
        }
        let (lower, upper) = if self.upper() {
            (other, self)
        } else {
            (self, other)
        };
        lower.version < upper.version
            || (lower.version == upper.version && lower.inclusive() && upper.inclusive())
    }
}

// npm's wrapper passes the declaration as the first range to intersects.
// A wildcard comparator on that side returns true. In the opposite
// direction an exact prerelease tested against the wildcard is excluded.
fn comparator_intersects(first: Option<&Comparator>, second: Option<&Comparator>) -> bool {
    match (first, second) {
        (None, _) => true,
        (Some(a), None) => a.operator != Operator::Equal || a.version.pre_release.is_empty(),
        (Some(a), Some(b)) => a.intersects(b),
    }
}

type ComparatorSets = Vec<Vec<Option<Comparator>>>;

struct NpmRange {
    ranges: Vec<js_semver::Range>,
    // Normalization is needed only for intersections of two actual ranges;
    // common exact-release checks stay on js-semver's fast membership path.
    sets: OnceCell<ComparatorSets>,
}

impl NpmRange {
    fn parse(text: &str) -> Option<Self> {
        // npm permits long unions; js-semver bounds the total input length.
        // Parse each alternative independently and reject malformed alternatives
        // even when another one is unrestricted.
        let ranges = match text.parse() {
            Ok(range) => vec![range],
            Err(_) if text.contains("||") => {
                let mut alternatives = text
                    .split("||")
                    .map(str::parse)
                    .collect::<Result<Vec<js_semver::Range>, _>>()
                    .ok()?;
                // npm's Range constructor collapses a union containing ANY
                // to that one comparator set, even for prerelease membership.
                if let Some(index) = alternatives
                    .iter()
                    .position(|range| range.to_string() == "*")
                {
                    alternatives = vec![alternatives.swap_remove(index)];
                }
                alternatives
            }
            Err(_) => return None,
        };
        Some(Self {
            ranges,
            sets: OnceCell::new(),
        })
    }

    fn satisfies(&self, version: &js_semver::Version) -> bool {
        self.ranges.iter().any(|range| range.satisfies(version))
    }

    fn sets(&self) -> &ComparatorSets {
        self.sets.get_or_init(|| {
            let normalized: Vec<_> = self.ranges.iter().map(ToString::to_string).collect();
            let alternatives: Vec<_> = normalized
                .iter()
                .flat_map(|range| range.split("||"))
                .collect();
            let nonempty = alternatives.iter().any(|set| *set != "<0.0.0-0");
            alternatives
                .into_iter()
                .filter(|set| !nonempty || *set != "<0.0.0-0")
                .filter_map(|set| {
                    set.split_whitespace()
                        .map(|token| {
                            if token == "*" {
                                Some(None)
                            } else {
                                Comparator::parse(token).map(Some)
                            }
                        })
                        .collect::<Option<Vec<_>>>()
                })
                .filter(|comparators| {
                    comparators.iter().enumerate().all(|(i, c)| {
                        comparators[..i]
                            .iter()
                            .all(|other| comparator_intersects(c.as_ref(), other.as_ref()))
                    })
                })
                .collect()
        })
    }
}

fn npm_intersects(selector: &NpmRange, declaration: &NpmRange) -> bool {
    declaration.sets().iter().any(|a| {
        selector.sets().iter().any(|b| {
            a.iter().all(|c| {
                b.iter()
                    .all(|other| comparator_intersects(c.as_ref(), other.as_ref()))
            })
        })
    })
}

#[derive(PartialEq)]
pub(crate) struct OverrideParent<'a> {
    pub(super) name: &'a str,
    range: Option<OverrideRange<'a>>,
}

impl<'a> OverrideParent<'a> {
    pub(crate) fn new(selector: &'a str, config: &WorkspaceConfig) -> Self {
        let (name, range) = pin::selector(selector);
        Self {
            name,
            range: range.map(|r| OverrideRange::new(r, config)),
        }
    }

    pub(crate) fn matches(&self, name: Option<&str>, version: Option<&str>) -> bool {
        name == Some(self.name)
            && self
                .range
                .as_ref()
                .is_none_or(|range| version.is_some_and(|v| range.matches_release(v)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn npm_long_union_retains_all_alternatives_and_wildcard_semantics() {
        let config =
            WorkspaceConfig::from_pnpm_version(&serde_json::json!({}), &"10.34.9".parse().unwrap())
                .unwrap();
        // Each alternative is legal independently. The complete expression
        // grows beyond js-semver's aggregate 256-byte limit.
        let union = (1..70)
            .map(|n| format!("{n}.2.3"))
            .collect::<Vec<_>>()
            .join(" || ");
        assert!(union.len() > 256);
        assert!(union.parse::<js_semver::Range>().is_err());
        let selector = OverrideRange::new(&union, &config);
        for release in ["1.2.3", "35.2.3", "69.2.3"] {
            assert!(selector.matches_release(release));
            assert!(selector.intersects(release, &DeclarationRange::default()));
            assert!(
                OverrideRange::new(release, &config)
                    .intersects(&union, &DeclarationRange::default())
            );
        }
        for release in ["0.2.3", "35.2.4", "70.2.3", "35.2.3-beta"] {
            assert!(!selector.matches_release(release));
            assert!(!selector.intersects(release, &DeclarationRange::default()));
        }
        assert!(selector.intersects(">=69.0.0 <70.0.0", &DeclarationRange::default()));
        assert!(!selector.intersects(">=70.0.0 <71.0.0", &DeclarationRange::default()));
        let wildcard = format!("{union} || * || 1.2.3-beta");
        let wildcard = OverrideRange::new(&wildcard, &config);
        assert!(wildcard.matches_release("100.2.3"));
        assert!(!wildcard.matches_release("1.2.3-beta"));
        let invalid = format!("{union} || invalid");
        assert!(!OverrideRange::new(&invalid, &config).matches_release("1.2.3"));
        let invalid = format!("{union} || * || invalid");
        assert!(!OverrideRange::new(&invalid, &config).matches_release("1.2.3"));
        // Empty/null alternatives are discarded unless every alternative
        // is null. They must not admit a stable release on their own.
        let with_null = format!("{union} || <0.0.0-0");
        assert!(
            !OverrideRange::new(&with_null, &config)
                .intersects("0.0.0", &DeclarationRange::default())
        );
    }

    #[test]
    fn exact_selector_identity_preserves_declaration_grammar() {
        let config = |runner: &str| {
            WorkspaceConfig::from_pnpm_version(&serde_json::json!({}), &runner.parse().unwrap())
                .unwrap()
        };
        let legacy = config("10.34.9");
        let native = config("12.21.0");
        let a = OverrideRange::new("1.2.0", &legacy);
        let b = OverrideRange::new("1.2.0", &native);
        assert!(a != b);
        assert!(a.intersects("> =1.0.0", &DeclarationRange::default()));
        assert!(!b.intersects("> =1.0.0", &DeclarationRange::default()));
    }

    #[test]
    fn npm_intersection_agrees_with_runner_semantics() {
        // Independent truth table obtained from npm semver 7.8.5 with pnpm's
        // isIntersectingRange wrapper: !a || a === b || validRange(a) != null
        // && validRange(b) != null && intersects(b, a). Test all ordered pairs,
        // including invalid tags, unions, overlapping bounds, prereleases,
        // empty sets, and versions above the native grammar's upper limit.
        let cases = [
            "",
            "*",
            "foo",
            "1.2.0",
            "2.2.0",
            "1.2.0-beta.1",
            "^2",
            "> =1.0.0",
            ">=1.0.0",
            ">=1.0.0 <2.0.0",
            "<1.0.0",
            "<0.0.0",
            "<=0.0.0",
            ">2.0.0 <1.0.0",
            "1.2.0 - 2.4.0",
            "1.x",
            "1.2.0 || 2.2.0",
            ">=1.2.0-beta.1 <1.2.0",
            ">=1.2.0-beta.1",
            "1.0.900719925474100",
            "^1",
            ">=1.0.900719925474100",
            "2.0.0+meta",
            "^0.0.1",
            ">1.2.0 <1.2.1",
            ">=0.0.0",
            "^1.2.0 || >=3.0.0 <4.0.0",
            "~1.2.0",
            ">=1.2.0-0",
            "<0.0.0-0",
        ];
        let answers: [u32; 30] = [
            0x3fffffff, 0x3fffdfdb, 0x4, 0x1e35c38b, 0x122541d3, 0x12040023, 0x126541d3,
            0x1f7fc3db, 0x1f7fc3db, 0x1f3fc38b, 0x2801403, 0x2000803, 0x2001403, 0x2000,
            0x1f75c3db, 0x1f3fc38b, 0x1e35c3db, 0x12368383, 0x1f77c3fb, 0x2388383, 0x1f3fc38b,
            0x1f7fc3db, 0x126441c3, 0x2800403, 0x1f34c383, 0x3fffdfdb, 0x1f35c38b, 0x1f35c38b,
            0x1f77c3fb, 0x22000003,
        ];
        let config =
            WorkspaceConfig::from_pnpm_version(&serde_json::json!({}), &"10.34.9".parse().unwrap())
                .unwrap();
        for (i, left) in cases.iter().enumerate() {
            let a = OverrideRange::new(left, &config);
            for (j, right) in cases.iter().enumerate() {
                let expected = answers[i] & (1 << j) != 0;
                let b = OverrideRange::new(right, &config);
                assert_eq!(
                    a.intersects(right, &DeclarationRange::default()),
                    expected,
                    "declaration {left} vs {right}"
                );
                assert_eq!(
                    a.intersects_selector(Some(&b)),
                    expected,
                    "ranking {left} vs {right}"
                );
            }
        }
    }
}
