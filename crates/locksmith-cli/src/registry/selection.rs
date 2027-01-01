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
    fn parse(raw: &'p str, runner: RunnerSemantics<'_>) -> Option<Self> {
        let parsed = DependencyVersion::parse(raw, runner)?;
        Some(Self { raw, parsed })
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
        range: Option<&DependencyRange>,
        age_filter: bool,
    ) -> Result<Option<Candidate<'p>>> {
        let parse = |raw: &'p str| {
            Candidate::parse(raw, self.runner_semantics())
                .filter(|v| range.is_none_or(|r| r.matches(&v.parsed)))
        };
        let Some(target) = doc
            .tags
            .get(tag)
            .filter(|v| doc.versions.contains_key(*v))
            .and_then(|v| parse(v))
        else {
            return Ok(None);
        };
        if !age_filter || self.old_enough(doc, &target)? {
            return Ok(Some(target));
        }
        let Some(target) = target
            .raw
            .parse::<node_semver::Version>()
            .ok()
            .filter(|_| self.runner_semantics().prefers_same_major_tag_fallback())
        else {
            return Ok(None);
        };
        let mut best = None;
        for (raw, manifest) in &doc.versions {
            let Ok(version) = raw.parse::<node_semver::Version>() else {
                continue;
            };
            let same_major = version.major() == target.major();
            let same_kind = version.is_prerelease() == target.is_prerelease();
            if version > target
                || (!same_major && (tag != "latest" || !same_kind))
                || (!same_kind && target.is_prerelease())
            {
                continue;
            }
            let Some(candidate) = parse(raw) else {
                continue;
            };
            if !self.old_enough(doc, &candidate)? {
                continue;
            }
            // Prefer a non-deprecated release, then the target major,
            // then a stable release when the target was stable.
            let rank = (!deprecated(manifest)?, same_major, same_kind, version);
            if best.as_ref().is_none_or(|(old, _)| rank > *old) {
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
            // For '*' prefer a stable match even when latest points to a
            // prerelease. Some runners reject their own pick on frozen install.
            let mut wildcard_prerelease = None;
            let tag_range = range.as_ref().filter(|_| specifier != "*");
            if !lowest && let Some(target) = self.tag_target(doc, tag, tag_range, age_filter)? {
                let Some(range) = &range else {
                    return Ok(Some(target.raw));
                };
                if !deprecated(&doc.versions[target.raw])? {
                    // Bounded ranges have already been checked by tag_target.
                    if tag_range.is_some() || range.matches(&target.parsed) {
                        return Ok(Some(target.raw));
                    }
                    wildcard_prerelease = Some(target.raw);
                }
            }
            let Some(range) = &range else {
                return Ok(None);
            };
            // The common path only inspects version keys. Decode the deprecated
            // field if the best available release carries a deprecation notice.
            let best = |skip_deprecated: bool| -> Result<Option<&'p str>> {
                let mut result: Option<Candidate<'_>> = None;
                let mut lowest_prerelease = None;
                for (version, manifest) in &doc.versions {
                    let Some(candidate) = Candidate::parse(version, runner) else {
                        continue;
                    };
                    let slot = if range.matches(&candidate.parsed) {
                        &mut result
                    } else if lowest && specifier == "*" && result.is_none() {
                        &mut lowest_prerelease
                    } else {
                        continue;
                    };
                    if slot.as_ref().is_some_and(|old| {
                        if lowest {
                            candidate.parsed >= old.parsed
                        } else {
                            candidate.parsed <= old.parsed
                        }
                    }) || !eligible(&candidate)?
                    {
                        continue;
                    }
                    if skip_deprecated && deprecated(manifest)? {
                        continue;
                    }
                    *slot = Some(candidate);
                }
                Ok(result.or(lowest_prerelease).map(|v| v.raw))
            };
            let chosen = best(false)?;
            if let Some(version) = chosen
                && !lowest
                && deprecated(&doc.versions[version])?
            {
                return Ok(best(true)?.or(chosen));
            }
            Ok(chosen.or(wildcard_prerelease))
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
