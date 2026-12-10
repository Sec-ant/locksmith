//! Lossless v9 graph identities. The storage parameter is either a borrowed
//! record key or an owned key being assembled for a result. The types carry
//! the role, never a second copy or a precomputed approximation of the key.
use std::borrow::Borrow;

use crate::Value;

use super::package_key;

/// Identity of release metadata in the packages section.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct PackageKey<S>(S);

/// Full installed instance identity, including peer and patch suffixes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct SnapshotKey<S>(S);

macro_rules! key_access {
    ($key:ident) => {
        impl<S: AsRef<str>> $key<S> {
            pub(crate) fn as_str(&self) -> &str {
                self.0.as_ref()
            }

            pub(crate) fn to_owned(&self) -> $key<String> {
                $key(self.as_str().to_owned())
            }
        }

        impl<'a> $key<&'a str> {
            pub(crate) fn into_str(self) -> &'a str {
                self.0
            }
        }

        impl<S: AsRef<str>> Borrow<str> for $key<S> {
            fn borrow(&self) -> &str {
                self.as_str()
            }
        }
    };
}
key_access!(PackageKey);
key_access!(SnapshotKey);

impl<'a> PackageKey<&'a str> {
    /// The caller obtained a key in the packages section (or is querying
    /// that section). Preserve even literal parentheses in source URLs.
    /// A snapshot must be projected explicitly instead.
    pub(crate) fn from_record(raw: &'a str) -> Self {
        Self(raw)
    }
}

impl<'a> SnapshotKey<&'a str> {
    /// The caller obtained this key from the snapshots section. Keep every
    /// byte, including historically opaque package source spellings.
    pub(crate) fn from_record(raw: &'a str) -> Self {
        Self(raw)
    }
}

impl SnapshotKey<String> {
    pub(crate) fn into_string(self) -> String {
        self.0
    }

    /// Construct an assembled snapshot record identity (e.g. after rebinding).
    pub(crate) fn from_record_owned(raw: String) -> Self {
        Self(raw)
    }

    /// Resolve a stored reference using the graph containing it: a named key
    /// takes precedence; an exact full key is preferred only if it exists.
    /// Keep the original missing named key for recovery and diagnostics.
    pub(crate) fn resolve(name: &str, reference: &str, exists: impl Fn(&str) -> bool) -> Self {
        let mut named = String::new();
        write_named(&mut named, name, reference);
        match find_snapshot(&named, reference, |key| exists(key).then_some(())) {
            Some((SnapshotSpelling::Full, ())) => Self(reference.into()),
            _ => Self(named),
        }
    }
}

impl<'a> SnapshotKey<&'a str> {
    pub(crate) fn package(self) -> PackageKey<&'a str> {
        // Only this identity projection drops snapshot suffixes.
        PackageKey(package_key(self.0))
    }
}

impl SnapshotKey<String> {
    pub(crate) fn package(&self) -> PackageKey<&str> {
        PackageKey(package_key(self.as_str()))
    }
}

/// The two forms must follow one precedence rule for owned lookup and
/// borrowed traversal, including graphs where both names are present.
#[derive(Clone, Copy)]
pub(crate) enum SnapshotSpelling {
    Named,
    Full,
}

pub(crate) fn find_snapshot<T>(
    named: &str,
    reference: &str,
    mut lookup: impl FnMut(&str) -> Option<T>,
) -> Option<(SnapshotSpelling, T)> {
    lookup(named)
        .map(|record| (SnapshotSpelling::Named, record))
        .or_else(|| lookup(reference).map(|record| (SnapshotSpelling::Full, record)))
}

pub(crate) fn write_named(buffer: &mut String, name: &str, reference: &str) {
    buffer.clear();
    buffer.reserve(name.len() + 1 + reference.len());
    buffer.push_str(name);
    buffer.push('@');
    buffer.push_str(reference);
}

/// A raw snapshot reference, whose interpretation still depends on its
/// dependency name and the graph it was recorded in. Unlike SnapshotKey,
/// it may be shorthand, or a fully qualified alias/remote/file reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SnapshotLocator<'a>(&'a str);

impl<'a> SnapshotLocator<'a> {
    pub(crate) fn from_raw(raw: &'a str) -> Option<Self> {
        (!raw.starts_with("link:")).then_some(Self(raw))
    }

    pub(crate) fn as_str(self) -> &'a str {
        self.0
    }
}

/// The version in an importer dependency mapping. Link paths are relative to
/// that importer's directory, not the workspace lockfile root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ImporterReference<'a>(&'a str);

impl<'a> ImporterReference<'a> {
    pub(crate) fn from_record(record: &'a Value) -> Option<Self> {
        Some(Self(record.get("version")?.as_str()?))
    }

    pub(crate) fn as_str(self) -> &'a str {
        self.0
    }

    pub(crate) fn link_path(self) -> Option<&'a str> {
        self.0.strip_prefix("link:")
    }

    pub(crate) fn snapshot(self) -> Option<SnapshotLocator<'a>> {
        SnapshotLocator::from_raw(self.0)
    }
}

/// The scalar dependency pin in a snapshot. Link paths are relative to the
/// lockfile root (independent of the importer that reaches the snapshot).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SnapshotReference<'a>(&'a str);

impl<'a> SnapshotReference<'a> {
    pub(crate) fn from_record(record: &'a Value) -> Option<Self> {
        Some(Self(record.as_str()?))
    }

    pub(crate) fn as_str(self) -> &'a str {
        self.0
    }

    pub(crate) fn link_path(self) -> Option<&'a str> {
        self.0.strip_prefix("link:")
    }

    pub(crate) fn snapshot(self) -> Option<SnapshotLocator<'a>> {
        SnapshotLocator::from_raw(self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn package_and_instance_identities_are_lossless_and_distinct() {
        for (raw, package) in [
            ("pkg@1.0.0", "pkg@1.0.0"),
            ("@scope/pkg@1.0.0(host@2.0.0)", "@scope/pkg@1.0.0"),
            (
                "pkg@1.0.0(patch_hash=abc)(host@2.0.0(other@1.0.0))",
                "pkg@1.0.0",
            ),
            (
                "pkg@file:vendor/nested(pkg)(host@2.0.0)",
                "pkg@file:vendor/nested",
            ),
            (
                "pkg@https://example.org/root/pkg.tgz",
                "pkg@https://example.org/root/pkg.tgz",
            ),
            (
                "pkg@https://example.org/root/source(name)",
                "pkg@https://example.org/root/source",
            ),
        ] {
            let snapshot = SnapshotKey::from_record(raw);
            assert_eq!(snapshot.into_str(), raw);
            let package_id = snapshot.package();
            assert_eq!(package_id.into_str(), package);
            assert_eq!(PackageKey::from_record(package), package_id);
            assert_eq!(PackageKey::from_record(raw).into_str(), raw);
            assert_eq!(snapshot.to_owned().into_string(), raw);
            assert_eq!(package_id.to_owned().as_str(), package);
            assert_eq!(
                SnapshotKey::from_record_owned(raw.to_owned()),
                snapshot.to_owned()
            );
        }
    }

    #[test]
    fn references_preserve_shapes_and_link_origin_roles() {
        let importer = json!({"specifier":"workspace:*","version":"link:../lib"});
        let snapshot = json!("link:packages/lib");
        let root = ImporterReference::from_record(&importer).unwrap();
        let child = SnapshotReference::from_record(&snapshot).unwrap();
        assert!(ImporterReference::from_record(&snapshot).is_none());
        assert!(SnapshotReference::from_record(&importer).is_none());
        assert_eq!(root.as_str(), "link:../lib");
        assert_eq!(root.link_path(), Some("../lib"));
        assert!(root.snapshot().is_none());
        assert_eq!(child.as_str(), "link:packages/lib");
        assert_eq!(child.link_path(), Some("packages/lib"));
        assert!(child.snapshot().is_none());

        let importer = json!({"version":"real@1.0.0(host@2.0.0)"});
        let root = ImporterReference::from_record(&importer).unwrap();
        let child_record = json!(root.as_str());
        let child = SnapshotReference::from_record(&child_record).unwrap();
        assert_eq!(root.snapshot(), child.snapshot());
        assert!(root.link_path().is_none());
        assert!(child.link_path().is_none());
        assert_eq!(child.snapshot().unwrap().as_str(), root.as_str());
    }
}
