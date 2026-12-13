//! Lockfile YAML parsing, source-span editing, formatting, verification, and duplicate-key recovery.

mod document;
pub(crate) mod edit;
mod fast;
pub(crate) mod format;
mod snapshot_recovery;
pub(crate) mod source;
pub(crate) mod v13;
pub(crate) mod verify;

pub(crate) use document::{SECTIONS, document_ranges};
pub(crate) use snapshot_recovery::parse_with_alternatives;

/// One indentation level, in spaces (`js-yaml`'s default `indent`).
const INDENT: usize = 2;
