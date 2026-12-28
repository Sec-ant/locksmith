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
            if !lowest
                && let Some(version) = doc.tags.get(tag)
                && let Some(manifest) = doc.versions.get(version)
                && range.as_ref().is_none_or(|r| {
                    DependencyVersion::parse(version, runner)
                        .is_some_and(|v| specifier == "*" || r.matches(&v))
                })
                && (range.is_none() || !deprecated(manifest)?)
                && eligible(version)?
            {
                return Ok(Some(version));
            }
            // If the stable latest tag is too new, fall back to a stable
            // release. An arbitrary tag does not authorize a different release.
            let stable;
            let range = if let Some(range) = &range {
                range
            } else if age_filter
                && runner.checks_selected_release_time()
                && specifier == "latest"
                && doc.tags.get("latest").is_some_and(|v| {
                    doc.versions.contains_key(v)
                        && v.parse::<node_semver::Version>()
                            .is_ok_and(|v| v.pre_release().is_empty())
                })
            {
                stable = DependencyRange::parse("*", runner).expect("valid wildcard range");
                &stable
            } else {
                return Ok(None);
            };
            // The common path only inspects version keys. Decode the deprecated
            // field if the best available release carries a deprecation notice.
            let best = |skip_deprecated: bool| -> Result<Option<&'p str>> {
                let mut result: Option<(DependencyVersion, &str)> = None;
                for (version, manifest) in &doc.versions {
                    let Some(parsed) = DependencyVersion::parse(version, runner) else {
                        continue;
                    };
                    if !(range.matches(&parsed) || lowest && specifier == "*")
                        || result.as_ref().is_some_and(|(old, _)| {
                            if lowest {
                                parsed >= *old
                            } else {
                                parsed <= *old
                            }
                        })
                        || !eligible(version)?
                    {
                        continue;
                    }
                    if skip_deprecated && deprecated(manifest)? {
                        continue;
                    }
                    result = Some((parsed, version));
                }
                Ok(result.map(|(_, version)| version))
            };
            let chosen = best(false)?;
            if let Some(version) = chosen
                && !lowest
                && deprecated(&doc.versions[version])?
            {
                return Ok(best(true)?.or(chosen));
            }
            Ok(chosen)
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
