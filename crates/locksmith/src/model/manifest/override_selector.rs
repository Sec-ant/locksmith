use super::{WorkspaceConfig, intersects, pin};
use std::cell::OnceCell;

pub(super) fn npm_range_grammar(config: &WorkspaceConfig) -> bool {
    config
        .pnpm_version
        .as_ref()
        .is_some_and(|v| matches!(v.major(), 9..=11))
}

pub(super) type ExactRelease = OnceCell<Option<js_semver::Version>>;

pub(super) struct OverrideRange<'a> {
    pub(super) text: &'a str,
    npm: Option<js_semver::Range>,
}

impl PartialEq for OverrideRange<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.text == other.text && self.npm.is_some() == other.npm.is_some()
    }
}

impl<'a> OverrideRange<'a> {
    pub(super) fn new(text: &'a str, config: &WorkspaceConfig) -> Self {
        // Both grammars agree on canonical exact releases accepted by the
        // native parser. A ranged selector depends on its runner even when
        // its text and the resulting pin look identical.
        let npm = if npm_range_grammar(config)
            && !text
                .parse::<node_semver::Version>()
                .is_ok_and(|v| v.to_string() == text)
        {
            text.parse().ok()
        } else {
            None
        };
        Self { text, npm }
    }

    // pnpm's JavaScript resolver uses npm's range grammar. Intersection
    // with an exact stable release is equivalent to membership.
    fn exact(&self, declaration: &str, version: &ExactRelease) -> Option<bool> {
        let range = self.npm.as_ref()?;
        let version = version
            .get_or_init(|| {
                js_semver::Version::parse(declaration)
                    .ok()
                    .filter(|v| v.pre_release.is_empty())
            })
            .as_ref()?;
        Some(range.satisfies(version))
    }

    pub(super) fn intersects(&self, declaration: &str, version: &ExactRelease) -> bool {
        self.exact(declaration, version)
            .unwrap_or_else(|| intersects(Some(self.text), declaration))
    }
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
            && self.range.as_ref().is_none_or(|range| {
                version.is_some_and(|v| {
                    range
                        .exact(v, &ExactRelease::new())
                        .unwrap_or_else(|| pin::matches_version(range.text, Some(v)))
                })
            })
    }
}
