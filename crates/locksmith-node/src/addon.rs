//! JavaScript entry points for parsing, inspecting, and editing lockfiles.

use locksmith::{FormatOptions, Lockfile, Value};
use napi::bindgen_prelude::{AsyncTask, Either};
use napi_derive::napi;
use serde_json::json;
use std::collections::BTreeMap;

use crate::diagnostic::Result;
use crate::options::{Changes, Converge, Format, Merge, PeerOptions, Repair, Validate, decode};
use crate::worker::{Job, job};

/// Parsed lockfile handle shared by the asynchronous inspection and editing APIs.
#[derive(Debug)]
#[napi(js_name = "Lockfile")]
pub struct ParsedLockfile(Lockfile, Option<locksmith::Version>);

#[napi]
impl ParsedLockfile {
    /// Render the lock as YAML, reusing original source blocks by default or
    /// emitting pnpm 9-12 canonical YAML when `{ canonical: true }` is passed.
    #[napi]
    pub fn to_yaml(&self, options: Option<Value>) -> AsyncTask<Job<String>> {
        let lock = self.0.clone();
        job(move || {
            let options: Format = decode(options.unwrap_or_else(|| json!({})))?;
            lock.to_yaml(options.into())
        })
    }

    /// Return the project or environment mapping, or null when the selected document is absent.
    #[napi]
    pub fn document(&self, kind: String) -> AsyncTask<Job<Option<BTreeMap<String, Value>>>> {
        let lock = self.0.clone();
        job(move || {
            let kind = kind.parse()?;
            Ok(lock.document(kind).map(|doc| {
                doc.as_object()
                    .expect("parsed document")
                    .clone()
                    .into_iter()
                    .collect()
            }))
        })
    }
}

enum Input {
    Yaml(String),
    Parsed(Lockfile, Option<locksmith::Version>),
}

impl From<Either<String, &ParsedLockfile>> for Input {
    fn from(value: Either<String, &ParsedLockfile>) -> Self {
        match value {
            Either::A(yaml) => Self::Yaml(yaml),
            Either::B(parsed) => Self::Parsed(parsed.0.clone(), parsed.1.clone()),
        }
    }
}

impl Input {
    fn parse(self, version: Option<&locksmith::Version>) -> Result<Lockfile> {
        match self {
            Self::Yaml(yaml) => Lockfile::parse_for_pnpm(yaml, version),
            Self::Parsed(lock, _) => match version {
                Some(version) => lock.with_pnpm_version(version),
                None => Ok(lock),
            },
        }
    }

    fn for_inspection(self, options: &PeerOptions) -> Result<(Lockfile, locksmith::PeerRules)> {
        let config = options.configuration(|| match &self {
            Self::Parsed(_, Some(version)) => Some(version.clone()),
            _ => self.merge_input().recorded_pnpm_version(),
        })?;
        Ok((self.parse(config.pnpm_version.as_ref())?, config.peer_rules))
    }

    fn merge_input(&self) -> locksmith::MergeInput<'_> {
        match self {
            Self::Yaml(yaml) => yaml.as_str().into(),
            Self::Parsed(lock, _) => lock.into(),
        }
    }
}

/// Parse YAML once and return a reusable JavaScript lockfile handle.
#[napi]
pub fn parse(yaml: String, options: Option<Value>) -> AsyncTask<Job<ParsedLockfile>> {
    job(move || {
        let options: Validate = decode(options.unwrap_or_else(|| json!({})))?;
        let lock = Lockfile::parse_for_pnpm(yaml, options.pnpm_version.as_ref())?;
        Ok(ParsedLockfile(lock, options.pnpm_version))
    })
}

/// Check every recorded dependency reference, and optionally forbid orphans or non-canonical output.
#[napi]
pub fn validate(
    lock: Either<String, &ParsedLockfile>,
    options: Option<Value>,
) -> AsyncTask<Job<()>> {
    let input = Input::from(lock);
    job(move || {
        let options: Validate = decode(options.unwrap_or_else(|| json!({})))?;
        input
            .parse(options.pnpm_version.as_ref())?
            .validate(options.into())
    })
}

/// Workspace projects, package metadata and instances reachable from one importer.
#[derive(Debug)]
#[napi(object, object_from_js = false)]
pub struct DependencyClosure {
    /// Workspace-relative paths of reachable projects.
    pub importers: Vec<String>,
    /// Reachable package metadata keys, without peer instance suffixes.
    pub packages: Vec<String>,
    /// Reachable installed instance IDs, including peer and patch suffixes.
    pub snapshots: Vec<String>,
}

/// Traverse the graph from the supplied importer path.
#[napi]
pub fn dependency_closure(
    lock: Either<String, &ParsedLockfile>,
    importer: String,
    options: Option<Value>,
) -> AsyncTask<Job<DependencyClosure>> {
    let input = Input::from(lock);
    job(move || {
        let options: Validate = decode(options.unwrap_or_else(|| json!({})))?;
        let closure = input
            .parse(options.pnpm_version.as_ref())?
            .dependency_closure(&importer)?;
        Ok(DependencyClosure {
            importers: closure.importers.into_iter().collect(),
            packages: closure.packages.into_iter().collect(),
            snapshots: closure.snapshots.into_iter().collect(),
        })
    })
}

/// Return peer requirements that the selected policy does not accept.
#[napi]
pub fn inspect_peers(
    lock: Either<String, &ParsedLockfile>,
    options: Option<Value>,
) -> AsyncTask<Job<Vec<Value>>> {
    let input = Input::from(lock);
    job(move || {
        let options: PeerOptions = decode(options.unwrap_or_else(|| json!({})))?;
        let (lock, rules) = input.for_inspection(&options)?;
        options.peers(lock, rules)
    })
}

/// Report peer findings, affected workspaces, package multiplicity and external links.
#[napi]
pub fn inspect(
    lock: Either<String, &ParsedLockfile>,
    options: Option<Value>,
) -> AsyncTask<Job<BTreeMap<String, Value>>> {
    let input = Input::from(lock);
    job(move || {
        let options: PeerOptions = decode(options.unwrap_or_else(|| json!({})))?;
        let (lock, rules) = input.for_inspection(&options)?;
        options.report(lock, rules)
    })
}

/// Merge two branches against their ancestor using the optional final workspace context.
#[napi]
pub fn merge(
    base: Either<String, &ParsedLockfile>,
    ours: Either<String, &ParsedLockfile>,
    theirs: Either<String, &ParsedLockfile>,
    context: Option<Value>,
    options: Option<Value>,
) -> AsyncTask<Job<String>> {
    let inputs = [base, ours, theirs].map(Input::from);
    job(move || {
        let format: Format = decode(options.unwrap_or_else(|| json!({})))?;
        let format = FormatOptions::from(format);
        let [b, o, t] = inputs.each_ref().map(Input::merge_input);
        let (lock, pnpm_major) = match context {
            Some(raw) => decode::<Merge>(raw)?.apply(b, o, t)?,
            None => (locksmith::merge(b, o, t, None)?, None),
        };
        lock.to_yaml(FormatOptions {
            canonical: format.canonical,
            pnpm_major: format.pnpm_major.or(pnpm_major),
        })
    })
}

/// Retain installed changes required by the supplied manifests and workspace configuration.
#[napi]
pub fn converge(
    baseline: Either<String, &ParsedLockfile>,
    candidate: Either<String, &ParsedLockfile>,
    changes: Value,
    options: Option<Value>,
) -> AsyncTask<Job<String>> {
    let [baseline, candidate] = [baseline, candidate].map(Input::from);
    job(move || {
        let changes: Changes = decode(changes)?;
        let options: Converge = decode(options.unwrap_or_else(|| json!({})))?;
        let canonical = options.canonical;
        let [before, after] = options.runners([baseline.merge_input(), candidate.merge_input()])?;
        let (lock, pnpm_major) = options.apply(
            &baseline.parse(before.as_ref())?,
            &candidate.parse(after.as_ref())?,
            &changes,
        )?;
        lock.to_yaml(FormatOptions {
            canonical,
            pnpm_major,
        })
    })
}

/// Repair the reachable workspace graph and optionally prune orphans or format canonically.
#[napi]
pub fn repair(yaml: String, context: Value) -> AsyncTask<Job<String>> {
    job(move || {
        let repair = decode::<Repair>(context)?;
        let canonical = repair.canonical;
        let (lock, pnpm_major) = repair.apply(&yaml)?;
        lock.to_yaml(FormatOptions {
            canonical,
            pnpm_major,
        })
    })
}
