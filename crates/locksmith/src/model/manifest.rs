mod override_selector;

pub(crate) use override_selector::OverrideParent;
use override_selector::{ExactRelease, OverrideRange};

use std::{
    borrow::Cow,
    cell::{OnceCell, RefCell},
    collections::{BTreeMap, HashMap, HashSet},
};

pub(crate) use crate::model::error::mismatch;
use crate::{
    LockfileError, OverrideTieBreak, Value, WorkspaceConfig, model::error::missing, model::pin,
    model::schema,
};
pub(crate) use schema::{PnpmManager, override_selector, parent_matches};

pub(crate) type Declarations<'a> = BTreeMap<&'a str, (&'static str, Cow<'a, str>)>;

pub(crate) enum ManagerPolicy<'a> {
    Ignored,
    Unspecified,
    Declared(PnpmManager<'a>),
}

impl<'a> ManagerPolicy<'a> {
    pub fn for_workspace(
        manifest: Option<&'a Value>,
        config: Option<&WorkspaceConfig>,
        recorded: Option<&node_semver::Version>,
    ) -> Self {
        let runner = config
            .and_then(|c| c.pnpm_version.as_ref())
            .or_else(|| recorded.filter(|v| v.major() >= 11));
        let manager = manifest.and_then(|root| PnpmManager::declared(root, runner));
        let policy = config
            .and_then(|c| c.pm_on_fail.as_deref())
            .or_else(|| manager.as_ref()?.on_fail);
        if policy == Some("ignore") {
            Self::Ignored
        } else {
            manager.map_or(Self::Unspecified, Self::Declared)
        }
    }
}

pub(crate) fn same_overrides(left: &Value, right: &Value) -> bool {
    let config = WorkspaceConfig::default();
    schema::rule_map(left, "overrides") == schema::rule_map(right, "overrides")
        && Overrides::new(left, &config).same_rules(&Overrides::new(right, &config))
}

/// pnpm precedence: optional > production > dev > auto-installed peers.
pub(crate) fn declarations<'a>(
    manifest: &'a Value,
    overrides: &Overrides<'a>,
    importer: &str,
) -> Result<Declarations<'a>, LockfileError> {
    let ignores_optional = overrides.optional_exclusion()?;
    // pnpm 12 checks optional exclusions after peers have entered the production group.
    let exclude_peer = overrides
        .config
        .pnpm_version
        .as_ref()
        .is_some_and(|v| v.major() >= 12);
    let mut result = BTreeMap::new();
    let settings = overrides.lock_settings()?;
    for (field, group) in [
        ("devDependencies", "devDependencies"),
        ("dependencies", "dependencies"),
        ("peerDependencies", "dependencies"),
        ("optionalDependencies", "optionalDependencies"),
    ] {
        let filter_optional = overrides
            .config
            .resolution
            .ignored_optional_dependencies
            .is_some()
            && (matches!(field, "dependencies" | "optionalDependencies")
                || (exclude_peer && field == "peerDependencies"));
        let engines = match field {
            "devDependencies" => manifest.get("devEngines"),
            "dependencies" => manifest.get("engines"),
            _ => None,
        };
        if let Some(runtime) = engines.and_then(|v| v.get("runtime")) {
            let runtimes = runtime
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_else(|| std::slice::from_ref(runtime));
            for &name in &["node", "deno", "bun"] {
                if manifest.get(field).and_then(|v| v.get(name)).is_some() {
                    continue;
                }
                if let Some(runtime) = runtimes.iter().find(|v| v["name"] == name)
                    && runtime["onFail"] == "download"
                    && let Some(version) = runtime["version"].as_str().filter(|v| !v.is_empty())
                {
                    let specifier = format!("runtime:{version}");
                    match overrides.select(manifest, name, &specifier)? {
                        Some(value) => {
                            if let Some(value) = overrides.resolve(importer, name, value)? {
                                result.insert(name, (group, value));
                            }
                        }
                        None => {
                            result.insert(name, (group, Cow::Owned(specifier)));
                        }
                    }
                }
            }
        }
        let Some(deps) = manifest.get(field) else {
            continue;
        };
        let deps = deps
            .as_object()
            .ok_or_else(|| LockfileError::InvalidManifest(importer.into()))?;
        for (name, specifier) in deps {
            let specifier = specifier
                .as_str()
                .ok_or_else(|| LockfileError::InvalidManifest(importer.into()))?;
            if filter_optional
                && manifest["optionalDependencies"].get(name).is_some()
                && ignores_optional(name)
            {
                continue;
            }
            let replacement = overrides.select(manifest, name, specifier)?;
            let effective = match replacement {
                Some(value) => overrides.resolve(importer, name, value)?,
                None => Some(Cow::Borrowed(specifier)),
            };
            let Some(effective) = effective else { continue };
            if field == "peerDependencies" {
                let promoted = replacement.is_some() && !valid_peer_range(&effective);
                // pnpm 10 through 12.16 promoted a peer overridden to a local
                // link even when the importer already declared it for development.
                let replaces_dev = promoted
                    && overrides
                        .config
                        .pnpm_version
                        .as_ref()
                        .is_none_or(|version| {
                            version.major() >= 10
                                && version < &node_semver::Version::from((12, 17, 0))
                        });
                if (!promoted && !settings.auto_install_peers)
                    || (!replaces_dev && result.contains_key(name.as_str()))
                {
                    continue;
                }
            }
            result.insert(name.as_str(), (group, effective));
        }
    }
    if settings.exclude_links_from_lockfile {
        result.retain(|_, (_, specifier)| !specifier.starts_with("link:"));
    }
    Ok(result)
}

pub(crate) fn valid_peer_range(specifier: &str) -> bool {
    specifier.contains("workspace:")
        || specifier.contains("catalog:")
        || specifier.parse::<node_semver::Range>().is_ok()
}

pub(crate) fn check(
    overrides: &Overrides<'_>,
    importer: &str,
    manifest: Option<&Value>,
    side: &'static str,
) -> Result<(), LockfileError> {
    check_manifest(overrides, importer, manifest, side, ManifestCheck::Authored)
}

pub(crate) enum ManifestCheck<'a> {
    Authored,
    RecordedBaseline,
    Frozen(&'a crate::model::workspace_links::FrozenWorkspace<'a>),
}

fn recorded_declarations<'a>(
    manifest: &'a Value,
    id: &str,
) -> Result<Declarations<'a>, LockfileError> {
    let mut expected = Declarations::new();
    for group in schema::DEPENDENCY_GROUPS {
        let Some(entries) = manifest.get(group) else {
            continue;
        };
        let entries = entries
            .as_object()
            .ok_or_else(|| LockfileError::InvalidManifest(id.into()))?;
        for (name, specifier) in entries {
            let specifier = specifier
                .as_str()
                .ok_or_else(|| LockfileError::InvalidManifest(id.into()))?;
            if expected
                .insert(name, (group, Cow::Borrowed(specifier)))
                .is_some()
            {
                return Err(mismatch(
                    id,
                    "baseline",
                    format!("duplicate dependency {name}"),
                ));
            }
        }
    }
    Ok(expected)
}

pub(crate) fn check_manifest(
    overrides: &Overrides<'_>,
    importer: &str,
    manifest: Option<&Value>,
    side: &'static str,
    mode: ManifestCheck<'_>,
) -> Result<(), LockfileError> {
    let workspace = match mode {
        ManifestCheck::Frozen(ws) => Some(ws),
        _ => None,
    };
    let document = overrides.document;
    let record = document.get("importers").and_then(|map| map.get(importer));
    let Some(manifest) = manifest else {
        return if record.is_none() {
            Ok(())
        } else {
            Err(mismatch(
                importer,
                side,
                "deleted/absent project still has an importer",
            ))
        };
    };
    if !manifest.is_object() {
        return Err(LockfileError::InvalidManifest(importer.into()));
    }
    let empty;
    let record = match record {
        Some(value) if value.is_object() => value,
        None if workspace.is_some_and(|ws| ws.can_omit_empty_importer(importer)) => {
            empty = Value::Object(Default::default());
            &empty
        }
        _ => return Err(mismatch(importer, side, "missing importer")),
    };
    let mut expected = match mode {
        ManifestCheck::RecordedBaseline => recorded_declarations(manifest, importer)?,
        _ => declarations(manifest, overrides, importer)?,
    };
    let mut actual = BTreeMap::new();
    for group in schema::DEPENDENCY_GROUPS {
        if let Some(deps) = record.get(group) {
            let deps = deps
                .as_object()
                .ok_or_else(|| mismatch(importer, side, format!("{group} must be a mapping")))?;
            for (name, dependency) in deps {
                let specifier = dependency
                    .get("specifier")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        mismatch(importer, side, format!("missing specifier for {name}"))
                    })?;
                let version = dependency
                    .get("version")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        mismatch(importer, side, format!("missing resolution for {name}"))
                    })?;
                if actual
                    .insert(name.as_str(), (group, Cow::Borrowed(specifier)))
                    .is_some()
                {
                    return Err(mismatch(
                        importer,
                        side,
                        format!("duplicate dependency {name}"),
                    ));
                }
                // npm ranges differ from Cargo's semver ranges. Non-registry
                // protocols (workspace, catalog, git, file) are graph-validated.
                if let Some(ws) = workspace
                    && expected
                        .get(name.as_str())
                        .is_some_and(|(g, s)| *g == group && s == specifier)
                {
                    ws.check_pin(document, importer, name, specifier, version)?;
                }
                if version.starts_with("link:") {
                    continue;
                }
                let resolved_key;
                let (range, version) = if specifier.starts_with("npm:") {
                    let (target, range) = overrides.config.registry_request(name, specifier);
                    let prefix = format!("{target}@");
                    resolved_key =
                        schema::snapshot_key(name, version, schema::section(document, "snapshots"));
                    let resolved = pin::package_key(version)
                        .strip_prefix(&prefix)
                        .or_else(|| pin::package_key(&resolved_key).strip_prefix(&prefix))
                        .ok_or_else(|| {
                            mismatch(
                                importer,
                                side,
                                format!("alias {name} does not resolve to {target}"),
                            )
                        })?;
                    (range, resolved)
                } else {
                    (specifier, pin::package_key(version))
                };
                // pnpm accepts the registry's latest tag for *, including prereleases.
                if range != "*"
                    && range != version
                    && !overrides.version_satisfies_range(range, version)
                {
                    return Err(mismatch(
                        importer,
                        side,
                        format!("resolution of {name} does not satisfy {specifier}"),
                    ));
                }
            }
        }
    }
    // A matching workspace member can explain an omitted pin. An existing
    // registry pin for the same range still has to match its declaration.
    if overrides.config.resolution.lock.exclude_links_from_lockfile
        && let Some(ws) = workspace
    {
        expected
            .retain(|name, (_, spec)| actual.contains_key(name) || !ws.links.can_omit(name, spec));
    }
    if actual != expected {
        let name = expected
            .keys()
            .chain(actual.keys())
            .find(|name| expected.get(**name) != actual.get(**name))
            .expect("different maps have a differing key");
        return Err(mismatch(
            importer,
            side,
            format!(
                "dependency {name}: expected {:?}, found {:?}",
                expected.get(*name),
                actual.get(*name)
            ),
        ));
    }
    let empty = serde_json::json!({});
    if manifest.get("dependenciesMeta").unwrap_or(&empty)
        != record.get("dependenciesMeta").unwrap_or(&empty)
    {
        return Err(mismatch(importer, side, "dependenciesMeta differs"));
    }
    if manifest
        .get("publishConfig")
        .and_then(|v| v.get("directory"))
        != record.get("publishDirectory")
    {
        return Err(mismatch(importer, side, "publishDirectory differs"));
    }
    if overrides.config.records_link_directory()
        && record.get("publishDirectory").is_some()
        && (record["linkDirectory"] == false)
            != (manifest["publishConfig"]["linkDirectory"] == false)
    {
        return Err(mismatch(importer, side, "linkDirectory differs"));
    }
    Ok(())
}

pub(crate) fn link_directory<'a>(
    manifest: &'a Value,
    config: &WorkspaceConfig,
) -> Option<&'a Value> {
    let publish = &manifest["publishConfig"];
    publish.get("linkDirectory").filter(|v| {
        config.records_link_directory()
            && publish.get("directory").is_some()
            && v.as_bool() == Some(false)
    })
}

pub(crate) fn intersects(selector: Option<&str>, specifier: &str) -> bool {
    let Some(selector) = selector else {
        return true;
    };
    if selector == specifier {
        return true;
    }
    let selector = selector.parse::<node_semver::Range>();
    let declared = specifier.parse::<node_semver::Range>();
    matches!((selector, declared), (Ok(selector), Ok(declared)) if selector.allows_any(&declared))
}

#[derive(PartialEq)]
struct OverrideRule<'a> {
    parent: Option<OverrideParent<'a>>,
    target: OverrideTarget<'a>,
}

// The parent has already matched its actual release in Overrides::relevant.
// The target still depends on the original child declaration and runner.
#[derive(PartialEq)]
pub(crate) struct OverrideTarget<'a> {
    pub(crate) selector: &'a str,
    range: Option<OverrideRange<'a>>,
    pub(crate) value: &'a Value,
}

impl OverrideTarget<'_> {
    pub(crate) fn is_ranged(&self) -> bool {
        self.range.is_some()
    }
}

#[derive(Clone, Copy)]
enum OptionalRules {
    Configured,
    Sorted,
    Disabled,
}

/// Index once per manifest so unrelated selectors are not reparsed for each
/// dependency. Rules for one name retain their declaration order.
pub(crate) struct Overrides<'a> {
    document: &'a Value,
    by_name: BTreeMap<&'a str, Vec<OverrideRule<'a>>>,
    ignored_optional: OnceCell<Vec<String>>,
    lock_settings: OnceCell<crate::LockSettings>,
    range_cache: RefCell<HashMap<String, Option<node_semver::Range>>>,
    version_cache: RefCell<HashMap<String, Option<node_semver::Version>>>,
    verified_pairs: RefCell<HashSet<(String, String)>>,
    optional_rules: OptionalRules,
    config: &'a WorkspaceConfig,
}

impl<'a> Overrides<'a> {
    pub(crate) fn configuration(&self) -> &WorkspaceConfig {
        self.config
    }

    pub(crate) fn lock_settings(&self) -> Result<&crate::LockSettings, LockfileError> {
        if let Some(settings) = self.lock_settings.get() {
            return Ok(settings);
        }
        let settings =
            crate::LockSettings::from_document(self.document, self.config.pnpm_version.as_ref())?;
        let _ = self.lock_settings.set(settings);
        Ok(self.lock_settings.get().expect("initialized lock settings"))
    }

    fn version_satisfies_range(&self, range: &str, version: &str) -> bool {
        {
            let pairs = self.verified_pairs.borrow();
            if pairs.iter().any(|(r, v)| r == range && v == version) {
                return true;
            }
        }
        let parsed_range = {
            let mut ranges = self.range_cache.borrow_mut();
            if let Some(cached) = ranges.get(range) {
                cached.clone()
            } else {
                let parsed = range.parse::<node_semver::Range>().ok();
                ranges.insert(range.to_owned(), parsed.clone());
                parsed
            }
        };
        let Some(parsed_range) = parsed_range else {
            return true;
        };
        let parsed_version = {
            let mut versions = self.version_cache.borrow_mut();
            if let Some(cached) = versions.get(version) {
                cached.clone()
            } else {
                let parsed = version.parse::<node_semver::Version>().ok();
                versions.insert(version.to_owned(), parsed.clone());
                parsed
            }
        };
        let Some(parsed_version) = parsed_version else {
            return true;
        };
        let ok = parsed_version.satisfies(&parsed_range);
        if ok {
            let mut pairs = self.verified_pairs.borrow_mut();
            if pairs.len() < 128 {
                pairs.insert((range.to_owned(), version.to_owned()));
            }
        }
        ok
    }

    pub(crate) fn optional_exclusion(&self) -> Result<impl Fn(&str) -> bool + '_, LockfileError> {
        let patterns = match self.ignored_optional.get() {
            Some(patterns) => patterns,
            None => {
                let raw = self
                    .config
                    .resolution
                    .ignored_optional_dependencies
                    .as_ref();
                let rules = match self.optional_rules {
                    OptionalRules::Disabled => Vec::new(),
                    OptionalRules::Configured => {
                        crate::model::config::optional_patterns(raw, true)?
                    }
                    OptionalRules::Sorted => crate::model::config::optional_patterns(raw, false)?,
                };
                self.ignored_optional
                    .get_or_init(|| rules.into_iter().map(str::to_owned).collect())
            }
        };
        Ok(move |name: &str| {
            crate::model::config::matches_patterns(patterns.iter().map(String::as_str), name)
        })
    }

    pub(crate) fn for_frozen_workspace(document: &'a Value, config: &'a WorkspaceConfig) -> Self {
        // pnpm 11.21+ on the 11.x line sorts mixed rules during the frozen check.
        // Fresh resolution uses the configured order, including for snapshot edges.
        let sorted = config
            .pnpm_version
            .as_ref()
            .is_some_and(|v| v.major() == 11 && v >= &node_semver::Version::from((11, 21, 0)));
        Self {
            optional_rules: if sorted {
                OptionalRules::Sorted
            } else {
                OptionalRules::Configured
            },
            ..Self::new(document, config)
        }
    }

    pub(crate) fn relevant(
        &self,
        name: &str,
        parent: &str,
        version: &str,
    ) -> Vec<&OverrideTarget<'a>> {
        self.by_name
            .get(name)
            .into_iter()
            .flatten()
            .filter(|rule| {
                rule.parent
                    .as_ref()
                    .is_none_or(|p| p.matches(Some(parent), Some(version)))
            })
            .map(|rule| &rule.target)
            .collect()
    }

    /// An optional registry dependency that failed to resolve is absent from
    /// the snapshot. When the runner changes how its override matches, the
    /// original declaration can make that edge appear again.
    pub(crate) fn unrecorded_runner_overrides(
        &self,
        previous: &Self,
        parent: &str,
        version: &str,
        body: &Value,
    ) -> Vec<&'a str> {
        if override_selector::npm_range_grammar(self.config)
            == override_selector::npm_range_grammar(previous.config)
        {
            return Vec::new();
        }
        self.by_name
            .keys()
            .copied()
            .filter(|name| {
                if crate::model::graph::dependency(body, name).is_some() {
                    return false;
                }
                let before = previous.relevant(name, parent, version);
                let after = self.relevant(name, parent, version);
                before.iter().any(|old| {
                    after
                        .iter()
                        .any(|new| old.selector == new.selector && old.range != new.range)
                })
            })
            .collect()
    }

    pub(crate) fn new(document: &'a Value, config: &'a WorkspaceConfig) -> Self {
        let mut by_name: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for (rule, value) in schema::section(document, "overrides").into_iter().flatten() {
            let (parent, name, range) = override_selector(rule);
            by_name.entry(name).or_default().push(OverrideRule {
                parent: parent.map(|p| OverrideParent::new(p, config)),
                target: OverrideTarget {
                    selector: rule,
                    range: range.map(|r| OverrideRange::new(r, config)),
                    value,
                },
            });
        }
        Self {
            document,
            by_name,
            ignored_optional: OnceCell::new(),
            lock_settings: OnceCell::new(),
            range_cache: RefCell::new(HashMap::new()),
            version_cache: RefCell::new(HashMap::new()),
            verified_pairs: RefCell::new(HashSet::new()),
            // pnpm's native resolver began applying optional exclusions to fresh
            // importer and package manifests in 12.4.1. Earlier 12.x frozen
            // checks already used the configured patterns.
            optional_rules: if config
                .pnpm_version
                .as_ref()
                .is_some_and(|v| v.major() == 12 && v < &node_semver::Version::from((12, 4, 1)))
            {
                OptionalRules::Disabled
            } else {
                OptionalRules::Configured
            },
            config,
        }
    }

    pub(crate) fn same_rules(&self, other: &Self) -> bool {
        if self.config.override_tie_break != other.config.override_tie_break
            && self.by_name.values().any(|rules| rules.len() > 1)
        {
            return false;
        }
        self.by_name.len() == other.by_name.len()
            && self.by_name.iter().all(|(name, left)| {
                other.by_name.get(name).is_some_and(|right| {
                    if left == right {
                        return true;
                    }
                    // Different parent packages never compete. Parent-qualified
                    // rules also take precedence over generic rules regardless
                    // of their relative position in the configuration.
                    let mut left: Vec<_> = left.iter().collect();
                    let mut right: Vec<_> = right.iter().collect();
                    left.sort_by_key(|rule| rule.parent.as_ref().map(|parent| parent.name));
                    right.sort_by_key(|rule| rule.parent.as_ref().map(|parent| parent.name));
                    left == right
                })
            })
    }

    /// Mirror pnpm's direct-dependency override selection. Parent-qualified rules
    /// take precedence; overlapping rules use pnpm's most-specific selection order.
    pub(crate) fn apply(
        &self,
        manifest: &Value,
        importer: &str,
        name: &str,
        specifier: &'a str,
    ) -> Result<Option<Cow<'a, str>>, LockfileError> {
        match self.select(manifest, name, specifier)? {
            Some(value) => self.resolve(importer, name, value),
            None => Ok(Some(Cow::Borrowed(specifier))),
        }
    }

    pub(crate) fn select(
        &self,
        manifest: &Value,
        name: &str,
        specifier: &str,
    ) -> Result<Option<&'a str>, LockfileError> {
        let Some(rules) = self.by_name.get(name) else {
            return Ok(None);
        };
        let specifier = if self.config.matches_catalog_ranges() {
            self.config
                .catalog_specifier(name, specifier)
                .unwrap_or(specifier)
        } else {
            specifier
        };
        let mut generic: Option<(Option<&str>, &str)> = None;
        let mut qualified: Option<(Option<&str>, &str)> = None;
        let stable_declaration = ExactRelease::new();
        for rule in rules {
            if rule.parent.as_ref().is_some_and(|parent| {
                !parent.matches(manifest["name"].as_str(), manifest["version"].as_str())
            }) {
                continue;
            }
            if rule
                .target
                .range
                .as_ref()
                .is_some_and(|range| !range.intersects(specifier, &stable_declaration))
            {
                continue;
            }
            let range = rule.target.range.as_ref().map(|r| r.text);
            let value = rule.target.value.as_str().ok_or_else(|| {
                LockfileError::InvalidDocument(format!(
                    "override {:?} must be a string",
                    rule.target.selector
                ))
            })?;
            let best = if rule.parent.is_some() {
                &mut qualified
            } else {
                &mut generic
            };
            if best.is_none_or(|(old, _)| {
                intersects(old, range.unwrap_or(""))
                    && (self.config.override_tie_break == OverrideTieBreak::Last
                        || !intersects(range, old.unwrap_or("")))
            }) {
                *best = Some((range, value));
            }
        }
        Ok(qualified.or(generic).map(|(_, value)| value))
    }

    pub(crate) fn resolve(
        &self,
        importer: &str,
        name: &str,
        mut value: &'a str,
    ) -> Result<Option<Cow<'a, str>>, LockfileError> {
        if value == "-" {
            return Ok(None);
        }
        if let Some(catalog) = schema::catalog_name(value) {
            value = self
                .config
                .catalog_specifier(name, value)
                .or_else(|| self.document["catalogs"][catalog][name]["specifier"].as_str())
                .ok_or_else(|| {
                    LockfileError::InvalidDocument(format!(
                        "override for {name} references a missing catalog entry"
                    ))
                })?;
        }
        for protocol in ["link:", "file:"] {
            if let Some(path) = value.strip_prefix(protocol)
                && !path.starts_with('/')
                && path.as_bytes().get(1) != Some(&b':')
            {
                let path = schema::linked_importer(".", path);
                let relative = schema::relative_path(importer, &path).ok_or_else(|| {
                    missing(
                        &["importers", importer, name],
                        "cannot compute a workspace-relative link from an external importer without the root directory name",
                    )
                })?;
                return Ok(Some(Cow::Owned(format!("{protocol}{relative}"))));
            }
        }
        Ok(Some(Cow::Borrowed(value)))
    }
}

/// Resolve a pnpm `$dependency` override against the authored root manifest.
///
/// # Errors
/// Returns a resolution error if the referenced dependency is absent.
pub fn root_override<'a>(
    root: Option<&'a Value>,
    selector: &str,
    name: &str,
) -> Result<&'a str, LockfileError> {
    root.and_then(|m| {
        ["optionalDependencies", "dependencies", "devDependencies"]
            .into_iter()
            .find_map(|g| m.get(g)?.get(name)?.as_str())
    })
    .filter(|spec| !spec.is_empty())
    .ok_or_else(|| {
        missing(
            &["overrides", selector],
            "missing referenced root dependency",
        )
    })
}

/// Resolve catalog and root-manifest references while preserving selector order.
pub(crate) fn effective_overrides(
    config: &crate::WorkspaceConfig,
    root: Option<&Value>,
) -> Result<Option<Value>, LockfileError> {
    let Some(overrides) = &config.overrides else {
        return Ok(None);
    };
    let mut rules = serde_json::Map::new();
    for (selector, replacement) in overrides {
        let mut value = replacement.as_str();
        if let Some(name) = value.strip_prefix('$') {
            value = root_override(root, selector, name)?;
        }
        if schema::catalog_name(value).is_some() {
            let (_, name, _) = override_selector(selector);
            value = config.catalog_specifier(name, value).ok_or_else(|| {
                missing(
                    &["overrides", selector],
                    "missing referenced catalog declaration",
                )
            })?;
        }
        rules.insert(selector.clone(), Value::from(value));
    }
    Ok((!rules.is_empty()).then_some(Value::Object(rules)))
}
