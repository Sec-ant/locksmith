mod coverage;

use super::{WorkspaceConfig, intersects, pin};
use crate::model::config::NpmRangeSyntax;
use coverage::Coverage;
use std::{
    borrow::Cow,
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet},
};

pub(crate) fn npm_range_grammar(config: &WorkspaceConfig) -> bool {
    config.runner_semantics().npm_range_syntax().is_some()
}

pub(crate) fn npm_range_valid(range: &str, config: &WorkspaceConfig) -> bool {
    config
        .runner_semantics()
        .npm_range_syntax()
        .is_some_and(|syntax| NpmRange::parse_with_syntax(range, syntax).is_some())
}

pub(crate) fn npm_range_membership(
    range: &str,
    version: &str,
    config: &WorkspaceConfig,
) -> Option<bool> {
    Some(
        NpmRange::parse_with_syntax(range, config.runner_semantics().npm_range_syntax()?)?
            .satisfies(&parse_npm_version(version)?),
    )
}

/// The native strict parser uses npm's normalized conjunctions, followed by
/// the native version domain. Keep this separate from loose registry parsing.
pub(crate) fn native_strict_range(text: &str) -> Option<node_semver::Range> {
    native_range_from_sets(&parse_branches_in_domain(
        text,
        NpmRangeSyntax::OrderedWildcards,
        ComparatorDomain::Native,
    )?)
}

fn native_range_from_sets(sets: &ComparatorSets) -> Option<node_semver::Range> {
    use node_semver::Range;
    let mut alternatives = Vec::new();
    let mut any = false;
    for set in sets {
        any |= set == &[None];
        let mut current = Some(Range::any());
        for bound in set.iter().flatten() {
            let prefix = match bound.operator {
                Operator::Equal => "=",
                Operator::Greater => ">",
                Operator::GreaterEqual => ">=",
                Operator::Less => "<",
                Operator::LessEqual => "<=",
            };
            let version = bound.version.to_string();
            let term = Range::parse(format!("{prefix}{version}")).ok()?;
            current = current.and_then(|old| old.intersect(&term));
        }
        if let Some(range) = current {
            alternatives.push(range);
        }
    }
    if any {
        return Some(Range::any());
    }
    match alternatives.len() {
        0 => Range::parse("<0.0.0-0").ok(),
        1 => alternatives.pop(),
        _ => Range::parse(
            alternatives
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(" || "),
        )
        .ok(),
    }
}

pub(crate) fn npm_version_valid(version: &str) -> bool {
    parse_npm_version(version).is_some()
}

/// Parsed once for all selectors competing for the same declaration. npm's
/// intersection with an exact stable release is equivalent to membership.
#[derive(Default)]
pub(super) struct DeclarationRange {
    version: OnceCell<Option<js_semver::Version>>,
    npm: OnceCell<Option<NpmRange>>,
    native: OnceCell<Option<node_semver::Range>>,
}

pub(super) struct OverrideRange<'a> {
    text: &'a str,
    syntax: Option<NpmRangeSyntax>,
    npm: Option<NpmRange>,
    strict_native: bool,
    legacy_ranking_bounds: bool,
    native: Option<node_semver::Range>,
    native_sets: Option<ComparatorSets>,
    coverage: OnceCell<Option<Coverage>>,
}

impl PartialEq for OverrideRange<'_> {
    fn eq(&self, other: &Self) -> bool {
        // Even exact selectors can intersect a runner-specific declaration
        // differently, so the source declaration grammar is part of identity.
        self.text == other.text
            && self.syntax == other.syntax
            && self.strict_native == other.strict_native
            && self.legacy_ranking_bounds == other.legacy_ranking_bounds
    }
}

impl<'a> OverrideRange<'a> {
    pub(super) fn new(text: &'a str, config: &WorkspaceConfig) -> Self {
        let policy = config.runner_semantics();
        let syntax = policy.npm_range_syntax();
        let npm = syntax.and_then(|syntax| NpmRange::parse_with_syntax(text, syntax));
        let strict_native = policy.strict_native_semver_ranges();
        let native_sets = (strict_native && syntax.is_none())
            .then(|| {
                parse_branches_in_domain(
                    text,
                    NpmRangeSyntax::OrderedWildcards,
                    ComparatorDomain::Native,
                )
            })
            .flatten();
        let native = native_sets.as_ref().and_then(native_range_from_sets);
        let legacy_ranking_bounds = strict_native
            && !policy.updated_native_wildcards()
            && text.contains(['<', '>'])
            && text.contains(['*', 'x', 'X']);
        Self {
            text,
            syntax,
            npm,
            strict_native,
            legacy_ranking_bounds,
            native,
            native_sets,
            coverage: OnceCell::new(),
        }
    }

    pub(super) fn is_wildcard(&self) -> bool {
        matches!(self.text.trim(), "" | "*")
    }

    pub(super) fn intersects(&self, declaration: &str, parsed: &DeclarationRange) -> bool {
        if self.strict_native && self.syntax.is_none() {
            return self.text.is_empty()
                || self.text == declaration
                || self
                    .native
                    .as_ref()
                    .zip(
                        parsed
                            .native
                            .get_or_init(|| native_strict_range(declaration))
                            .as_ref(),
                    )
                    .is_some_and(|(left, right)| left.allows_any(right));
        }
        let Some(syntax) = self.syntax else {
            return intersects(Some(self.text), declaration);
        };
        if self.text.is_empty() || self.text == declaration {
            return true;
        }
        let Some(range) = &self.npm else {
            return false;
        };
        if let Some(version) = parsed
            .version
            .get_or_init(|| parse_npm_version(declaration).filter(|v| v.pre_release.is_empty()))
        {
            return range.satisfies(version);
        }
        parsed
            .npm
            .get_or_init(|| NpmRange::parse_with_syntax(declaration, syntax))
            .as_ref()
            .is_some_and(|other| npm_intersects(range, other))
    }

    /// Overlap-based precedence treats an unconditional selector asymmetrically.
    pub(super) fn intersects_selector(&self, other: Option<&Self>) -> bool {
        if self.syntax.is_none() {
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

    pub(super) fn covers(&self, other: Option<&Self>) -> bool {
        if self.text.trim().is_empty() {
            return true;
        }
        let Some(other) = other else { return false };
        if other.text.trim().is_empty() {
            return false;
        }
        match (self.coverage(), other.coverage()) {
            (Some(dom), Some(sub)) => dom.covers(sub),
            (None, None) => self.text.trim() == other.text.trim(),
            _ => false,
        }
    }

    fn coverage(&self) -> Option<&Coverage> {
        self.coverage
            .get_or_init(|| {
                if self.syntax.is_some() {
                    // Native pnpm keeps numeric identifier ordering and
                    // prerelease branches even with npm's wider grammar.
                    if self.strict_native {
                        let sets = parse_branches(self.text, NpmRangeSyntax::OrderedWildcards)?;
                        return Some(Coverage::new(&sets, coverage::IdentifierPolicy::Native));
                    }
                    return self
                        .npm
                        .as_ref()
                        .map(|range| Coverage::new(&range.parsed, coverage::IdentifierPolicy::Js));
                }
                self.native.as_ref()?;
                if self.legacy_ranking_bounds {
                    let sets = parse_branches_in_domain(
                        self.text,
                        NpmRangeSyntax::OrderedWildcards,
                        ComparatorDomain::LegacyRanking,
                    )?;
                    return Some(Coverage::new(&sets, coverage::IdentifierPolicy::Native));
                }
                // Reuse the validated source branches, retaining any
                // prerelease arms discarded by canonical membership.
                self.native_sets
                    .as_ref()
                    .map(|sets| Coverage::new(sets, coverage::IdentifierPolicy::Native))
            })
            .as_ref()
    }

    fn matches_release(&self, version: &str) -> bool {
        if self.strict_native && self.syntax.is_none() {
            return self
                .native
                .as_ref()
                .zip(version.parse::<node_semver::Version>().ok())
                .is_some_and(|(range, version)| range.satisfies(&version));
        }
        if self.syntax.is_some() {
            self.npm
                .as_ref()
                .zip(parse_npm_version(version))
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
        matches!(
            self.operator,
            Operator::Equal | Operator::GreaterEqual | Operator::LessEqual
        )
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

    fn strict_zero_upper(&self) -> bool {
        self.operator == Operator::Less
            && (self.version.major, self.version.minor, self.version.patch) == (0, 0, 0)
    }

    fn bounds_overlap(lower: Option<&Self>, upper: Option<&Self>) -> bool {
        lower.zip(upper).is_none_or(|(lower, upper)| {
            lower.version < upper.version
                || (lower.version == upper.version && lower.inclusive() && upper.inclusive())
        })
    }
}

type ComparatorSet = Vec<Option<Comparator>>;
type ComparatorSets = Vec<ComparatorSet>;

type VersionCore = (u64, u64, u64);

fn core(v: &js_semver::Version) -> VersionCore {
    (v.major, v.minor, v.patch)
}

/// npm's Range.intersects evaluates all comparator pairs, rather than
/// ordinary range membership. Summarize precisely what those pairs observe:
/// extreme lower/upper bounds, any strict zero upper, an exact version,
/// and whether every bound independently admits the same prerelease core.
/// No quadratic scan is necessary, including when both sets are long.
#[derive(Default)]
struct IntersectionSet {
    exact: Option<Comparator>,
    lower: Option<Comparator>,
    upper: Option<Comparator>,
    bounds_count: usize,
    strict_zero_upper: bool,
    common_prerelease: Option<VersionCore>,
}

impl IntersectionSet {
    fn from_set(set: &ComparatorSet) -> Option<Self> {
        let mut summary = Self::default();
        for c in set.iter().flatten() {
            if c.operator == Operator::Equal {
                if summary.exact.as_ref().is_some_and(|old| old != c) {
                    return None;
                }
                summary.exact = Some(c.clone());
                continue;
            }
            let prerelease = (!c.version.pre_release.is_empty()).then(|| core(&c.version));
            if summary.bounds_count == 0 {
                summary.common_prerelease = prerelease;
            } else if summary.common_prerelease != prerelease {
                summary.common_prerelease = None;
            }
            summary.bounds_count += 1;
            summary.strict_zero_upper |= c.strict_zero_upper();
            let upper = c.upper();
            let strongest = if upper {
                &mut summary.upper
            } else {
                &mut summary.lower
            };
            if strongest.as_ref().is_none_or(|old| {
                if c.version == old.version {
                    old.inclusive() && !c.inclusive()
                } else if upper {
                    c.version < old.version
                } else {
                    c.version > old.version
                }
            }) {
                *strongest = Some(c.clone());
            }
        }
        // A strict upper bound on 0.0.0 is incompatible with every
        // other nonexact bound in npm's comparator intersection.
        if (summary.bounds_count > 1 && summary.strict_zero_upper)
            || !Comparator::bounds_overlap(summary.lower.as_ref(), summary.upper.as_ref())
            || summary
                .exact
                .as_ref()
                .is_some_and(|c| !summary.accepts_exact(&c.version))
        {
            return None;
        }
        Some(summary)
    }

    fn accepts_exact(&self, version: &js_semver::Version) -> bool {
        self.exact.as_ref().is_none_or(|exact| exact.test(version))
            && self.lower.as_ref().is_none_or(|bound| bound.test(version))
            && self.upper.as_ref().is_none_or(|bound| bound.test(version))
            && (self.bounds_count == 0
                || version.pre_release.is_empty()
                || self.common_prerelease == Some(core(version)))
    }

    fn exact_prerelease_core(&self) -> Option<VersionCore> {
        self.exact
            .as_ref()
            .filter(|exact| !exact.version.pre_release.is_empty())
            .map(|exact| core(&exact.version))
    }

    fn lower_endpoint(&self) -> Option<&Comparator> {
        self.exact.as_ref().or(self.lower.as_ref())
    }

    fn upper_endpoint(&self) -> Option<&Comparator> {
        self.exact.as_ref().or(self.upper.as_ref())
    }

    fn is_any(&self) -> bool {
        self.exact.is_none() && self.bounds_count == 0
    }

    fn intersects(&self, other: &Self) -> bool {
        // The first set is the declaration, the second is the selector.
        // npm's wildcard comparator has asymmetric exact-prerelease behavior.
        if self.is_any() {
            return true;
        }
        if other.is_any() {
            return self
                .exact
                .as_ref()
                .is_none_or(|c| c.version.pre_release.is_empty());
        }
        self.exact
            .as_ref()
            .is_none_or(|c| other.accepts_exact(&c.version))
            && other
                .exact
                .as_ref()
                .is_none_or(|c| self.accepts_exact(&c.version))
            && (self.bounds_count == 0
                || other.bounds_count == 0
                || (!self.strict_zero_upper
                    && !other.strict_zero_upper
                    && Comparator::bounds_overlap(self.lower.as_ref(), other.upper.as_ref())
                    && Comparator::bounds_overlap(other.lower.as_ref(), self.upper.as_ref())))
    }
}

pub(crate) struct NpmRange {
    parsed: ComparatorSets,
    intersections: OnceCell<Vec<IntersectionSet>>,
}

impl NpmRange {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        Self::parse_with_syntax(text, NpmRangeSyntax::OrderedWildcards)
    }

    pub(crate) fn parse_with_syntax(text: &str, syntax: NpmRangeSyntax) -> Option<Self> {
        // Each complete comparator expression is normalized by js-semver;
        // only the individual version has a length limit.
        Some(Self {
            parsed: parse_extended(text, syntax)?,
            intersections: OnceCell::new(),
        })
    }

    /// Avoid a second parse for ordinary registry ranges. A loose native
    /// parse can succeed after dropping just the oversized comparator.
    pub(crate) fn may_have_wide_bounds(text: &str) -> bool {
        let digits = node_semver::MAX_SAFE_INTEGER.ilog10() as usize + 1;
        text.len() >= digits
            && text
                .as_bytes()
                .split(|b| !b.is_ascii_digit())
                .any(|n| n.len() >= digits)
    }

    pub(crate) fn explicit_prerelease(text: &str) -> bool {
        text.contains('-')
            && text.split(npm_whitespace).any(|term| {
                parse_npm_version(term.trim_start_matches(['<', '>', '=', '~', '^']))
                    .is_some_and(|v| !v.pre_release.is_empty())
            })
    }

    pub(crate) fn has_wide_bounds(&self) -> bool {
        self.parsed.iter().flatten().flatten().any(|bound| {
            let v = &bound.version;
            v.major.max(v.minor).max(v.patch) > node_semver::MAX_SAFE_INTEGER
        })
    }

    pub(crate) fn includes_prerelease(&self, version: &js_semver::Version) -> bool {
        self.parsed
            .iter()
            .any(|set| set.iter().flatten().all(|c| c.test(version)))
    }

    pub(crate) fn is_any(&self) -> bool {
        self.parsed.iter().any(|set| set == &[None])
    }

    pub(crate) fn satisfies(&self, version: &js_semver::Version) -> bool {
        self.parsed.iter().any(|set| {
            // Membership's prerelease admission is existential across
            // comparators, unlike the pairwise intersection rule.
            set.iter().flatten().all(|c| c.test(version))
                && (version.pre_release.is_empty()
                    || set.iter().flatten().any(|c| c.admits_prerelease(version)))
        })
    }

    fn sets(&self) -> &[IntersectionSet] {
        self.intersections.get_or_init(|| {
            self.parsed
                .iter()
                .filter_map(IntersectionSet::from_set)
                .collect()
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

fn parse_branches(text: &str, syntax: NpmRangeSyntax) -> Option<ComparatorSets> {
    parse_branches_in_domain(text, syntax, ComparatorDomain::Npm)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ComparatorDomain {
    Npm,
    Native,
    LegacyRanking,
}

fn parse_branches_in_domain(
    text: &str,
    syntax: NpmRangeSyntax,
    domain: ComparatorDomain,
) -> Option<ComparatorSets> {
    // Rust and js-semver accept NEL as whitespace; ECMAScript does not.
    if text.contains('') {
        return None;
    }
    text.split("||")
        .map(|arm| parse_arm(arm, syntax, domain))
        .collect()
}

fn parse_extended(text: &str, syntax: NpmRangeSyntax) -> Option<ComparatorSets> {
    // Validate every OR arm before canonicalizing ANY and null sets.
    let mut sets = parse_branches(text, syntax)?;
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

pub(crate) fn parse_npm_version(text: &str) -> Option<js_semver::Version> {
    if text.contains('\u{0085}') {
        return None;
    }
    js_semver::Version::parse(text).ok()
}

fn npm_whitespace(ch: char) -> bool {
    (ch.is_whitespace() && ch != '\u{0085}') || ch == '\u{feff}'
}

fn strip_build_metadata(text: &str, global: bool) -> Cow<'_, str> {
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
        if !global {
            break;
        }
    }
    result.push_str(remainder);
    Cow::Owned(result)
}

/// Before global stripping, build metadata must be attached to a
/// complete core (three numeric or wildcard components).
fn version_build(atom: &str) -> Option<&str> {
    let Some((version, build)) = atom.split_once('+') else {
        return Some(atom);
    };
    let operand = version.trim_start_matches(['<', '>', '=', '~', '^', 'v', ' ']);
    let core = operand.split('-').next()?;
    if core.split('.').count() != 3
        || build.split('.').any(|id| {
            id.is_empty()
                || !id
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == b'-')
        })
    {
        return None;
    }
    Some(version)
}

/// Validate every strict native operand before the conjunction can
/// simplify into an empty set, while retaining npm's normalized semantics.
/// pnpm's strict wrapper already desugars ordered major wildcards to null
/// from 12.22; the underlying loose native range behavior differs.
fn parse_domain_atom(
    atom: &str,
    syntax: NpmRangeSyntax,
    domain: ComparatorDomain,
) -> Option<ComparatorSet> {
    // Before 12.28 the subset ranker used native ordered wildcard bounds,
    // while strict applicability already treated an ordered major wildcard as empty.
    let ordered_wildcard = |body: &str| {
        matches!(
            body.trim_start_matches('v').split('.').next(),
            Some("*" | "x" | "X")
        )
    };
    let parsed = if domain == ComparatorDomain::LegacyRanking
        && atom.strip_prefix(['>', '<']).is_some_and(ordered_wildcard)
    {
        parse_normalized(&atom.parse::<node_semver::Range>().ok()?.to_string())?
    } else {
        parse_versioned_atom(atom, syntax)?
    };
    if domain != ComparatorDomain::Npm {
        for bound in parsed.iter().flatten() {
            bound
                .version
                .to_string()
                .parse::<node_semver::Version>()
                .ok()?;
        }
    }
    Some(parsed)
}

fn parse_versioned_atom(atom: &str, syntax: NpmRangeSyntax) -> Option<ComparatorSet> {
    let normalized = if syntax == NpmRangeSyntax::ComparatorBuild {
        strip_build_metadata(atom, false)
    } else {
        Cow::Borrowed(atom)
    };
    let atom = version_build(&normalized)?;
    // Legacy x-ranges and all caret/tilde ranges allow components
    // following a wildcard. Validate the tail before discarding it.
    let operand = atom.trim_start_matches(['<', '>', '=', '~', '^', 'v']);
    let prefix = &atom[..atom.len() - operand.len()];
    if syntax != NpmRangeSyntax::OrderedWildcards || prefix.starts_with(['^', '~']) {
        let core = operand.split('-').next()?;
        let parts: Vec<_> = core.split('.').collect();
        if (2..=3).contains(&parts.len())
            && parts.iter().any(|part| matches!(*part, "*" | "x" | "X"))
        {
            let endpoint = hyphen_endpoint(operand, false)?;
            return parse_atom(&format!("{prefix}{endpoint}"));
        }
    }
    parse_atom(atom)
}

fn parse_atom(atom: &str) -> Option<ComparatorSet> {
    // npm allows a single optional '>' within a tilde operator, whereas
    // js-semver also consumes repeated '>' characters.
    if let Some(tilde) = atom.strip_prefix('~')
        && tilde.strip_prefix('>').unwrap_or(tilde).contains('>')
    {
        return None;
    }
    parse_normalized(&atom.parse::<js_semver::Range>().ok()?.to_string())
}

/// npm hyphen endpoints allow a numeric or wildcard component after an
/// earlier wildcard. The subsequent components and a valid prerelease
/// suffix do not constrain the interval, but their syntax must be checked.
fn hyphen_endpoint(endpoint: &str, upper: bool) -> Option<Cow<'_, str>> {
    // npm's hyphen replacement synthesizes a bound for a partial
    // endpoint or a prerelease upper endpoint from the captured core.
    // Only these cases may discard arbitrary v/= prefix characters.
    let captures = endpoint.trim_start_matches(['v', '=', ' ']);
    let core = captures.split('-').next().unwrap_or(captures);
    let synthesized = core.split('.').count() < 3
        || core.split('.').any(|part| matches!(part, "*" | "x" | "X"))
        || (upper && captures.contains('-'));
    let endpoint = if synthesized {
        captures
    } else {
        let endpoint = if upper {
            endpoint.strip_prefix(' ').unwrap_or(endpoint)
        } else {
            endpoint
        };
        endpoint.strip_prefix('v').unwrap_or(endpoint)
    };
    if endpoint.is_empty()
        || endpoint.contains(' ')
        || endpoint.starts_with(['<', '>', '^', '~', '=', 'v'])
    {
        return None;
    }
    let (core, prerelease) = endpoint
        .split_once('-')
        .map_or((endpoint, None), |(core, pre)| (core, Some(pre)));
    let parts: Vec<_> = core.split('.').collect();
    let wildcard = |part: &str| matches!(part, "*" | "x" | "X");
    let Some(first) = parts.iter().position(|part| wildcard(part)) else {
        return Some(Cow::Borrowed(endpoint));
    };
    if parts.len() > 3
        || parts.iter().any(|part| {
            !wildcard(part)
                && (part.is_empty()
                    || !part.bytes().all(|c| c.is_ascii_digit())
                    || (part.len() > 1 && part.starts_with('0')))
        })
        || prerelease.is_some_and(|pre| {
            parts.len() != 3
                || pre.split('.').any(|id| {
                    id.is_empty()
                        || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
                        || (id.len() > 1
                            && id.starts_with('0')
                            && id.bytes().all(|c| c.is_ascii_digit()))
                })
        })
    {
        return None;
    }
    if first == 0 {
        Some(Cow::Borrowed("*"))
    } else {
        Some(Cow::Owned(parts[..first].join(".")))
    }
}

/// Parse an OR arm without imposing an aggregate length limit. Reuse
/// js-semver for every complete comparator expression, preserving AND
/// rather than treating individual expressions as ranges whose answers
/// can be unioned.
fn parse_arm(arm: &str, syntax: NpmRangeSyntax, domain: ComparatorDomain) -> Option<ComparatorSet> {
    let arm = arm.trim_matches(npm_whitespace);
    // Common exact, partial, caret, and tilde ranges have one atom.
    if !arm.contains('+') && !arm.chars().any(npm_whitespace) {
        return parse_domain_atom(arm, syntax, domain);
    }
    // npm collapses whitespace before removing build metadata. A detached
    // build token can therefore leave extra separator whitespace behind.
    let normalized = arm
        .split(npm_whitespace)
        .filter(|token| !token.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let stripped = if matches!(
        syntax,
        NpmRangeSyntax::GlobalBuild | NpmRangeSyntax::OrderedWildcards
    ) {
        let stripped = strip_build_metadata(&normalized, true);
        if stripped.contains('+') {
            return None;
        }
        stripped
    } else {
        Cow::Borrowed(normalized.as_str())
    };
    let mut atoms = Vec::new();
    // A hyphen range occupies the entire arm in npm grammar. Its endpoints
    // can have partial versions and its combined length can exceed 256.
    if let Some((lower, upper)) = stripped.split_once(" - ") {
        // The npm hyphen separator consumes one normalized space on
        // either side. The endpoint replacement determines whether
        // additional leading prefix whitespace can be discarded.
        let lower = lower.trim_start_matches(' ');
        let upper = if domain == ComparatorDomain::Npm {
            upper.strip_suffix(' ').unwrap_or(upper)
        } else {
            upper
        };
        for (op, endpoint, is_upper) in [(">=", lower, false), ("<=", upper, true)] {
            let endpoint = hyphen_endpoint(version_build(endpoint)?, is_upper)?;
            atoms.push(format!("{op}{endpoint}"));
        }
    } else {
        // npm joins primitive comparator operators to operands before
        // trimming tilde and caret. Preserve that order for inputs such as
        // "^ = 1.2.3" and "~ > 1.2.3".
        let primitive = |token: &str| matches!(token, ">" | ">=" | "<" | "<=" | "=");
        let mut tokens = stripped.split(' ').filter(|token| !token.is_empty());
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
        for comparator in parse_domain_atom(&atom, syntax, domain)?
            .into_iter()
            .flatten()
        {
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

/// Index the interval enclosing each satisfiable alternative. Overlap is
/// necessary, but not sufficient, for npm's comparator-pair intersection:
/// exact prereleases, strict zero bounds and directional ANY behavior still
/// need the original summary predicate.
struct IntersectionIndex<'a> {
    ordered: Vec<&'a IntersectionSet>,
    // Each node stores the index of the greatest upper endpoint within
    // its subtree, or None for an empty subtree.
    max_upper: Vec<Option<usize>>,
    leaf_start: usize,
}

impl<'a> IntersectionIndex<'a> {
    #[cfg(test)]
    fn new(sets: &'a [IntersectionSet]) -> Self {
        Self::from_sets(sets.iter())
    }

    fn from_sets(sets: impl IntoIterator<Item = &'a IntersectionSet>) -> Self {
        let mut ordered: Vec<_> = sets.into_iter().collect();
        // Lower endpoints: absent means negative infinity, inclusive sorts
        // before exclusive at the same version.
        ordered.sort_unstable_by_key(|set| {
            set.lower_endpoint()
                .map(|bound| (&bound.version, !bound.inclusive()))
        });
        let leaf_start = ordered.len().next_power_of_two();
        let mut max_upper = vec![None; leaf_start * 2];
        for i in 0..ordered.len() {
            max_upper[leaf_start + i] = Some(i);
        }
        for node in (1..leaf_start).rev() {
            max_upper[node] = match (max_upper[node * 2], max_upper[node * 2 + 1]) {
                (Some(a), Some(b)) => Some(
                    match (ordered[a].upper_endpoint(), ordered[b].upper_endpoint()) {
                        // An absent upper endpoint is positive infinity.
                        (None, _) => a,
                        (_, None) => b,
                        (Some(left), Some(right)) => {
                            if (&left.version, left.inclusive())
                                >= (&right.version, right.inclusive())
                            {
                                a
                            } else {
                                b
                            }
                        }
                    },
                ),
                (a, b) => a.or(b),
            };
        }
        Self {
            ordered,
            max_upper,
            leaf_start,
        }
    }

    fn any_candidate(
        &self,
        declaration: &IntersectionSet,
        mut predicate: impl FnMut(&IntersectionSet) -> bool,
    ) -> bool {
        let end = self.ordered.partition_point(|set| {
            Comparator::bounds_overlap(set.lower_endpoint(), declaration.upper_endpoint())
        });
        self.query(
            1,
            0,
            self.leaf_start,
            end,
            declaration.lower_endpoint(),
            &mut predicate,
        )
    }

    fn query(
        &self,
        node: usize,
        start: usize,
        width: usize,
        end: usize,
        lower: Option<&Comparator>,
        predicate: &mut impl FnMut(&IntersectionSet) -> bool,
    ) -> bool {
        if start >= end
            || self.max_upper[node].is_none_or(|i| {
                !Comparator::bounds_overlap(lower, self.ordered[i].upper_endpoint())
            })
        {
            return false;
        }
        if width == 1 {
            return predicate(self.ordered[start]);
        }
        let half = width / 2;
        self.query(node * 2, start, half, end, lower, predicate)
            || self.query(node * 2 + 1, start + half, half, end, lower, predicate)
    }
}

/// Exact prereleases require matching prerelease cores in every bound.
/// Keep them and the compatible bound alternatives separately, so a
/// geometric overlap alone does not enumerate ineligible alternatives.
struct PrereleaseIntersectionIndex<'a> {
    ordinary: IntersectionIndex<'a>,
    prerelease_exact: BTreeMap<VersionCore, IntersectionIndex<'a>>,
    prerelease_bounds: BTreeMap<VersionCore, IntersectionIndex<'a>>,
}

impl<'a> PrereleaseIntersectionIndex<'a> {
    fn new(sets: impl IntoIterator<Item = &'a IntersectionSet>) -> Self {
        let mut ordinary = Vec::new();
        let mut exact = BTreeMap::<_, Vec<_>>::new();
        let mut bounds = BTreeMap::<_, Vec<_>>::new();
        for set in sets {
            if let Some(core) = set.exact_prerelease_core() {
                exact.entry(core).or_default().push(set);
            } else {
                ordinary.push(set);
                if let Some(core) = set.common_prerelease {
                    bounds.entry(core).or_default().push(set);
                }
            }
        }
        let indexes = |groups: BTreeMap<VersionCore, Vec<&'a IntersectionSet>>| {
            groups
                .into_iter()
                .map(|(core, sets)| (core, IntersectionIndex::from_sets(sets)))
                .collect()
        };
        Self {
            ordinary: IntersectionIndex::from_sets(ordinary),
            prerelease_exact: indexes(exact),
            prerelease_bounds: indexes(bounds),
        }
    }

    fn any_candidate(
        &self,
        declaration: &IntersectionSet,
        mut predicate: impl FnMut(&IntersectionSet) -> bool,
    ) -> bool {
        let exact = declaration.exact_prerelease_core();
        if let Some(core) = exact {
            return self
                .prerelease_exact
                .get(&core)
                .is_some_and(|index| index.any_candidate(declaration, &mut predicate))
                || self
                    .prerelease_bounds
                    .get(&core)
                    .is_some_and(|index| index.any_candidate(declaration, &mut predicate));
        }
        self.ordinary.any_candidate(declaration, &mut predicate)
            || declaration
                .common_prerelease
                .and_then(|core| self.prerelease_exact.get(&core))
                .is_some_and(|index| index.any_candidate(declaration, &mut predicate))
            // ANY declaration accepts all selector alternatives, including
            // exact prereleases, regardless of the directional reverse rule.
            || (declaration.is_any()
                && self
                    .prerelease_exact
                    .values()
                    .any(|index| index.any_candidate(declaration, &mut predicate)))
    }
}

/// npm treats a strict upper bound on the zero version as incompatible
/// with another nonexact bound. Partition by bound eligibility before
/// geometric and prerelease filtering.
struct RangeIntersectionIndex<'a> {
    without_bounds: PrereleaseIntersectionIndex<'a>,
    ordinary_bounds: PrereleaseIntersectionIndex<'a>,
    strict_zero: PrereleaseIntersectionIndex<'a>,
}

impl<'a> RangeIntersectionIndex<'a> {
    fn new(sets: &'a [IntersectionSet]) -> Self {
        let mut without_bounds = Vec::new();
        let mut ordinary_bounds = Vec::new();
        let mut strict_zero = Vec::new();
        for set in sets {
            if set.bounds_count == 0 {
                without_bounds.push(set);
            } else if set.strict_zero_upper {
                strict_zero.push(set);
            } else {
                ordinary_bounds.push(set);
            }
        }
        Self {
            without_bounds: PrereleaseIntersectionIndex::new(without_bounds),
            ordinary_bounds: PrereleaseIntersectionIndex::new(ordinary_bounds),
            strict_zero: PrereleaseIntersectionIndex::new(strict_zero),
        }
    }

    fn any_candidate(
        &self,
        declaration: &IntersectionSet,
        mut predicate: impl FnMut(&IntersectionSet) -> bool,
    ) -> bool {
        self.without_bounds
            .any_candidate(declaration, &mut predicate)
            || (!declaration.strict_zero_upper
                && self
                    .ordinary_bounds
                    .any_candidate(declaration, &mut predicate))
            || (declaration.bounds_count == 0
                && self.strict_zero.any_candidate(declaration, &mut predicate))
    }
}

fn npm_intersects(selector: &NpmRange, declaration: &NpmRange) -> bool {
    let selector = selector.sets();
    let declaration = declaration.sets();
    if selector.len() <= 1 || declaration.len() <= 1 {
        return declaration
            .iter()
            .any(|a| selector.iter().any(|b| a.intersects(b)));
    }
    let index = RangeIntersectionIndex::new(selector);
    declaration
        .iter()
        .any(|a| index.any_candidate(a, |b| a.intersects(b)))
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

    pub(super) fn covers(&self, other: &Self) -> bool {
        self.range
            .as_ref()
            .is_none_or(|range| range.covers(other.range.as_ref()))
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
    fn strict_native_range_preserves_validity_and_conjunction() {
        for (range, version, accepted) in [
            ("> =1.0.0", "1.2.0", true),
            ("> =1.0.0", "0.9.0", false),
            (">1.0.0 <=1.2.0", "1.2.0", true),
            (">=2.0.0 <1.0.0", "2.1.0", false),
            (">=2.0.0 <1.0.0 || ^4", "4.1.0", true),
            ("^1.0.0-alpha", "1.0.0-alpha.1", true),
            ("^1.0.0", "1.0.0-alpha.1", false),
            ("*", "3.0.0", true),
        ] {
            assert_eq!(
                native_strict_range(range)
                    .unwrap()
                    .satisfies(&version.parse().unwrap()),
                accepted
            );
        }
        assert!(native_strict_range("latest").is_none());
        assert!(native_strict_range("1.0.900719925474100").is_none());
        assert!(native_strict_range("* || 1.0.900719925474100").is_none());
    }

    #[test]
    fn strict_native_override_wildcards_keep_union_conjunctions() {
        for (runner, broad_ranking) in [
            ("12.22.0", true),
            ("12.27.0", true),
            ("12.28.0", false),
            ("12.29.0", false),
        ] {
            let config = WorkspaceConfig::from_pnpm_version(
                &serde_json::json!({}),
                &runner.parse().unwrap(),
            )
            .unwrap();
            let ordered = OverrideRange::new(">*", &config);
            let stable = OverrideRange::new("^1", &config);
            assert!(!ordered.matches_release("1.2.0"));
            assert!(!ordered.matches_release("0.0.0"));
            assert_eq!(ordered.covers(Some(&stable)), broad_ranking);
            let union = OverrideRange::new(">* || ^4", &config);
            assert!(union.matches_release("4.1.0"));
            assert!(!union.matches_release("1.2.0"));
        }
    }

    #[test]
    fn selector_bound_containment_distinguishes_unconditional_ranges_and_tags() {
        for runner in ["12.22.0", "11.28.13"] {
            let config = WorkspaceConfig::from_pnpm_version(
                &serde_json::json!({}),
                &runner.parse().unwrap(),
            )
            .unwrap();
            let any = OverrideRange::new("", &config);
            let tag = OverrideRange::new("latest", &config);
            let other_tag = OverrideRange::new("next", &config);
            let range = OverrideRange::new("^1", &config);
            assert!(any.covers(None));
            assert!(any.covers(Some(&tag)));
            assert!(!range.covers(None));
            assert!(!range.covers(Some(&any)));
            assert!(tag.covers(Some(&tag)));
            assert!(!tag.covers(Some(&other_tag)));
            assert!(!tag.covers(Some(&range)));
            assert!(!range.covers(Some(&tag)));
        }
    }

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
    fn bundled_javascript_range_grammar_changes_at_runner_boundaries() {
        // Source pins in the pnpm release lockfiles agree for npm-resolver
        // and read-package-hook. Verified 7.7.0/7.7.4 against the shipped
        // pnpm 9.15.9/10.34.9 bundles, and 7.8.6 in pnpm 11.28.12.
        for (runner, comparator_build, global_build, ordered_wildcards) in [
            ("9.15.9", false, false, false),
            ("10.28.1", false, false, false),
            ("10.28.2", false, false, false),
            ("10.29.1", true, false, false),
            ("10.34.9", true, false, false),
            ("11.2.2", true, false, false),
            ("11.3.0", true, true, false),
            ("11.6.0", true, true, false),
            ("11.7.0", true, true, true),
            ("11.28.12", true, true, true),
        ] {
            let config = WorkspaceConfig::from_pnpm_version(
                &serde_json::json!({}),
                &runner.parse().unwrap(),
            )
            .unwrap();
            for (text, expected) in [
                ("^1.2+build", comparator_build),
                (">=1.2.3+foo+bar", comparator_build),
                ("1.2.3 +foo", comparator_build),
                ("^ +foo 1.2.3", global_build),
                ("1.0.0 - +build 2.0.0", global_build),
                ("1.x.2", !ordered_wildcards),
                ("x.2", !ordered_wildcards),
                ("=1.x.2", !ordered_wildcards),
                ("^1.x.2", true),
                ("~1.x.2", true),
                ("~>1.x.2", true),
                ("^x.2", true),
                ("x.02", false),
                ("1.x.02", false),
                ("^1.x.02", false),
                ("^1.2.3+foo", true),
                ("1.0.0+build - 2.0.0+other", true),
                ("1.0.0 - 2+build", global_build),
            ] {
                assert_eq!(config.valid_range(text), expected, "{runner}: {text}");
                assert_eq!(
                    config.version_matches(text, Some("1.2.3")),
                    expected,
                    "{runner}: {text}"
                );
                assert_eq!(
                    crate::DependencyRange::parse(text, config.runner_semantics())
                        .zip(crate::DependencyVersion::parse(
                            "1.2.3",
                            config.runner_semantics()
                        ))
                        .is_some_and(|(range, version)| range.matches(&version)),
                    expected,
                    "{runner}: {text}"
                );
                let selector = OverrideRange::new(text, &config);
                assert_eq!(
                    selector.intersects("1.2.3", &DeclarationRange::default()),
                    expected,
                    "{runner}: {text}"
                );
            }
        }
    }

    #[test]
    fn npm_whitespace_and_hyphen_endpoint_grammar_match_node_semver() {
        // Verified with node-semver 7.8.5, used by pnpm 11.20.0.
        for invalid in [
            "1.0.0\u{0085}",
            "\u{0085}1.0.0",
            "1.0.0\u{0085}||2.0.0",
            "1.0.0 - =2.0.0",
            "=1.0.0 - 2.0.0",
            "vv1.0.0 - 2.0.0",
            "1.0.0 - vv2.0.0",
            "1.0.0 - v 2.0.0",
            "1.0.0 - V2.0.0",
        ] {
            assert!(NpmRange::parse(invalid).is_none(), "{invalid}");
        }
        let config =
            WorkspaceConfig::from_pnpm_version(&serde_json::json!({}), &"10.34.9".parse().unwrap())
                .unwrap();
        let selector = OverrideRange::new("^1", &config);
        for invalid in ["1.0.0\u{0085}", "\u{0085}1.0.0"] {
            assert!(!selector.intersects(invalid, &DeclarationRange::default()));
            assert!(!selector.matches_release(invalid));
        }
        for valid in ["v1.0.0 - v2.0.0", "1.0.0 - v2.0.0", "1.0.0 - v*"] {
            let range = NpmRange::parse(valid).unwrap();
            assert!(range.satisfies(&js_semver::Version::parse("2.0.0").unwrap()));
        }
    }

    #[test]
    fn hyphen_range_retains_whitespace_left_by_build_metadata() {
        // npm 7.8.5 first normalizes whitespace, then removes build tokens.
        for invalid in [
            "1.0.0 +build - 2.0.0",
            "1.0.0+build +more - 2.0.0",
            "1.0.0 - +build +more 2.0.0",
            "1.0.0 - 2.0.0 +build +more",
        ] {
            assert!(NpmRange::parse(invalid).is_none(), "{invalid}");
        }
        for valid in [
            "1.0.0  -  2.0.0",
            "1.0.0+build - 2.0.0+other",
            "+build 1.0.0 - 2.0.0",
            "1.0.0 - +build 2.0.0",
            "1.0.0 - 2.0.0 +build",
        ] {
            let range = NpmRange::parse(valid).unwrap();
            for (version, expected) in [
                ("0.9.0", false),
                ("1.0.0", true),
                ("1.5.0", true),
                ("2.0.0", true),
                ("2.0.1", false),
            ] {
                assert_eq!(
                    range.satisfies(&js_semver::Version::parse(version).unwrap()),
                    expected,
                    "{valid}: {version}"
                );
            }
        }
    }

    #[test]
    fn partial_hyphen_endpoints_match_npm_wildcard_grammar() {
        // Independent npm semver 7.8.5 results for partial endpoints.
        for (text, valid, excluded) in [
            ("1.0.0 - +build +more 2", "2.9.0", "3.0.0"),
            ("1.0.0 - +build +more 2.0", "2.0.9", "2.1.0"),
            ("1.0.0 - +build +more 2.x", "2.9.0", "3.0.0"),
            ("1.0.0 - +build +more 2.0.0-alpha", "1.9.0", "2.0.0"),
            ("1.0.0 - 2.x.3", "2.9.0", "3.0.0"),
            ("1.0.0 - 2.*.3", "2.9.0", "3.0.0"),
            ("1.0.0 - 2.1.x-alpha", "2.1.9", "2.2.0"),
            ("1.0.0 - 2.x.x-alpha", "2.9.0", "3.0.0"),
            ("1.0.0 - x.2.3", "5.0.0", "0.9.0"),
            ("1.x.3 - 2.0.0", "1.5.0", "0.9.0"),
        ] {
            let range = NpmRange::parse(text).unwrap();
            assert!(
                range.satisfies(&js_semver::Version::parse(valid).unwrap()),
                "{text}"
            );
            assert!(
                !range.satisfies(&js_semver::Version::parse(excluded).unwrap()),
                "{text}"
            );
        }
        for invalid in [
            "1 - 2.1-alpha",
            "1 - 2.x-alpha",
            "1 - 2.x.3-01",
            "1 - 2.x.03",
            "1 - 2.x.foo",
            "1 - 2.x.3.4",
        ] {
            assert!(NpmRange::parse(invalid).is_none(), "{invalid}");
        }
    }

    #[test]
    fn hyphen_partial_prefixes_follow_npm_synthesized_bounds() {
        // Independent npm semver 7.8.5 oracle: synthesized endpoints
        // discard their captured prefix, full stable endpoints do not.
        for (text, included, excluded) in [
            ("1.0.0 - =2", "2.9.0", "3.0.0"),
            ("1.0.0 - =2.0", "2.0.9", "2.1.0"),
            ("1.0.0 - =2.x", "2.9.0", "3.0.0"),
            ("1.0.0 - ==2", "2.9.0", "3.0.0"),
            ("1.0.0 - vv2", "2.9.0", "3.0.0"),
            ("1.0.0 - v = 2", "2.9.0", "3.0.0"),
            ("1.0.0 - =2.0.0-alpha", "1.9.0", "2.0.0"),
            ("=1 - 2", "1.5.0", "0.9.0"),
        ] {
            let range = NpmRange::parse(text).unwrap();
            assert!(
                range.satisfies(&js_semver::Version::parse(included).unwrap()),
                "{text}"
            );
            assert!(
                !range.satisfies(&js_semver::Version::parse(excluded).unwrap()),
                "{text}"
            );
        }
        for invalid in [
            "1.0.0 - =2.0.0",
            "1.0.0 - vv2.0.0",
            "1.0.0 - v 2.0.0",
            "=1.0.0 - 2",
            "=1.0.0-alpha - 2",
        ] {
            assert!(NpmRange::parse(invalid).is_none(), "{invalid}");
        }
    }

    #[test]
    fn strict_zero_candidate_eligibility_preserves_exact_and_any_alternatives() {
        let selector = NpmRange::parse("<0.0.0-z || 0.0.0-alpha || >=0.0.0-alpha").unwrap();
        let index = RangeIntersectionIndex::new(selector.sets());
        // node-semver 7.8.5's pairwise intersection regards strict-zero
        // and other bound comparators as incompatible. Exact prereleases
        // of the same core and directional ANY remain eligible.
        for (text, expected_count) in [
            ("<0.0.0-beta", 1),
            (">=0.0.0-alpha", 2),
            ("0.0.0-alpha", 3),
            ("*", 3),
        ] {
            let query = NpmRange::parse(text).unwrap();
            let declaration = &query.sets()[0];
            let mut count = 0;
            index.any_candidate(declaration, |candidate| {
                assert!(declaration.intersects(candidate), "{text}");
                count += 1;
                false
            });
            assert_eq!(count, expected_count, "{text}");
            assert!(npm_intersects(&selector, &query));
        }
        let incompatible = NpmRange::parse("<0.0.0-beta || <0.0.0-gamma").unwrap();
        let bounded = NpmRange::parse(">=0.0.0-alpha || >=1.0.0 <2.0.0").unwrap();
        assert!(!npm_intersects(&incompatible, &bounded));
        assert!(!npm_intersects(&bounded, &incompatible));
    }

    #[test]
    fn prerelease_candidate_index_filters_incompatible_bound_cores() {
        // Exact prereleases may match geometrically overlapping bounds
        // only when every bound admits the same prerelease core.
        let selector = NpmRange::parse(
            ">=1.0.0 <2.0.0 || 1.2.0-beta || >=1.2.0-alpha <1.2.0-z || >=1.3.0-alpha <1.3.0-z",
        )
        .unwrap();
        let declaration = NpmRange::parse("1.2.0-beta || 1.4.0-beta").unwrap();
        let index = RangeIntersectionIndex::new(selector.sets());
        let count = |query: &IntersectionSet| {
            let mut count = 0;
            index.any_candidate(query, |_| {
                count += 1;
                false
            });
            count
        };
        assert_eq!(
            declaration.sets().iter().map(count).collect::<Vec<_>>(),
            vec![2, 0]
        );
        assert!(npm_intersects(&selector, &declaration));

        let selector = NpmRange::parse("1.2.0-beta || 1.3.0-beta").unwrap();
        let index = RangeIntersectionIndex::new(selector.sets());
        let stable_bounds = NpmRange::parse(">=1.0.0 <2.0.0").unwrap();
        assert!(!index.any_candidate(&stable_bounds.sets()[0], |_| true));
        let prerelease_bounds = NpmRange::parse(">=1.2.0-alpha <1.2.0-z").unwrap();
        assert!(
            index.any_candidate(&prerelease_bounds.sets()[0], |candidate| prerelease_bounds
                .sets()[0]
                .intersects(candidate))
        );
        let any = NpmRange::parse("*").unwrap();
        assert!(index.any_candidate(&any.sets()[0], |_| true));
    }

    #[test]
    fn indexed_or_ranges_preserve_pairwise_intersection() {
        // Include open and closed touching bounds, exact releases with
        // additional comparators, prereleases and strict zero bounds.
        let ranges = [
            ">=1.0.0 <2.0.0 || >=3.0.0 <4.0.0",
            ">=2.0.0 <3.0.0 || >=4.0.0 <5.0.0",
            ">=2.0.0 <=3.0.0 || >=4.0.0 <5.0.0",
            ">=1.0.0 <=2.0.0 || >=3.0.0 <4.0.0",
            "<1.0.0 || >=5.0.0",
            "1.0.0 || 2.0.0",
            "1.0.0 >=0.5.0 || 2.0.0 >=1.0.0",
            "0.5.0 || 2.0.0-beta",
            "1.0.0 || >=2.0.0-alpha <2.0.0",
            "1.0.0 || >=2.0.0-alpha <2.0.0-alpha.5",
            "0.5.0 || 2.0.0-alpha.2",
            "0.0.0-alpha || <0.0.0",
            "<0.0.0-alpha || >5.0.0",
            "*",
            "<0.0.0-0",
        ];
        // Directional node-semver 7.8.5 intersects(declaration, selector)
        // oracle, with each bit representing one declaration in order.
        let truth = [
            0x236d_u16, 0x206e, 0x206f, 0x236f, 0x3490, 0x236f, 0x236f, 0x2490, 0x2369, 0x2769,
            0x2690, 0x2800, 0x3010, 0x7fff, 0x2000,
        ];
        for (i, left) in ranges.iter().enumerate() {
            let selector = NpmRange::parse(left).unwrap();
            for (j, right) in ranges.iter().enumerate() {
                let declaration = NpmRange::parse(right).unwrap();
                let expected = declaration
                    .sets()
                    .iter()
                    .any(|a| selector.sets().iter().any(|b| a.intersects(b)));
                assert_eq!(
                    expected,
                    truth[i] & (1 << j) != 0,
                    "npm oracle {left} vs {right}"
                );
                assert_eq!(
                    npm_intersects(&selector, &declaration),
                    expected,
                    "{left} vs {right}"
                );
                let index = IntersectionIndex::new(selector.sets());
                for query in declaration.sets() {
                    let mut count = 0;
                    index.any_candidate(query, |_| {
                        count += 1;
                        false
                    });
                    assert_eq!(
                        count,
                        selector
                            .sets()
                            .iter()
                            .filter(|set| {
                                Comparator::bounds_overlap(
                                    query.lower_endpoint(),
                                    set.upper_endpoint(),
                                ) && Comparator::bounds_overlap(
                                    set.lower_endpoint(),
                                    query.upper_endpoint(),
                                )
                            })
                            .count(),
                        "candidate intervals {left} vs {right}"
                    );
                }
            }
        }
    }

    #[test]
    fn interval_index_prunes_disjoint_alternatives() {
        fn candidate_count(index: &IntersectionIndex<'_>, declaration: &IntersectionSet) -> usize {
            let mut count = 0;
            index.any_candidate(declaration, |_| {
                count += 1;
                false
            });
            count
        }
        // Inspect candidate counts rather than a machine-specific runtime.
        // Deliberately reverse selector order to exercise sorted indexing.
        let selector =
            NpmRange::parse(">=7.0.0 <8.0.0 || >=5.0.0 <6.0.0 || >=3.0.0 <4.0.0 || >=1.0.0 <2.0.0")
                .unwrap();
        let declaration =
            NpmRange::parse(">=2.0.0 <3.0.0 || >=4.0.0 <5.0.0 || >=6.0.0 <7.0.0 || >=8.0.0 <9.0.0")
                .unwrap();
        let index = IntersectionIndex::new(selector.sets());
        assert!(
            declaration
                .sets()
                .iter()
                .all(|set| candidate_count(&index, set) == 0)
        );
        assert!(!npm_intersects(&selector, &declaration));

        let touching = NpmRange::parse(">2.0.0 <=3.0.0 || 5.0.0").unwrap();
        assert_eq!(
            touching
                .sets()
                .iter()
                .map(|set| candidate_count(&index, set))
                .collect::<Vec<_>>(),
            vec![1, 1]
        );
        assert!(npm_intersects(&selector, &touching));

        // A wide interval must not force unrelated narrower alternatives
        // into the candidate enumeration.
        let mixed = NpmRange::parse(">=1.0.0 <6.0.0 || 1.5.0 || 2.5.0 || 3.5.0 || 4.5.0").unwrap();
        let query = NpmRange::parse(">=4.0.0 <5.0.0 || >=7.0.0 <8.0.0").unwrap();
        let index = IntersectionIndex::new(mixed.sets());
        assert_eq!(
            query
                .sets()
                .iter()
                .map(|set| candidate_count(&index, set))
                .collect::<Vec<_>>(),
            vec![2, 0]
        );
        assert!(npm_intersects(&mixed, &query));
    }

    #[test]
    fn exact_or_intersection_preserves_mixed_and_prerelease_comparators() {
        // Pairwise truth values independently checked with node-semver 7.8.5.
        for (left, right, expected) in [
            ("1.0.0 || 2.0.0", "2.0.0 || 3.0.0", true),
            ("1.0.0 || 2.0.0", "3.0.0 || 4.0.0", false),
            ("1.0.0 || 2.0.0-alpha", "3.0.0 || 2.0.0-alpha", true),
            ("1.0.0 || 2.0.0-alpha", "3.0.0 || 2.0.0", false),
            ("1.0.0 || >=2.0.0 <3.0.0", "0.5.0 || 2.5.0", true),
            (
                "1.0.0 || >=2.0.0-alpha <2.0.0",
                "0.5.0 || 2.0.0-beta",
                false,
            ),
            (
                "1.0.0 || >=2.0.0-alpha <2.0.0-alpha.5",
                "0.5.0 || 2.0.0-alpha.2",
                true,
            ),
        ] {
            let left = NpmRange::parse(left).unwrap();
            let right = NpmRange::parse(right).unwrap();
            assert_eq!(npm_intersects(&left, &right), expected);
            assert_eq!(npm_intersects(&right, &left), expected);
        }
    }

    #[test]
    fn npm_extended_comparator_sets_match_node_semver_truth_table() {
        // Independent node-semver 7.8.5 reference (pnpm 11.20.0's hooked grammar) for every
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
            WorkspaceConfig::from_pnpm_version(&serde_json::json!({}), &"11.20.0".parse().unwrap())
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
    fn short_and_long_operator_spacing_have_one_grammar() {
        let config =
            WorkspaceConfig::from_pnpm_version(&serde_json::json!({}), &"10.34.9".parse().unwrap())
                .unwrap();
        let selector = OverrideRange::new("1.2.1", &config);
        for declaration in [
            "~ > 1.2.0",
            "~>1.2.0",
            "~ >= 1.2.0",
            "^ = 1.2.0",
            "~ >>1.2.0",
            "~>>1.2.0",
        ] {
            let expected = !declaration.contains(">>");
            for text in [
                declaration.to_owned(),
                format!("{} {declaration}", vec![">=0.1.0"; 35].join(" ")),
            ] {
                assert_eq!(
                    selector.intersects(&text, &DeclarationRange::default()),
                    expected,
                    "{text}"
                );
                let declaration = OverrideRange::new(&text, &config);
                assert_eq!(declaration.matches_release("1.2.1"), expected);
                assert_eq!(selector.intersects_selector(Some(&declaration)), expected);
            }
        }
    }

    #[test]
    fn intersection_summary_preserves_pairwise_npm_comparator_contract() {
        // Reference algorithm deliberately examines every comparator pair,
        // matching npm's Range.intersects separately from the production
        // summary. Include exact prereleases and strict zero uppers, whose
        // pairing rules differ from ordinary interval overlap.
        fn pair(a: Option<&Comparator>, b: Option<&Comparator>) -> bool {
            let Some(a) = a else {
                return true;
            };
            let Some(b) = b else {
                return a.operator != Operator::Equal || a.version.pre_release.is_empty();
            };
            let accepts_exact = |bound: &Comparator, v: &js_semver::Version| {
                bound.test(v) && (v.pre_release.is_empty() || bound.admits_prerelease(v))
            };
            if a.operator == Operator::Equal {
                return accepts_exact(b, &a.version);
            }
            if b.operator == Operator::Equal {
                return accepts_exact(a, &b.version);
            }
            if a.strict_zero_upper() || b.strict_zero_upper() {
                return false;
            }
            if a.upper() == b.upper() {
                return true;
            }
            let (lower, upper) = if a.upper() { (b, a) } else { (a, b) };
            lower.version < upper.version
                || (lower.version == upper.version && lower.inclusive() && upper.inclusive())
        }
        let atoms = [
            "<0.0.0",
            "<0.0.0-beta",
            "<=0.0.0-alpha",
            "0.0.0-alpha",
            "0.0.0",
            ">0.0.0",
            ">0.0.0-0",
            "1.2.0",
            "1.2.0-beta",
            ">=1.2.0-alpha",
            "<=1.2.0-beta",
            ">1.2.0-beta",
            "<2.0.0",
            ">=1.2.0",
            ">1.2.0",
            "<=1.2.0",
            "<1.2.0",
            ">2.0.0",
        ]
        .map(|text| Comparator::parse(text).unwrap());
        let mut sets = vec![vec![None]];
        for i in 0..atoms.len() {
            for j in i..atoms.len() {
                for k in j..atoms.len() {
                    let mut set = vec![
                        Some(atoms[i].clone()),
                        Some(atoms[j].clone()),
                        Some(atoms[k].clone()),
                    ];
                    set.dedup();
                    sets.push(set);
                }
            }
        }
        let summaries: Vec<_> = sets.iter().map(IntersectionSet::from_set).collect();
        for (set, summary) in sets.iter().zip(&summaries) {
            assert_eq!(
                summary.is_some(),
                set.iter().enumerate().all(|(i, c)| {
                    set[..i]
                        .iter()
                        .all(|other| pair(c.as_ref(), other.as_ref()))
                })
            );
        }
        for (set, summary) in sets.iter().zip(&summaries) {
            let Some(summary) = summary else { continue };
            for (other, other_summary) in sets.iter().zip(&summaries) {
                let Some(other_summary) = other_summary else {
                    continue;
                };
                assert_eq!(
                    summary.intersects(other_summary),
                    set.iter()
                        .all(|a| other.iter().all(|b| pair(a.as_ref(), b.as_ref())))
                );
            }
        }
    }

    #[test]
    fn very_large_bound_sets_use_compact_intersection_summary() {
        let ranges = (0..20_000)
            .map(|minor| format!(">=1.{minor}.0"))
            .collect::<Vec<_>>()
            .join(" ");
        let first = NpmRange::parse(&ranges).unwrap();
        let second = NpmRange::parse(&ranges.replace(">=1.", ">=2.")).unwrap();
        assert_eq!(first.sets().len(), 1);
        assert_eq!(first.sets()[0].bounds_count, 20_000);
        assert!(npm_intersects(&first, &second));
        assert!(!npm_intersects(
            &first,
            &NpmRange::parse("<1.19999.0").unwrap()
        ));
        assert!(npm_intersects(
            &first,
            &NpmRange::parse("<=1.19999.0").unwrap()
        ));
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
            WorkspaceConfig::from_pnpm_version(&serde_json::json!({}), &"11.20.0".parse().unwrap())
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
