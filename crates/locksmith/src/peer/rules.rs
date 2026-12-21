//! Match workspace exceptions against a peer and its selected provider.
use super::range;
use crate::{
    PeerRules, PeerVersionMatching,
    model::{pin, schema},
};
use node_semver::Version;

impl PeerRules {
    pub(crate) fn allows_binding(
        &self,
        parent: (&str, Option<&str>),
        name: &str,
        binding: Option<&str>,
        version: Option<&Version>,
    ) -> bool {
        self.version_matching != PeerVersionMatching::Pnpm9
            && self.exception(parent, name, binding, version).is_some()
    }

    pub(crate) fn exception(
        &self,
        (parent, parent_version): (&str, Option<&str>),
        name: &str,
        binding: Option<&str>,
        version: Option<&Version>,
    ) -> Option<String> {
        if binding.is_none() {
            return crate::model::config::matches_patterns(
                self.ignore_missing.iter().map(String::as_str),
                name,
            )
            .then(|| "ignoreMissing".into());
        }
        if crate::model::config::matches_patterns(self.allow_any.iter().map(String::as_str), name) {
            return Some("allowAny".into());
        }
        let version = version?;
        let parent_version = parent_version.and_then(|v| Version::parse(v).ok());
        let mut global = Vec::new();
        let mut scoped = Vec::new();
        for (rule, range) in &self.allowed_versions {
            let (selector, peer, peer_range) = schema::override_selector(rule);
            if peer != name {
                continue;
            }
            match selector {
                None => {
                    if peer_range.is_none() {
                        global.push((rule, range));
                    }
                }
                Some(s) => {
                    let (name, wanted) = pin::selector(s);
                    if name == parent
                        && wanted.is_none_or(|r| {
                            parent_version
                                .as_ref()
                                .is_some_and(|v| range::satisfies_semver(v, r))
                        })
                        && peer_range.is_none_or(|r| range::satisfies_semver(version, r))
                    {
                        scoped.push((rule, range));
                    }
                }
            }
        }
        global
            .into_iter()
            .chain(scoped)
            .find(|(_, r)| range::satisfies_semver(version, r))
            .map(|(rule, _)| format!("allowedVersions/{rule}"))
    }
}
