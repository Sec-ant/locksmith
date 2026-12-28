use super::{Packument, Registry};
use crate::status::Result;
use jiff::Timestamp;
use locksmith::{DependencyRange, DependencyVersion};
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

impl Registry {
    fn old_enough(&self, doc: &Packument, version: &str) -> Result<bool> {
        if self.min_age == 0 || self.age_exclusions.matches(&doc.name, version)? {
            return Ok(true);
        }
        let published = match doc.time.get(version) {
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
            None if self.runner_semantics().checks_selected_release_time() => return Ok(true),
            _ => {
                if self.settings.config["minimumReleaseAgeIgnoreMissingTime"] == true {
                    return Ok(true);
                }
                return Err(format!("missing publish time for {}@{version}", doc.name).into());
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
    ) -> Result<Option<&'p str>> {
        let matches = |raw: &str| {
            range.is_none_or(|r| {
                DependencyVersion::parse(raw, self.runner_semantics())
                    .is_some_and(|v| r.matches(&v))
            })
        };
        let Some(target) = doc
            .tags
            .get(tag)
            .filter(|v| doc.versions.contains_key(*v) && matches(v))
        else {
            return Ok(None);
        };
        if !age_filter || self.old_enough(doc, target)? {
            return Ok(Some(target));
        }
        let Some(target) = target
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
                || !matches(raw)
                || !self.old_enough(doc, raw)?
            {
                continue;
            }
            // Prefer a non-deprecated release, then the target major,
            // then a stable release when the target was stable.
            let rank = (!deprecated(manifest)?, same_major, same_kind, version);
            if best.as_ref().is_none_or(|(old, _)| rank > *old) {
                best = Some((rank, raw.as_str()));
            }
        }
        Ok(best.map(|(_, raw)| raw))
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
                |v: &str| -> Result<bool> { Ok(!age_filter || self.old_enough(doc, v)?) };
            // The library validates exact npm releases that the native
            // parser cannot represent. Preserve an exact packument identity
            // before attempting distribution-tag lookup.
            if range.is_none()
                && let Some((version, _)) = doc.versions.get_key_value(specifier)
            {
                return Ok(eligible(version)?.then_some(version));
            }
            let tag = if range.is_some() { "latest" } else { specifier };
            // For '*' prefer a stable match even when latest points to a
            // prerelease. Some runners reject their own pick on frozen install.
            let mut wildcard_prerelease = None;
            let tag_range = range.as_ref().filter(|_| specifier != "*");
            if !lowest && let Some(version) = self.tag_target(doc, tag, tag_range, age_filter)? {
                let Some(range) = &range else {
                    return Ok(Some(version));
                };
                if !deprecated(&doc.versions[version])? {
                    // Bounded ranges have already been checked by tag_target.
                    if tag_range.is_some() {
                        return Ok(Some(version));
                    }
                    if let Some(parsed) = DependencyVersion::parse(version, runner) {
                        if range.matches(&parsed) {
                            return Ok(Some(version));
                        }
                        wildcard_prerelease = Some(version);
                    }
                }
            }
            let Some(range) = &range else {
                return Ok(None);
            };
            // The common path only inspects version keys. Decode the deprecated
            // field if the best available release carries a deprecation notice.
            let best = |skip_deprecated: bool| -> Result<Option<&'p str>> {
                let mut result: Option<(DependencyVersion, &str)> = None;
                let mut lowest_prerelease = None;
                for (version, manifest) in &doc.versions {
                    let Some(parsed) = DependencyVersion::parse(version, runner) else {
                        continue;
                    };
                    let slot = if range.matches(&parsed) {
                        &mut result
                    } else if lowest && specifier == "*" && result.is_none() {
                        &mut lowest_prerelease
                    } else {
                        continue;
                    };
                    if slot.as_ref().is_some_and(|(old, _)| {
                        if lowest {
                            parsed >= *old
                        } else {
                            parsed <= *old
                        }
                    }) || !eligible(version)?
                    {
                        continue;
                    }
                    if skip_deprecated && deprecated(manifest)? {
                        continue;
                    }
                    *slot = Some((parsed, version));
                }
                Ok(result.or(lowest_prerelease).map(|(_, version)| version))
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
        if runner.checks_selected_release_time()
            && self.min_age > 0
            && !doc.time.contains_key(selected)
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
