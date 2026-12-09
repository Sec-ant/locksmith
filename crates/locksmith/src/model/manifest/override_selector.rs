use super::{WorkspaceConfig, intersects, pin};
use std::{borrow::Cow, cell::OnceCell, collections::BTreeSet};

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
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Operator {
    Equal,
    Greater,
    GreaterEqual,
    Less,
    LessEqual,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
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
    fn admits_prerelease(&self, version: &js_semver::Version) -> bool {
        let v = &self.version;
        !v.pre_release.is_empty()
            && (v.major, v.minor, v.patch) == (version.major, version.minor, version.patch)
    }

    fn test(&self, version: &js_semver::Version) -> bool {
        match self.operator {
            Operator::Equal => version == &self.version,
            Operator::Greater => version > &self.version,
            Operator::GreaterEqual => version >= &self.version,
            Operator::Less => version < &self.version,
            Operator::LessEqual => version <= &self.version,
        }
    }

    fn accepts_exact(&self, version: &js_semver::Version) -> bool {
        // Comparator.intersects tests an exact version against a range
        // consisting of this comparator alone, including prerelease policy.
        self.test(version) && (version.pre_release.is_empty() || self.admits_prerelease(version))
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

type ComparatorSet = Vec<Option<Comparator>>;
type ComparatorSets = Vec<ComparatorSet>;

enum ParsedNpmRange {
    Native(js_semver::Range),
    Extended(ComparatorSets),
}

struct NpmRange {
    parsed: ParsedNpmRange,
    // Intersection checks require pairwise satisfiability, unlike membership.
    // Cache normalized viable sets; membership keeps the original sets.
    sets: OnceCell<ComparatorSets>,
}

impl NpmRange {
    fn parse(text: &str) -> Option<Self> {
        // js-semver bounds the entire input, while npm bounds individual
        // versions and allows arbitrarily many comparator expressions.
        // Route long expressions through the unbounded parser consistently:
        // the bounded parser can accept a long wildcard-only arm but
        // otherwise rejects semantically equivalent long conjunctions.
        let parsed = if text.len() <= 256 {
            ParsedNpmRange::Native(text.parse().ok()?)
        } else {
            ParsedNpmRange::Extended(parse_extended(text)?)
        };
        Some(Self {
            parsed,
            sets: OnceCell::new(),
        })
    }

    fn satisfies(&self, version: &js_semver::Version) -> bool {
        match &self.parsed {
            ParsedNpmRange::Native(range) => range.satisfies(version),
            ParsedNpmRange::Extended(sets) => sets.iter().any(|set| {
                // npm tests every comparator by its ordinary version order.
                // A prerelease needs only ONE comparator with the same
                // version core admitting prereleases, not every comparator.
                set.iter().flatten().all(|c| c.test(version))
                    && (version.pre_release.is_empty()
                        || set.iter().flatten().any(|c| c.admits_prerelease(version)))
            }),
        }
    }

    fn sets(&self) -> &ComparatorSets {
        self.sets.get_or_init(|| {
            let mut sets = match &self.parsed {
                ParsedNpmRange::Native(range) => range
                    .to_string()
                    .split("||")
                    .filter_map(parse_normalized)
                    .collect(),
                ParsedNpmRange::Extended(sets) => sets.clone(),
            };
            sets.retain(|comparators| {
                comparators.iter().enumerate().all(|(i, c)| {
                    comparators[..i]
                        .iter()
                        .all(|other| comparator_intersects(c.as_ref(), other.as_ref()))
                })
            });
            sets
        })
    }
}

fn parse_normalized(set: &str) -> Option<ComparatorSet> {
    set.split_whitespace()
        .map(|token| {
            if token == "*" {
                Some(None)
            } else {
                Comparator::parse(token).map(Some)
            }
        })
        .collect()
}

fn null_set(set: &ComparatorSet) -> bool {
    set.first()
        .and_then(Option::as_ref)
        .is_some_and(|c| c.operator == Operator::Less && c.version.to_string() == "0.0.0-0")
}

fn parse_extended(text: &str) -> Option<ComparatorSets> {
    // Keep every OR arm. In npm strict mode a malformed arm invalidates the
    // whole range, even when another arm is ANY or the null set.
    let mut sets = text
        .split("||")
        .map(parse_arm)
        .collect::<Option<Vec<_>>>()?;
    if sets.iter().any(|set| !null_set(set)) {
        sets.retain(|set| !null_set(set));
    } else {
        sets.truncate(1);
    }
    if let Some(index) = sets.iter().position(|set| set == &[None]) {
        sets = vec![sets.swap_remove(index)];
    }
    Some(sets)
}

fn npm_whitespace(ch: char) -> bool {
    (ch.is_whitespace() && ch != '\u{0085}') || ch == '\u{feff}'
}

fn strip_build_metadata(text: &str) -> Cow<'_, str> {
    // npm strips build identifiers before comparator expansion. Match the
    // complete dot-separated identifiers, leaving malformed punctuation to
    // fail ordinary comparator parsing.
    if !text.contains('+') {
        return Cow::Borrowed(text);
    }
    let mut result = String::with_capacity(text.len());
    let mut remainder = text;
    let is_identifier = |ch: char| ch.is_ascii_alphanumeric() || ch == '-';
    while let Some((prefix, after)) = remainder.split_once('+') {
        result.push_str(prefix);
        let mut suffix = after.trim_start_matches(is_identifier);
        if suffix.len() == after.len() {
            result.push('+');
        } else {
            while let Some(next) = suffix.strip_prefix('.') {
                let rest = next.trim_start_matches(is_identifier);
                if rest.len() == next.len() {
                    break;
                }
                suffix = rest;
            }
        }
        remainder = suffix;
    }
    result.push_str(remainder);
    Cow::Owned(result)
}

/// Parse an OR arm without imposing an aggregate length limit. Reuse
/// js-semver for every complete comparator expression, preserving AND
/// rather than treating individual expressions as ranges whose answers
/// can be unioned.
fn parse_arm(arm: &str) -> Option<ComparatorSet> {
    let stripped = strip_build_metadata(arm);
    if stripped.contains('+') {
        return None;
    }
    let normalized = stripped
        .split(npm_whitespace)
        .filter(|token| !token.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let mut atoms = Vec::new();
    // A hyphen range occupies the entire arm in npm grammar. Its endpoints
    // can have partial versions and its combined length can exceed 256.
    if let Some((lower, upper)) = normalized.split_once(" - ") {
        for (op, endpoint) in [(">=", lower), ("<=", upper)] {
            let endpoint =
                endpoint.trim_start_matches(|ch| matches!(ch, 'v' | '=') || npm_whitespace(ch));
            if endpoint.is_empty()
                || endpoint.contains(' ')
                || endpoint.starts_with(['<', '>', '^', '~'])
            {
                return None;
            }
            atoms.push(format!("{op}{endpoint}"));
        }
    } else {
        // npm joins primitive comparator operators to operands before
        // trimming tilde and caret. Preserve that order for inputs such as
        // "^ = 1.2.3" and "~ > 1.2.3".
        let primitive = |token: &str| matches!(token, ">" | ">=" | "<" | "<=" | "=");
        let mut tokens = normalized.split(' ').filter(|token| !token.is_empty());
        let mut joined = Vec::new();
        while let Some(token) = tokens.next() {
            if primitive(token) || token.strip_prefix(['~', '^']).is_some_and(primitive) {
                joined.push(format!("{token}{}", tokens.next()?));
            } else {
                joined.push(token.to_owned());
            }
        }
        let mut tokens = joined.into_iter();
        while let Some(token) = tokens.next() {
            if matches!(token.as_str(), "~" | "~>" | "^") {
                atoms.push(format!("{token}{}", tokens.next()?));
            } else {
                atoms.push(token);
            }
        }
    }
    let mut seen = BTreeSet::new();
    let mut comparators = Vec::new();
    for atom in atoms {
        // npm allows a single optional '>' within a tilde operator,
        // whereas js-semver also consumes repeated '>' characters.
        if let Some(tilde) = atom.strip_prefix('~')
            && tilde.strip_prefix('>').unwrap_or(tilde).contains('>')
        {
            return None;
        }
        let range = atom.parse::<js_semver::Range>().ok()?;
        for comparator in parse_normalized(&range.to_string())?.into_iter().flatten() {
            if seen.insert(comparator.clone()) {
                comparators.push(Some(comparator));
            }
        }
    }
    // Validate the entire arm first. npm eliminates wildcard comparators
    // from nonempty conjunctions and collapses a null comparator to null.
    if comparators.is_empty() {
        comparators.push(None);
    } else if let Some(index) = comparators.iter().position(|c| {
        c.as_ref()
            .is_some_and(|c| c.operator == Operator::Less && c.version.to_string() == "0.0.0-0")
    }) {
        comparators = vec![comparators.swap_remove(index)];
    }
    Some(comparators)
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
    fn npm_extended_comparator_sets_match_node_semver_truth_table() {
        // Independent pnpm 10.34.9's node-semver 7.8.5 reference for every
        // ordered pair and every release (scripts/npm-long-range-oracle.cjs). Conjunctions include duplicate
        // atoms, operator spacing, invalid syntax, null/ANY union arms,
        // hyphen endpoints, Unicode whitespace and prerelease policy.
        let pad = vec![">=0.1.0"; 35].join(" ");
        let zero = vec![">=0.0.0"; 35].join(" ");
        let alpha = "a".repeat(140);
        let beta = "b".repeat(140);
        let cases = [
            format!("{pad} >=1.2.3 <3.0.0"),
            format!("{pad} >=1.2.3-alpha <1.2.3"),
            format!("{pad} 1.2.3-beta >=1.2.0 <2.0.0"),
            format!("{pad} >=1.2.3-alpha <2.0.0 1.2.3-beta"),
            format!("{pad} ^ 1.2 < 2.0.0"),
            format!("{pad} > =1.2.0 ~ >1.2.3"),
            format!("{pad} <= 1.2.x"),
            format!("{pad} >=1.2.3+abc.2 >=1.2.3 +build"),
            format!("{pad} >=2.0.0 <1.0.0"),
            format!("{pad} <0.0.0-0"),
            format!("{pad} <0.0.0-0 invalid"),
            format!("{pad} || *"),
            format!("{pad} || * || invalid"),
            format!("{pad} || <0.0.0-0 || 2.3.4-beta"),
            format!("{pad} <0.0.0-0 || 2.3.4-beta"),
            format!("{zero} 1.2.3-beta"),
            format!("{zero} *"),
            format!("{pad} > = 1.2.3"),
            format!("{pad} >=1.2.3+foo..bar"),
            format!("{pad} 1.2.3 - 2.0.0"),
            format!("{pad} 1.2.3\u{0085}<2.0.0"),
            format!("1.2.3-{alpha} - 1.2.3-{beta}"),
            format!("{pad} || 1.2.3-{alpha} - 1.2.3-{beta}"),
            format!("{pad} >=\u{feff}1.2.3 <\u{2003}3.0.0"),
            format!("{pad} ^ +build 1.2.3"),
            format!("{pad} || "),
            format!("{pad} >*"),
            ">1.2.3-alpha <3.0.0".to_owned(),
            "1.2.3-beta".to_owned(),
            "1.2.3".to_owned(),
            "*".to_owned(),
            "2.x".to_owned(),
        ];
        let versions = [
            "0.0.0".into(),
            "0.1.0".into(),
            "1.2.2".into(),
            "1.2.3-alpha".into(),
            "1.2.3-beta".into(),
            "1.2.3".into(),
            "1.3.0".into(),
            "2.0.0".into(),
            "2.3.4-beta".into(),
            "2.3.4".into(),
            "3.0.0".into(),
            format!("1.2.3-{alpha}"),
            format!("1.2.3-{beta}"),
            "1.2.3-z".into(),
        ];
        let validity = 0xffe1ebff_u32;
        let membership = [
            0x2e0_u32, 0x3018, 0x10, 0x10, 0x64, 0x20, 0x26, 0x6e0, 0, 0, 0, 0x6e7, 0, 0x7e6,
            0x100, 0x10, 0x6e7, 0, 0, 0, 0, 0x1808, 0x1eee, 0x2e0, 0x60, 0x6e7, 0, 0x32f0, 0x10,
            0x20, 0x6e7, 0x280,
        ];
        let intersection = [
            0xebc128f1_u32,
            0x4a612852,
            0x4,
            0x8,
            0x6be128f3,
            0x6bc128f1,
            0x6be128f3,
            0xebc128f1,
            0x100,
            0x42010a00,
            0x400,
            0xefe12af3,
            0x1000,
            0xebe168f3,
            0x42016800,
            0x52018800,
            0xefe12af3,
            0x20000,
            0x40000,
            0x80000,
            0x100000,
            0x4a612852,
            0xebe128f3,
            0xebc128f1,
            0x6bc128f1,
            0xefe12af3,
            0x46010800,
            0xebe128f3,
            0x52018800,
            0x6bc128f1,
            0xefe12af3,
            0xcac12881,
        ];
        let config =
            WorkspaceConfig::from_pnpm_version(&serde_json::json!({}), &"10.34.9".parse().unwrap())
                .unwrap();
        for (i, left) in cases.iter().enumerate() {
            let selector = OverrideRange::new(left, &config);
            assert_eq!(
                selector.npm.is_some(),
                validity & (1 << i) != 0,
                "validity {i}"
            );
            for (j, release) in versions.iter().enumerate() {
                assert_eq!(
                    selector.matches_release(release),
                    membership[i] & (1 << j) != 0,
                    "membership {i}:{j}"
                );
            }
            for (j, right) in cases.iter().enumerate() {
                let other = OverrideRange::new(right, &config);
                let expected = intersection[i] & (1 << j) != 0;
                assert_eq!(
                    selector.intersects_selector(Some(&other)),
                    expected,
                    "ranking {i}:{j}"
                );
                assert_eq!(
                    selector.intersects(right, &DeclarationRange::default()),
                    expected,
                    "applicability {i}:{j}"
                );
            }
        }
    }

    #[test]
    fn npm_extended_lexical_forms_keep_the_same_grammar_at_any_length() {
        // node-semver 7.8.5 oracle: padding with redundant lower bounds
        // must not change valid operator spacing or allow invalid tokens.
        let pad = vec![">=0.0.1"; 35].join(" ");
        let versions = [
            "0.0.1",
            "1.1.9",
            "1.2.0-alpha",
            "1.2.0",
            "1.2.1",
            "1.3.0",
            "2.0.0",
        ];
        for (atom, valid, membership) in [
            ("^ = 1.2.0", true, 56),
            ("~ > 1.2.0", true, 24),
            ("~ >= 1.2.0", true, 24),
            ("~>= 1.2.0", true, 24),
            ("~> = 1.2.0", false, 0),
            ("~>>1.2.0", false, 0),
            ("~=>1.2.0", false, 0),
            ("~>==1.2.0", true, 24),
            ("^= 1.2.0", true, 56),
            ("^ v 1.2.0", false, 0),
            ("^ v1.2.0", true, 56),
            ("^ +meta 1.2.0", true, 56),
            (">=1.2.0+", false, 0),
            (">=1.2.0+foo..bar", false, 0),
            (">=1.2.0+foo+bar", true, 120),
            ("> =1.2.0", true, 120),
            ("> = 1.2.0", false, 0),
        ] {
            let text = format!("{pad} {atom}");
            let range = NpmRange::parse(&text);
            assert_eq!(range.is_some(), valid, "{atom}");
            for (i, version) in versions.iter().enumerate() {
                let version = js_semver::Version::parse(version).unwrap();
                assert_eq!(
                    range
                        .as_ref()
                        .is_some_and(|range| range.satisfies(&version)),
                    membership & (1 << i) != 0,
                    "{atom} {version}"
                );
            }
            // An invalid short arm invalidates the entire long union,
            // even when an earlier arm is ANY.
            if !valid {
                assert!(
                    NpmRange::parse(&format!("{pad} || * || {atom}")).is_none(),
                    "{atom}"
                );
            }
        }
    }

    #[test]
    fn many_distinct_comparators_remain_one_conjunction() {
        // A long conjunction cannot be treated as an OR of smaller ranges.
        // Each distinct bound matters to the aggregate interval.
        let lower = (0..100).map(|minor| format!(">=1.{minor}.0"));
        let upper = (0..100).rev().map(|minor| format!("<2.{minor}.0"));
        let text = lower.chain(upper).collect::<Vec<_>>().join(" ");
        let range = NpmRange::parse(&text).unwrap();
        for (version, expected) in [
            ("1.98.999", false),
            ("1.99.0", true),
            ("1.999.0", true),
            ("2.0.0-beta", false),
            ("2.0.0", false),
        ] {
            let v = js_semver::Version::parse(version).unwrap();
            assert_eq!(range.satisfies(&v), expected);
            let exact = NpmRange::parse(version).unwrap();
            assert_eq!(npm_intersects(&range, &exact), expected);
        }
        let union = NpmRange::parse(&format!("{text} || 3.0.0")).unwrap();
        assert!(union.satisfies(&js_semver::Version::parse("3.0.0").unwrap()));
        assert!(!union.satisfies(&js_semver::Version::parse("2.0.0").unwrap()));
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
