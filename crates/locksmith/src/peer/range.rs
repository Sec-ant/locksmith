//! Peer ranges use npm comparator sets. pnpm policies also allow prereleases
//! against their release core and, from pnpm 11, ranges inside scheme specs.
use crate::model::manifest::NpmRange;
use node_semver::{Range, Version};
use serde::Serialize;
use std::borrow::Cow;

mod provider_version;

pub(crate) use crate::model::config::PeerVersionMatching;

impl PeerVersionMatching {
    fn native(self) -> bool {
        matches!(
            self,
            Self::Pnpm12
                | Self::Pnpm12Initial
                | Self::Pnpm12BeforeTarballVersions
                | Self::Pnpm12Strict
                | Self::Pnpm12UpdatedWildcards
                | Self::Pnpm12NpmRanges
        )
    }

    /// Native pnpm accepts a literal wildcard for a bound local package even
    /// when its manifest version is absent or unparsable.
    pub(crate) fn accepts_unversioned_provider(self, range: &str) -> bool {
        self.native() && range == "*"
            || self == Self::Pnpm12NpmRanges && NpmRange::parse(range).is_some_and(|r| r.is_any())
    }

    fn parse_range(self, text: &str) -> Option<Alternative> {
        if self == Self::Pnpm12NpmRanges {
            let normalized = NpmRange::parse(text)?;
            if normalized.is_any() {
                return Alternative::parse("*", Some(Self::Pnpm12UpdatedWildcards));
            }
            if normalized.has_wide_bounds() {
                return Some(Alternative {
                    wide: Some(Box::new(normalized)),
                    explicit_prerelease: NpmRange::explicit_prerelease(text),
                    ..Default::default()
                });
            }
        } else if matches!(self, Self::Pnpm12Strict | Self::Pnpm12UpdatedWildcards) {
            // Older native runners validate the range before comparing its
            // original spelling. They can reject a valid partial with a build.
            if text.contains('+') || NpmRange::may_have_wide_bounds(text) {
                crate::model::manifest::native_strict_range(text)?;
            } else {
                NpmRange::parse(text)?;
            }
        }
        Alternative::parse(text, self.native().then_some(self))
    }
}

/// What the lock and configured exceptions say about a peer binding.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Hash)]
#[non_exhaustive]
#[serde(rename_all = "camelCase")]
pub enum PeerStatus {
    /// The requester has no binding for a required peer.
    Missing,
    /// The provider version falls outside the requested range.
    OutOfRange,
    /// Available evidence does not determine whether the binding satisfies the declaration.
    Unknown,
    /// The peer matches an explicit workspace exception. See [`Disposition`] for install-time acceptance.
    Allowed,
}

/// Whether the selected peer policy accepts this binding. Unknown evidence
/// (for example, an external link without its manifest) stays explicit.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Hash)]
#[non_exhaustive]
#[serde(rename_all = "camelCase")]
pub enum Disposition {
    /// The selected package-manager policy accepts the binding.
    Accepted,
    /// The selected policy reports an unmet peer.
    Rejected,
    /// The outcome depends on evidence or a package-manager version the caller did not supply.
    Unknown,
}

/// Evidence missing for a definitive version comparison.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Hash)]
#[non_exhaustive]
#[serde(rename_all = "camelCase")]
pub enum UnknownReason {
    /// The linked or otherwise opaque provider has no known version.
    ProviderVersion,
    /// The requested specifier cannot be compared as a version range.
    OpaqueSpecifier,
    /// Supported pnpm policies disagree and no specific policy was selected.
    PackageManager,
}

pub(crate) struct PeerRange(Vec<ParsedRange>);

impl PeerRange {
    pub(crate) fn new(wanted: &str, mode: PeerVersionMatching) -> Self {
        use PeerVersionMatching::*;
        let policies: &[_] = match mode {
            Unspecified => &[
                Pnpm10,
                Pnpm11,
                Pnpm12,
                Pnpm12Strict,
                Pnpm12UpdatedWildcards,
                Pnpm12NpmRanges,
            ],
            _ => std::slice::from_ref(&mode),
        };
        Self(
            policies
                .iter()
                .map(|&mode| ParsedRange::new(wanted, mode))
                .collect(),
        )
    }

    pub(crate) fn accepts(&self, version: &Version) -> bool {
        self.0.iter().all(|r| r.accepts(version, false))
    }

    /// Installed-lock inspection follows pnpm's own peer-report comparison,
    /// which differs from the resolver's prerequisite check on pnpm 12.
    pub(crate) fn accepts_for_inspection(&self, version: &Version) -> bool {
        self.0.iter().all(|r| r.accepts(version, true))
    }

    pub(crate) fn reports_out_of_range(&self, version: &Version) -> bool {
        matches!(
            self.check(version),
            Some((PeerStatus::OutOfRange, Disposition::Rejected, _))
        )
    }

    pub(crate) fn check(
        &self,
        version: &Version,
    ) -> Option<(PeerStatus, Disposition, Option<UnknownReason>)> {
        consensus(self.0.iter().map(|r| r.check(version)))
    }
}

type Outcome = Option<(PeerStatus, Disposition, Option<UnknownReason>)>;

fn consensus(mut outcomes: impl Iterator<Item = Outcome>) -> Outcome {
    let first = outcomes.next().expect("at least one resolver policy");
    if outcomes.all(|other| other == first) {
        first
    } else {
        Some((
            PeerStatus::Unknown,
            Disposition::Unknown,
            Some(UnknownReason::PackageManager),
        ))
    }
}

struct ParsedRange {
    arms: Vec<Alternative>,
    opaque: bool,
    wildcard: bool,
    mode: PeerVersionMatching,
}

impl ParsedRange {
    fn new(wanted: &str, mode: PeerVersionMatching) -> Self {
        let schemes = mode == PeerVersionMatching::Pnpm11 || mode.native();
        // The older JS resolver strips exactly one leading workspace: prefix.
        let wanted = if schemes {
            wanted
        } else {
            wanted.strip_prefix("workspace:").unwrap_or(wanted)
        };
        let mut result = Self {
            arms: vec![],
            opaque: false,
            wildcard: false,
            mode,
        };
        for arm in wanted.split("||").map(str::trim) {
            let workspace = schemes.then(|| arm.strip_prefix("workspace:")).flatten();
            let spec = workspace.unwrap_or(arm);
            let parsed = mode.parse_range(spec).or_else(|| {
                if !schemes {
                    return None;
                }
                if workspace.is_some() {
                    return mode.parse_range("*");
                }
                let (scheme, body) = spec.split_once(':')?;
                if scheme.is_empty() || scheme == "catalog" {
                    return None;
                }
                mode.parse_range(body)
                    .or_else(|| mode.parse_range(body.rsplit_once('@')?.1))
            });
            if let Some(range) = parsed {
                result.arms.push(range);
            } else {
                result.opaque = true;
                result.wildcard |= schemes && !arm.starts_with("catalog:");
            }
        }
        result
    }

    fn accepts(&self, version: &Version, inspection: bool) -> bool {
        if self.mode == PeerVersionMatching::Pnpm12NpmRanges {
            let mut wide = self
                .arms
                .iter()
                .filter_map(|arm| Some((arm.wide.as_deref()?, arm.explicit_prerelease)))
                .peekable();
            if wide.peek().is_some()
                && let Ok(v) = js_semver::Version::parse(&version.to_string())
                && wide.any(|(range, explicit)| {
                    range.includes_prerelease(&v)
                        || !inspection
                            && !explicit
                            && version.is_prerelease()
                            && range.satisfies(&js_semver::Version::new(v.major, v.minor, v.patch))
                })
            {
                return true;
            }
        }
        if self.mode.native() && inspection {
            return self.arms.iter().any(|arm| {
                let primary = arm
                    .native_primary
                    .as_deref()
                    .unwrap_or(arm.range.as_slice());
                primary.iter().any(|range| range.satisfies(version))
                    || version.is_prerelease()
                        && arm
                            .pnpm12_range
                            .as_ref()
                            .and_then(|(text, cached)| {
                                cached
                                    .get_or_init(|| native_inspection_range(text))
                                    .as_ref()
                            })
                            .is_some_and(|range| range.satisfies_with_prerelease(version, true))
            });
        }
        if !version.is_prerelease() || self.mode == PeerVersionMatching::Semver {
            return self
                .arms
                .iter()
                .any(|arm| arm.range.as_ref().is_some_and(|r| r.satisfies(version)));
        }
        let core = Version::from((version.major(), version.minor(), version.patch()));
        self.arms.iter().any(|arm| {
            let Some(range) = arm.range.as_ref() else {
                return false;
            };
            arm.partial_ceiling
                .as_ref()
                .is_none_or(|upper| core < *upper)
                && range.satisfies_with_prerelease(version, true)
                || !(inspection && self.mode.native())
                    && !arm.explicit_prerelease
                    && range.satisfies(&core)
        })
    }

    fn check(&self, version: &Version) -> Option<(PeerStatus, Disposition, Option<UnknownReason>)> {
        if self.accepts(version, true) {
            return None;
        }
        if self.opaque {
            let disposition = if self.wildcard {
                Disposition::Accepted
            } else if self.mode == PeerVersionMatching::Semver {
                Disposition::Unknown
            } else {
                Disposition::Rejected
            };
            return Some((
                PeerStatus::Unknown,
                disposition,
                Some(UnknownReason::OpaqueSpecifier),
            ));
        }
        Some((PeerStatus::OutOfRange, Disposition::Rejected, None))
    }
}

pub(crate) fn satisfies_semver(version: &Version, wanted: &str) -> bool {
    wanted
        .split("||")
        .map(str::trim)
        .filter_map(|arm| Alternative::parse(arm, None))
        .filter_map(|arm| arm.range)
        .any(|range| range.satisfies(version))
}

fn comparator(text: &str) -> &str {
    if text == ">*" { "<0.0.0-0" } else { text }
}

// Model the native pnpm 12 inspection fallback as comparator intervals.
// The npm parser still governs ordinary semver matching. Native inspection
// first tries that parser and only compares these explicit bounds for a
// prerelease. Keep the specificity separately from the padded numeric version.
#[derive(Clone, Copy)]
enum Operator {
    Bare,
    Gte,
    Lte,
    Gt,
    Lt,
    Caret,
    Tilde,
}

impl Operator {
    fn split(term: &str) -> (Self, &str) {
        use Operator::*;
        [
            (">=", Gte),
            ("<=", Lte),
            (">", Gt),
            ("<", Lt),
            ("^", Caret),
            ("~", Tilde),
        ]
        .into_iter()
        .find_map(|(prefix, operator)| term.strip_prefix(prefix).map(|body| (operator, body)))
        .unwrap_or((Bare, term))
    }
}

/// Keep the operator and operand (or hyphen pair) together in every
/// comparator parser. The native prerelease fallback deliberately uses
/// its own whitespace policy, matching pnpm's separate implementation.
fn comparator_terms(text: &str) -> impl Iterator<Item = Cow<'_, str>> {
    let mut tokens = text.split_whitespace().peekable();
    std::iter::from_fn(move || {
        let token = tokens.next()?;
        Some(
            if matches!(token, ">" | ">=" | "<" | "<=" | "=" | "^" | "~" | "~>")
                && tokens.peek().is_some()
            {
                format!("{token}{}", tokens.next().unwrap()).into()
            } else if tokens.next_if_eq(&"-").is_some() {
                format!("{token} - {}", tokens.next().unwrap_or("")).into()
            } else {
                token.into()
            },
        )
    })
}

fn native_primary(text: &str, mode: PeerVersionMatching) -> Option<Vec<Range>> {
    let updated = matches!(
        mode,
        PeerVersionMatching::Pnpm12UpdatedWildcards | PeerVersionMatching::Pnpm12NpmRanges
    );
    // The native parser can skip a standalone equals sign. An attached
    // second equals sign stays part of the comparator it is trying to read.
    let input = text
        .strip_prefix('=')
        .filter(|rest| rest.starts_with(char::is_whitespace))
        .unwrap_or(text);
    let mut terms = comparator_terms(input).peekable();
    let mut bounds: Vec<Range> = Vec::new();
    while let Some(term) = terms.next() {
        let (operator, body) = Operator::split(&term);
        // The native fork represents a wildcard major by an explicit
        // stable zero lower bound, except for ordered comparisons.
        let body = body
            .strip_prefix('=')
            .unwrap_or(body)
            .trim_start_matches('v');
        // A hyphen pair contains a meaningful opposite endpoint; keep
        // it intact rather than treating its left endpoint as an open range.
        let wildcard_major = !term.contains(" - ")
            && (updated || !matches!(operator, Operator::Caret | Operator::Tilde))
            && body
                .split('.')
                .next()
                .is_some_and(|part| matches!(part, "*" | "x" | "X"));
        let normalized = wildcard_major
            .then(|| match (operator, updated) {
                (Operator::Gt | Operator::Lt, true) => Cow::Borrowed("<0.0.0-0"),
                (Operator::Gt | Operator::Lt, false) => {
                    let mut components: Vec<_> = body
                        .split('.')
                        .take(3)
                        .map(|part| {
                            if matches!(part, "*" | "x" | "X") {
                                "0"
                            } else {
                                part
                            }
                        })
                        .collect();
                    components.resize(3, "0");
                    let prefix = if matches!(operator, Operator::Gt) {
                        ">"
                    } else {
                        "<"
                    };
                    Cow::Owned(format!("{prefix}{}", components.join(".")))
                }
                _ => Cow::Borrowed(">=0.0.0"),
            })
            .or_else(|| {
                // The updated fork stops parsing a caret/tilde partial at
                // its first wildcard, ignoring any subsequent components.
                let prefix = match (updated, operator) {
                    (true, Operator::Caret) => "^",
                    (true, Operator::Tilde) => "~",
                    _ => return None,
                };
                let parts: Vec<_> = body.split('.').collect();
                let index = parts
                    .iter()
                    .position(|part| matches!(*part, "*" | "x" | "X"))?;
                (index > 0).then(|| format!("{prefix}{}", parts[..index].join(".")).into())
            });
        // Most declarations are an ordinary single comparator. Reuse the
        // npm range already parsed, instead of allocating another range.
        if bounds.is_empty() && terms.peek().is_none() && normalized.is_none() && term == text {
            return None;
        }
        let Some(range) = Range::parse(normalized.as_deref().unwrap_or(&term)).ok() else {
            continue;
        };
        // Native pnpm folds adjacent bounds, retaining both when their
        // intersection is empty. This differs from npm conjunctions.
        if let Some(previous) = bounds.pop() {
            if let Some(intersection) = previous.intersect(&range) {
                bounds.push(intersection);
                continue;
            }
            bounds.push(previous);
        }
        bounds.push(range);
    }
    (!bounds.is_empty()).then_some(bounds)
}

fn native_comparator(term: &str) -> Option<Range> {
    use Operator::*;
    let (operator, body) = Operator::split(term);
    let specificity = body
        .split('.')
        .take(3)
        .take_while(|component| {
            let head = component.split(['-', '+']).next().unwrap_or_default();
            !head.is_empty() && !head.chars().all(|c| matches!(c, '*' | 'x' | 'X'))
        })
        .count();
    if specificity == 0 {
        return Range::parse(">=0.0.0-0").ok();
    }

    let mut parts: Vec<_> = body
        .split('.')
        .take(3)
        .map(|part| part.replace(['x', 'X', '*'], "0"))
        .collect();
    let normalized = if parts
        .iter()
        .all(|part| part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        parts.resize(3, "0".to_owned());
        parts.extend(body.split('.').skip(3).map(str::to_owned));
        parts.join(".")
    } else {
        body.to_owned()
    };
    let version = Version::parse(&normalized).ok()?;
    let (major, minor, patch) = (version.major(), version.minor(), version.patch());
    let derived = |major: u64, minor: u64, patch: u64| format!("{major}.{minor}.{patch}-0");
    let next = || {
        if specificity >= 2 {
            minor.checked_add(1).map(|minor| derived(major, minor, 0))
        } else {
            major.checked_add(1).map(|major| derived(major, 0, 0))
        }
    };
    let bound = match operator {
        Bare if specificity == 3 => format!("={version}"),
        Bare | Tilde => format!(">={version} <{}", next()?),
        Gte => format!(">={version}"),
        Gt if specificity == 3 => format!(">{version}"),
        Gt => format!(">={}", next()?),
        Lte if specificity == 3 => format!("<={version}"),
        Lte => format!("<{}", next()?),
        Lt if specificity == 3 => format!("<{version}"),
        Lt => format!("<{}", derived(major, minor, patch)),
        Caret => {
            let upper = if specificity == 1 || major > 0 {
                derived(major.checked_add(1)?, 0, 0)
            } else if specificity == 2 || minor > 0 {
                derived(0, minor.checked_add(1)?, 0)
            } else {
                derived(0, 0, patch.checked_add(1)?)
            };
            format!(">={version} <{upper}")
        }
    };
    Range::parse(&bound).ok()
}

fn native_inspection_range(text: &str) -> Option<Range> {
    let hyphen;
    let text = if let Some((start, end)) = text.split_once(" - ") {
        hyphen = format!(">={} <={}", start.trim(), end.trim());
        &hyphen
    } else {
        text
    };
    let mut terms = text.split_whitespace().map(native_comparator);
    let first = terms.next().unwrap_or_else(|| native_comparator("*"))?;
    terms.try_fold(first, |range, term| range.intersect(&term?))
}

#[derive(Default)]
struct Alternative {
    // npm can express bounds above nodejs-semver 7's numeric limit.
    wide: Option<Box<NpmRange>>,
    // None denotes an empty npm intersection or a native-only parsed arm.
    range: Option<Range>,
    partial_ceiling: Option<Version>,
    explicit_prerelease: bool,
    native_primary: Option<Vec<Range>>,
    pnpm12_range: Option<(Box<str>, std::sync::OnceLock<Option<Range>>)>,
}

impl Alternative {
    fn parse(text: &str, native: Option<PeerVersionMatching>) -> Option<Self> {
        let whole = comparator(text);
        let native_primary = native.and_then(|mode| native_primary(text, mode));
        let mut range = match Range::parse(whole) {
            Ok(range) => Some(range),
            // Native inspection has an independently parsed comparator set.
            // Do not treat a native-only arm as an opaque wildcard or use
            // native disjunctions to choose new, unresolved package pins.
            Err(_)
                if native_primary.is_some()
                    || matches!(
                        native,
                        Some(
                            PeerVersionMatching::Pnpm12Strict
                                | PeerVersionMatching::Pnpm12UpdatedWildcards
                                | PeerVersionMatching::Pnpm12NpmRanges
                        )
                    ) =>
            {
                None
            }
            Err(_) => return None,
        };
        let mut partial_ceiling: Option<Version> = None;
        let mut explicit_prerelease = false;
        for term in comparator_terms(text) {
            let normalized = comparator(&term);
            if normalized != whole
                && let Ok(part) = Range::parse(normalized)
            {
                range = range.and_then(|r| r.intersect(&part));
            }
            if term.contains('-') {
                explicit_prerelease |= term.split_whitespace().any(|part| {
                    Version::parse(part.trim_start_matches(['<', '>', '=', '~', '^']))
                        .is_ok_and(|v| v.is_prerelease())
                });
            }
            if let Some(body) = term.strip_prefix('<')
                && !body.is_empty()
                && !body.starts_with('=')
                && Version::parse(body).is_err()
            {
                // npm expands <2 (and <2.x) to <2.0.0-0, excluding 2.0.0-beta.
                // An explicit <2.0.0 includes prereleases of 2.0.0.
                if let Some(minimum) = Range::parse(body).ok().and_then(|r| r.min_version())
                    && partial_ceiling.as_ref().is_none_or(|v| minimum < *v)
                {
                    partial_ceiling = Some(minimum);
                }
            }
        }
        Some(Self {
            wide: None,
            range,
            partial_ceiling,
            explicit_prerelease,
            native_primary,
            pnpm12_range: native.map(|_| (text.into(), std::sync::OnceLock::new())),
        })
    }
}

#[cfg(test)]
mod prerelease_policies {
    use super::*;

    #[test]
    fn native_primary_and_prerelease_fallback_preserve_the_runner_dialect() {
        let old = PeerVersionMatching::for_pnpm(Some(&Version::parse("12.21.0").unwrap()));
        let strict = PeerVersionMatching::for_pnpm(Some(&Version::parse("12.22.0").unwrap()));
        assert_eq!(old, PeerVersionMatching::Pnpm12);
        assert_eq!(strict, PeerVersionMatching::Pnpm12Strict);
        let later = PeerVersionMatching::for_pnpm(Some(&Version::parse("12.29.0").unwrap()));
        let stable = Version::parse("1.0.0").unwrap();
        for wanted in ["^v*", "~v*"] {
            assert!(
                PeerRange::new(wanted, strict).check(&stable).is_some(),
                "{wanted}"
            );
            assert!(
                PeerRange::new(wanted, later).accepts_for_inspection(&stable),
                "{wanted}"
            );
        }
        for mode in [old, strict] {
            for wildcard in ["*", "x", "X", "*.*"] {
                for (operator, stable_zero, stable_later) in [
                    (">", false, true),
                    ("<=", true, true),
                    ("<", false, false),
                    (">=", true, true),
                ] {
                    for separator in ["", " "] {
                        let wanted = format!("{operator}{separator}{wildcard}");
                        let range = PeerRange::new(&wanted, mode);
                        assert_eq!(
                            range.accepts_for_inspection(&Version::parse("0.0.0").unwrap()),
                            stable_zero,
                            "{wanted}"
                        );
                        assert_eq!(
                            range.accepts_for_inspection(&Version::parse("2.0.0").unwrap()),
                            stable_later,
                            "{wanted}"
                        );
                    }
                }
            }
        }
        // Before the updated wildcard parser, ordered wildcard-major
        // comparators preserve their numeric tail.
        for (wanted, accepted) in [(">x.1.2", false), ("<x.1.2", true)] {
            assert_eq!(
                PeerRange::new(wanted, old)
                    .accepts_for_inspection(&Version::parse("0.1.0").unwrap()),
                accepted
            );
        }
        // Native 12.22 applies strict npm grammar before native matching;
        // a rejected mixed hyphen arm is reported as opaque/accepted,
        // not a definite mismatch. Earlier runners interpret it loosely.
        let version = Version::parse("2.0.0").unwrap();
        assert_eq!(
            PeerRange::new("* 0 - 1", old).check(&version),
            Some((PeerStatus::OutOfRange, Disposition::Rejected, None))
        );
        assert_eq!(
            PeerRange::new("* 0 - 1", strict).check(&version),
            Some((
                PeerStatus::Unknown,
                Disposition::Accepted,
                Some(UnknownReason::OpaqueSpecifier)
            ))
        );
    }

    #[test]
    fn updated_native_wildcard_bounds_preserve_composed_peer_ranges() {
        let earlier = PeerVersionMatching::for_pnpm(Some(&Version::parse("12.27.0").unwrap()));
        assert_eq!(earlier, PeerVersionMatching::Pnpm12Strict);
        for runner in ["12.28.0", "12.29.0"] {
            let mode = PeerVersionMatching::for_pnpm(Some(&Version::parse(runner).unwrap()));
            assert_eq!(mode, PeerVersionMatching::Pnpm12UpdatedWildcards);
            for wildcard in ["*", "x", "X", "*.*"] {
                for separator in ["", " "] {
                    let greater = format!(">{separator}{wildcard}");
                    let range = PeerRange::new(&greater, mode);
                    assert!(!range.accepts_for_inspection(&Version::parse("1.0.0").unwrap()));
                    assert!(range.accepts_for_inspection(&Version::parse("1.0.0-beta").unwrap()));
                    assert!(
                        PeerRange::new(&greater, earlier)
                            .accepts_for_inspection(&Version::parse("1.0.0").unwrap())
                    );
                    let combined = format!("* {greater}");
                    assert!(
                        PeerRange::new(&combined, mode)
                            .accepts_for_inspection(&Version::parse("0.0.0").unwrap())
                    );
                    let combined = format!("{greater} >=1");
                    let range = PeerRange::new(&combined, mode);
                    assert!(!range.accepts_for_inspection(&Version::parse("0.0.0").unwrap()));
                    assert!(range.accepts_for_inspection(&Version::parse("1.0.0").unwrap()));
                }
            }
        }
    }

    #[test]
    fn updated_partial_wildcards_have_native_inspection_evidence() {
        let mode = PeerVersionMatching::Pnpm12UpdatedWildcards;
        for prefix in ["^", "~"] {
            for wildcard in ["*", "x", "X"] {
                let range = PeerRange::new(&format!("{prefix}1.{wildcard}.3"), mode);
                assert!(range.accepts_for_inspection(&Version::parse("1.2.3").unwrap()));
                assert!(!range.accepts_for_inspection(&Version::parse("2.0.0").unwrap()));
                assert!(!range.accepts_for_inspection(&Version::parse("0.0.0-alpha.1").unwrap()));
            }
        }
    }

    #[test]
    fn pnpm12_unbounded_ranges_accept_zero_prereleases() {
        let version = Version::parse("0.0.0-experimental.1").unwrap();
        for wanted in [
            "*",
            "x",
            "X",
            "*.*",
            "*.0",
            "x.1.2",
            "x.X.*",
            "workspace:*",
            "workspace:../local",
            "npm:*",
            "npm:host@*",
            "^2 || *",
            "* <1.0.0",
            "* *",
            ">=*",
            ">*",
        ] {
            let range = PeerRange::new(wanted, PeerVersionMatching::Pnpm12);
            assert!(range.accepts_for_inspection(&version), "{wanted}");
        }
        for wanted in [
            "0.x",
            "^0.0.0",
            ">=0.0.0",
            "* >=0.0.0",
            "* ^0",
            "* ^0.0",
            "* ^0.x",
            "* ^0.X.0",
            "* =*",
            "* =0",
            "* 0.x",
            "* ~0",
        ] {
            let range = PeerRange::new(wanted, PeerVersionMatching::Pnpm12);
            assert!(!range.accepts_for_inspection(&version), "{wanted}");
        }
    }

    #[test]
    fn native_comparator_policy_preserves_operator_specific_bounds() {
        for (wanted, provider, accepted) in [
            ("", "0.0.0-alpha.1", true),
            ("1.2.3", "1.2.3-alpha.1", false),
            ("1.2", "1.2.0-alpha.1", false),
            ("~1", "1.9.0-alpha.1", true),
            (">=1", "1.0.0-alpha.1", false),
            (">1.2.3", "1.2.4-alpha.1", true),
            (">1.2", "1.3.0-alpha.1", true),
            ("<=1.2.3", "1.2.3-alpha.1", true),
            ("<=1.2", "1.3.0-alpha.1", false),
            ("<1.2.3", "1.2.3-alpha.1", true),
            ("<1.2", "1.2.0-alpha.1", false),
            ("^1.2.3", "1.3.0-alpha.1", true),
            ("^0.1", "0.1.1-alpha.1", true),
            ("^0.0.1", "0.0.1-alpha.1", false),
            ("1.0.0 - 2.0.0", "2.0.0-alpha.1", true),
            ("*=*", "0.0.0-alpha.1", false),
        ] {
            let version = Version::parse(provider).unwrap();
            assert_eq!(
                native_inspection_range(wanted)
                    .is_some_and(|r| r.satisfies_with_prerelease(&version, true)),
                accepted,
                "{wanted}"
            );
        }
    }

    #[test]
    fn native_resolution_and_installed_peer_reporting_use_distinct_comparisons() {
        let range = PeerRange::new("^1", PeerVersionMatching::Pnpm12);
        let lower_bound = Version::parse("1.0.0-rc.1").unwrap();
        let inside = Version::parse("1.4.0-rc.1").unwrap();
        assert!(range.accepts(&lower_bound));
        assert!(!range.accepts_for_inspection(&lower_bound));
        assert!(range.accepts(&inside));
        assert!(range.accepts_for_inspection(&inside));
    }
}
