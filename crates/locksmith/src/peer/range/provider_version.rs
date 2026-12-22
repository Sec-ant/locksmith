use super::{
    Disposition, Outcome, ParsedRange, PeerRange, PeerStatus, PeerVersionMatching, UnknownReason,
    Version, consensus,
};
use std::borrow::Cow;

impl PeerRange {
    /// Positive or negative resolution evidence for a provider with a known
    /// version. An opaque selector or disagreement between supported runners
    /// can leave the assignment unverified.
    pub(crate) fn accepts_provider(
        &self,
        wanted: &str,
        raw_version: &str,
        parsed: Option<&Version>,
        tarball: Option<&str>,
    ) -> Option<bool> {
        match self.check_provider(wanted, raw_version, parsed, tarball) {
            Some((_, Disposition::Rejected, _)) => Some(false),
            Some((_, Disposition::Unknown, _)) => None,
            _ => {
                if let Some(v) = parsed
                    && !(tarball.is_some() && self.0.iter().all(|r| r.mode.uses_tarball_locator()))
                {
                    // An opaque selector can suppress a warning. Resolving a
                    // semver provider requires positive compatibility evidence.
                    return self.accepts(v).then_some(true);
                }
                Some(true)
            }
        }
    }

    /// The native installer compares the complete normalized selector with an
    /// unparseable provider. Before 12.7 it uses the local tarball locator.
    pub(crate) fn check_provider(
        &self,
        wanted: &str,
        version: &str,
        parsed: Option<&Version>,
        tarball: Option<&str>,
    ) -> Outcome {
        use PeerVersionMatching::*;
        if tarball.is_none()
            && let Some(v) = parsed
        {
            return self.check(v);
        }
        consensus(self.0.iter().flat_map(|range| {
            // The ordinary semver comparators are identical for these early
            // policies. Only source/selector spelling can distinguish them.
            let early = (self.0.len() > 1 && range.mode == Pnpm12)
                .then_some([Pnpm12Initial, Pnpm12BeforeTarballVersions])
                .into_iter()
                .flatten();
            std::iter::once(range.mode).chain(early).map(move |mode| {
                let locator = tarball.filter(|_| mode.uses_tarball_locator());
                if locator.is_none()
                    && let Some(v) = parsed
                {
                    return range.check(v);
                }
                range.check_unparsed(mode, wanted, locator.unwrap_or(version))
            })
        }))
    }
}

impl PeerVersionMatching {
    fn uses_tarball_locator(self) -> bool {
        matches!(
            self,
            Self::Pnpm12Initial | Self::Pnpm12BeforeTarballVersions
        )
    }
}

impl ParsedRange {
    fn check_unparsed(&self, mode: PeerVersionMatching, wanted: &str, raw: &str) -> Outcome {
        let accepted = mode.native() && {
            let comparable = if wanted.contains("||") {
                Cow::Owned(
                    wanted
                        .split("||")
                        .map(|arm| comparable_arm(mode, arm.trim()))
                        .collect::<Vec<_>>()
                        .join(" || "),
                )
            } else {
                Cow::Borrowed(comparable_arm(mode, wanted))
            };
            comparable == "*" || comparable == raw
        };
        if self.opaque {
            let disposition = if accepted {
                Disposition::Accepted
            } else if mode == PeerVersionMatching::Semver {
                Disposition::Unknown
            } else {
                Disposition::Rejected
            };
            Some((
                PeerStatus::Unknown,
                disposition,
                Some(UnknownReason::OpaqueSpecifier),
            ))
        } else if accepted {
            None
        } else {
            Some((PeerStatus::OutOfRange, Disposition::Rejected, None))
        }
    }
}

fn comparable_arm(mode: PeerVersionMatching, arm: &str) -> &str {
    let nonempty_range = |s: &str| {
        !s.trim().is_empty()
            && !(mode == PeerVersionMatching::Pnpm12NpmRanges
                && mode.accepts_unversioned_provider(s))
            && mode.parse_range(s).is_some()
    };
    if arm.trim().is_empty() || mode.accepts_unversioned_provider(arm) {
        return "*";
    }
    if let Some(body) = arm.strip_prefix("workspace:") {
        return if mode == PeerVersionMatching::Pnpm12Initial || nonempty_range(body) {
            body
        } else {
            "*"
        };
    }
    if arm.contains("catalog:") || arm.contains("workspace:") || mode.parse_range(arm).is_some() {
        return arm;
    }
    if let Some((scheme, body)) = arm.split_once(':')
        && !scheme.is_empty()
    {
        if nonempty_range(body) {
            return body;
        }
        if let Some((name, range)) = body.rsplit_once('@')
            && !name.is_empty()
            && nonempty_range(range)
        {
            return range;
        }
    }
    "*"
}
