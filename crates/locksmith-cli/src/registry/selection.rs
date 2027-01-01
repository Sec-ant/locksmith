use super::{Packument, Registry};
use crate::status::Result;
use jiff::Timestamp;
use locksmith::{DependencyRange, DependencyVersion, RunnerSemantics};
use serde::Deserialize;
use serde_json::Value;

fn deprecated(publication: &serde_json::value::RawValue) -> Result<bool> {
    #[derive(Deserialize)]
    struct Status {
        deprecated: Option<Value>,
    }
    match serde_json::from_str::<Status>(publication.get())?.deprecated {
        None => Ok(false),
        Some(Value::Bool(flag)) => Ok(flag),
        Some(Value::String(message)) => Ok(!message.is_empty()),
        Some(_) => Err("expected a deprecation message or boolean in registry metadata".into()),
    }
}

struct Exclusion {
    package: glob::Pattern,
    versions: Option<Vec<String>>,
}

pub(super) struct Exclusions {
    rules: Vec<Exclusion>,
    error: Option<String>,
}

impl Exclusions {
    pub(super) fn compile(policy: &Value) -> Self {
        let mut rules = Vec::new();
        let error = (|| -> Result<()> {
            if policy.is_null() {
                return Ok(());
            }
            for item in policy
                .as_array()
                .ok_or("registry policy exclusions must be a list")?
            {
                let pattern = item
                    .as_str()
                    .ok_or("expected a package selector in registry policy")?;
                let (package, versions) = pattern
                    .rsplit_once('@')
                    .filter(|(package, _)| !package.is_empty())
                    .map_or((pattern, None), |(package, range)| (package, Some(range)));
                rules.push(Exclusion {
                    package: glob::Pattern::new(package)?,
                    versions: versions
                        .map(|v| v.split("||").map(|v| v.trim().to_owned()).collect()),
                });
            }
            Ok(())
        })()
        .err()
        .map(|error| error.to_string());
        Self { rules, error }
    }

    fn matches(&self, name: &str, version: &str) -> Result<bool> {
        for rule in &self.rules {
            if rule.package.matches(name)
                && rule
                    .versions
                    .as_ref()
                    .is_none_or(|versions| versions.iter().any(|v| v == version))
            {
                return Ok(true);
            }
        }
        // An earlier match takes precedence over a later invalid selector.
        if let Some(error) = &self.error {
            return Err(error.as_str().into());
        }
        Ok(false)
    }
}

impl Packument {
    fn publish_time(&self, version: &str) -> Option<&Value> {
        self.time
            .get(version)
            .filter(|v| !v.is_null() && v.as_str() != Some(""))
    }
}

/// Keep the registry key associated with the version used for ranking.
struct Candidate<'p> {
    raw: &'p str,
    parsed: DependencyVersion,
}

impl<'p> Candidate<'p> {
    fn parse(
        raw: &'p str,
        runner: RunnerSemantics<'_>,
        range: Option<&DependencyRange>,
    ) -> Option<Self> {
        let parsed = DependencyVersion::parse(raw, runner)?;
        range
            .is_none_or(|r| r.matches(&parsed))
            .then_some(Self { raw, parsed })
    }
}

impl Registry {
    fn old_enough(&self, doc: &Packument, candidate: &Candidate<'_>) -> Result<bool> {
        let version = candidate.raw;
        if self.min_age == 0 || self.age_exclusions.matches(&doc.name, version)? {
            return Ok(true);
        }
        let published = match doc.publish_time(version) {
            // Decide whether an undated release is allowed only if it wins.
            None => return Ok(true),
            Some(Value::String(date)) => date.parse::<Timestamp>()?,
            Some(Value::Number(num)) => {
                let raw = num
                    .as_i64()
                    .ok_or_else(|| format!("invalid publish time for {}@{version}", doc.name))?;
                if !(-999_999_999_999..=999_999_999_999).contains(&raw) {
                    Timestamp::from_millisecond(raw)?
                } else {
                    Timestamp::from_second(raw)?
                }
            }
            Some(_) => {
                return Err(format!("invalid publish time for {}@{version}", doc.name).into());
            }
        };
        let seconds = i64::try_from(self.min_age.saturating_mul(60)).unwrap_or(i64::MAX);
        Ok(self
            .now
            .checked_sub(jiff::SignedDuration::from_secs(seconds))
            .is_ok_and(|cutoff| published <= cutoff))
    }

    /// Repoint an eligible tag removed by minimumReleaseAge. Only `latest`
    /// may move to an earlier major. Ignore dates outside the requested range.
    fn tag_target<'p>(
        &self,
        doc: &'p Packument,
        tag: &str,
        target: Candidate<'p>,
        range: Option<&DependencyRange>,
        mut eligible: impl FnMut(&Candidate<'p>) -> Result<bool>,
    ) -> Result<Option<Candidate<'p>>> {
        if eligible(&target)? {
            return Ok(Some(target));
        }
        let runner = self.runner_semantics();
        if !runner.prefers_same_major_tag_fallback() {
            return Ok(None);
        }
        let mut best: Option<((bool, bool, bool), Candidate<'p>)> = None;
        for (raw, manifest) in &doc.versions {
            let Some(candidate) = Candidate::parse(raw, runner, range) else {
                continue;
            };
            // Use the same parsed version for membership, channel and ordering.
            // A runner can support wider components than node_semver parses.
            let version = &candidate.parsed;
            let same_major = version.major() == target.parsed.major();
            let same_kind = version.is_prerelease() == target.parsed.is_prerelease();
            if *version > target.parsed
                || (!same_major && (tag != "latest" || !same_kind))
                || (!same_kind && target.parsed.is_prerelease())
                || !eligible(&candidate)?
            {
                continue;
            }
            // Prefer a non-deprecated release, then the target major,
            // then a stable release when the target was stable.
            let rank = (!deprecated(manifest)?, same_major, same_kind);
            if best
                .as_ref()
                .is_none_or(|(old_rank, old)| (rank, version) > (*old_rank, &old.parsed))
            {
                best = Some((rank, candidate));
            }
        }
        Ok(best.map(|(_, choice)| choice))
    }

    pub(super) fn select<'p>(
        &self,
        doc: &'p Packument,
        specifier: &str,
        direct: bool,
        ui: &crate::ui::Ui,
    ) -> Result<&'p str> {
        let mode = self.settings.config["resolutionMode"]
            .as_str()
            .unwrap_or("highest");
        if !matches!(mode, "highest" | "lowest-direct") {
            return Err(format!(
                "registry resolutionMode {mode} requires additional resolution context"
            )
            .into());
        }
        let runner = self.runner_semantics();
        let range = DependencyRange::parse(specifier, runner);
        let lowest = direct && mode == "lowest-direct" && range.is_some();
        let pick = |age_filter: bool| -> Result<Option<&'p str>> {
            let eligible =
                |v: &Candidate<'_>| -> Result<bool> { Ok(!age_filter || self.old_enough(doc, v)?) };
            // An exact npm release can exceed the native range parser's
            // domain. A tag may also have a spurious same-named versions key.
            if range.is_none()
                && let Some(parsed) = DependencyVersion::parse_exact_npm(specifier)
            {
                let Some((raw, _)) = doc.versions.get_key_value(specifier) else {
                    return Ok(None);
                };
                let exact = Candidate { raw, parsed };
                return Ok(eligible(&exact)?.then_some(exact.raw));
            }
            let tag = if range.is_some() { "latest" } else { specifier };
            let wildcard = specifier == "*";
            let tag_range = range.as_ref().filter(|_| !wildcard);
            let mut tagged = doc
                .tags
                .get(tag)
                .filter(|v| !lowest && doc.versions.contains_key(*v))
                .and_then(|v| Candidate::parse(v, runner, tag_range));
            let mut prerelease_error = None;
            let mut resolve_tag = |target: Candidate<'p>| -> Result<Option<Candidate<'p>>> {
                let stable_tag = !target.parsed.is_prerelease();
                let candidate = self.tag_target(doc, tag, target, tag_range, |v| {
                    match eligible(v) {
                        // A same-major prerelease can outrank an earlier major
                        // when repointing latest. Its date cannot invalidate
                        // an available stable match for '*'.
                        Err(error) if wildcard && stable_tag && v.parsed.is_prerelease() => {
                            prerelease_error.get_or_insert(error);
                            Ok(false)
                        }
                        result => result,
                    }
                })?;
                if let Some(v) = &candidate
                    && range.is_some()
                    && deprecated(&doc.versions[v.raw])?
                {
                    return Ok(None);
                }
                Ok(candidate)
            };
            // A prerelease tag can only fall back to other prereleases. For
            // '*' postpone that whole branch until stable matches run out.
            let mut wildcard_prerelease = None;
            if let Some(target) = tagged.take_if(|v| !wildcard || !v.parsed.is_prerelease())
                && let Some(choice) = resolve_tag(target)?
            {
                if !wildcard || !choice.parsed.is_prerelease() {
                    return Ok(Some(choice.raw));
                }
                // A young stable tag can itself be repointed to a prerelease.
                wildcard_prerelease = Some(choice.raw);
            }
            let Some(range) = &range else {
                return Ok(None);
            };
            // The common path only inspects version keys. Decode the deprecated
            // field if the best available release carries a deprecation notice.
            enum Pass {
                Matching,
                NonDeprecated,
                Prerelease,
            }
            let best = |pass: Pass| -> Result<Option<&'p str>> {
                let mut result: Option<Candidate<'_>> = None;
                let prerelease = matches!(pass, Pass::Prerelease);
                let required = (!prerelease).then_some(range);
                for (version, manifest) in &doc.versions {
                    let Some(candidate) = Candidate::parse(version, runner, required) else {
                        continue;
                    };
                    if prerelease && !candidate.parsed.is_prerelease()
                        || result.as_ref().is_some_and(|old| {
                            if lowest {
                                candidate.parsed >= old.parsed
                            } else {
                                candidate.parsed <= old.parsed
                            }
                        })
                        || !eligible(&candidate)?
                    {
                        continue;
                    }
                    if matches!(pass, Pass::NonDeprecated) && deprecated(manifest)? {
                        continue;
                    }
                    result = Some(candidate);
                }
                Ok(result.map(|v| v.raw))
            };
            if let Some(version) = best(Pass::Matching)? {
                if !lowest && deprecated(&doc.versions[version])? {
                    return Ok(best(Pass::NonDeprecated)?.or(Some(version)));
                }
                return Ok(Some(version));
            }
            if lowest && wildcard {
                return best(Pass::Prerelease);
            }
            if let Some(target) = tagged {
                return Ok(resolve_tag(target)?.map(|v| v.raw));
            }
            if let Some(error) = prerelease_error {
                return Err(error);
            }
            Ok(wildcard_prerelease)
        };
        let mut selected = pick(self.min_age > 0)?;
        let strict = self.settings.config["minimumReleaseAgeStrict"]
            .as_bool()
            .unwrap_or(self.settings.config.get("minimumReleaseAge").is_some());
        if selected.is_none() && self.min_age > 0 && !strict {
            selected = pick(false)?;
        }
        let selected = selected.ok_or_else(|| {
            format!(
                "no eligible registry version of {} satisfies {specifier}",
                doc.name
            )
        })?;
        if self.min_age > 0
            && doc.publish_time(selected).is_none()
            && !self.age_exclusions.matches(&doc.name, selected)?
        {
            let message = format!("missing publish time for {}@{selected}", doc.name);
            if self.settings.config["minimumReleaseAgeIgnoreMissingTime"] == false {
                return Err(message.into());
            }
            ui.warning(format!(
                "{message}, skipping minimumReleaseAge for this release"
            ));
        }
        if let Some(policy) = self.settings.config["trustPolicy"].as_str()
            && policy != "off"
            && !self.trust_exclusions.matches(&doc.name, selected)?
        {
            return Err(format!(
                "{}@{selected} requires publication trust evidence for trustPolicy {policy}",
                doc.name
            )
            .into());
        }
        Ok(selected)
    }
}
