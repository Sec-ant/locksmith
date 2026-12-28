mod directory;
mod file_overrides;
pub(crate) use directory::{check_directory, directory_specifiers, peer_declarations};
mod legacy_order;
mod override_selector;

pub(crate) use file_overrides::check_transitive_file_overrides;
use override_selector::{DeclarationRange, OverrideRange};
pub(crate) use override_selector::{
    NpmRange, OverrideParent, native_strict_range, npm_range_grammar, npm_range_membership,
    npm_range_valid, npm_version_valid, parse_npm_version,
};

use std::{
    borrow::Cow,
    cell::{OnceCell, RefCell},
    collections::{BTreeMap, BTreeSet, HashMap},
};

pub(crate) use crate::model::error::mismatch;
use crate::{
    LockfileError, OverrideTieBreak, Value, WorkspaceConfig, model::error::missing, model::pin,
    model::schema,
};
pub(crate) use schema::{PnpmManager, parent_matches};

pub(crate) fn types_peer_name(name: &str) -> Option<String> {
    (!name.starts_with("@types/")).then(|| {
        format!(
            "@types/{}",
            name.trim_start_matches('@').replacen('/', "__", 1)
        )
    })
}

/// The override grammar is separate from other package selectors (such as
/// allowedVersions and packageExtensions).
pub(crate) fn override_selector(rule: &str) -> (Option<&str>, &str, Option<&str>) {
    schema::override_selector(schema::OverrideGroup::split(rule).0)
}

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
        let runner = config.and_then(|c| c.pnpm_version.as_ref()).or_else(|| {
            recorded
                .filter(|v| crate::RunnerSemantics::for_version(Some(v)).bootstrap_environment())
        });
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

fn runtime_dependencies<'a>(
    manifest: &'a Value,
    field: &'a str,
) -> impl Iterator<Item = (&'static str, String)> + 'a {
    downloaded_runtimes(manifest, field)
        .filter(move |(name, _)| manifest[field].get(*name).is_none())
}

fn downloaded_runtimes<'a>(
    manifest: &'a Value,
    field: &str,
) -> impl Iterator<Item = (&'static str, String)> + 'a {
    let engines = match field {
        "devDependencies" => manifest.get("devEngines"),
        "dependencies" => manifest.get("engines"),
        _ => None,
    };
    let runtimes = engines
        .and_then(|e| e.get("runtime"))
        .map_or(&[][..], |value| {
            value
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_else(|| std::slice::from_ref(value))
        });
    ["node", "deno", "bun"].into_iter().filter_map(move |name| {
        let runtime = runtimes.iter().find(|v| v["name"] == name)?;
        let version = runtime["version"].as_str()?.trim();
        (runtime["onFail"] == "download").then(|| (name, format!("runtime:{version}")))
    })
}

/// pnpm precedence: optional > production > dev > auto-installed peers.
pub(crate) fn declarations<'a>(
    manifest: &'a Value,
    overrides: &Overrides<'a>,
    importer: &str,
) -> Result<Declarations<'a>, LockfileError> {
    let ignores_optional = overrides.optional_exclusion()?;
    // pnpm 12 checks optional exclusions after peers have entered the production group.
    let exclude_peer = overrides.config.runner_semantics().native_resolver();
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
            .optional_exclusions_for(overrides.document)
            .is_some()
            && (matches!(field, "dependencies" | "optionalDependencies")
                || (exclude_peer && field == "peerDependencies"));
        for (name, specifier) in runtime_dependencies(manifest, field) {
            match overrides.select(manifest, name, &specifier, Some(field))? {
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
            // The optional declaration shadows production before overrides
            // are applied; removing it must not resurrect the production edge.
            if field == "dependencies" && manifest["optionalDependencies"].get(name).is_some() {
                continue;
            }
            let replacement = overrides.select(manifest, name, specifier, Some(field))?;
            let effective = match replacement {
                Some(value) => overrides.resolve(importer, name, value)?,
                None => Some(Cow::Borrowed(specifier)),
            };
            let Some(mut effective) = effective else {
                continue;
            };
            if field == "peerDependencies" {
                let nonrange =
                    replacement.is_some() && !valid_peer_range(&effective, overrides.config);
                let promoted = nonrange && promotes_nonrange_peers(overrides.config);
                if nonrange && !promoted {
                    effective = Cow::Borrowed(specifier);
                }
                // pnpm 10 through 12.16 promoted a peer overridden to a local
                // link even when the importer already declared it for development.
                let replaces_dev = promoted
                    && overrides
                        .config
                        .runner_semantics()
                        .promoted_peer_replaces_dev();
                if (!promoted && !settings.auto_install_peers)
                    || (!replaces_dev && result.contains_key(name.as_str()))
                {
                    continue;
                }
            }
            result.insert(name.as_str(), (group, effective));
        }
    }
    let runner = overrides.config.runner_semantics();
    if schema::is_v13(overrides.document) && runner.v13_tools() {
        for (name, (group, spec)) in &mut result {
            if let Some(version) = spec.strip_prefix("runtime:") {
                // Frozen installs accept either spelling. When a declaration
                // is new, use the target runner's spelling.
                let recorded =
                    &overrides.document["importers"][importer][*group][*name]["specifier"];
                if recorded
                    .as_str()
                    .map_or(runner.writes_tool_specifiers(), |s| s.starts_with("tool:"))
                {
                    *spec = Cow::Owned(format!("tool:{version}"));
                }
            }
        }
    }
    if settings.exclude_links_from_lockfile {
        result.retain(|_, (_, specifier)| !specifier.starts_with("link:"));
    }
    Ok(result)
}

/// A frozen lock can omit an optional on a platform-filtered install. When
/// assembling a new graph, require evidence for the specific release too.
pub(crate) fn account_for_platforms(
    declarations: &mut Declarations<'_>,
    config: &WorkspaceConfig,
    importer: &str,
    sources: &[&Value],
    registry: Option<&crate::RegistryMetadata>,
    links: &super::workspace_links::WorkspaceLinks<'_>,
) {
    let Some(targets) = config.resolution_platforms() else {
        return;
    };
    declarations.retain(|name, (group, spec)| {
        if *group != "optionalDependencies"
            || (sources.iter().any(|doc| {
                schema::DEPENDENCY_GROUPS
                    .iter()
                    .any(|field| doc["importers"][importer][*field].get(*name).is_some())
            }) && !matches!(
                links.link_evidence(importer, group, name, spec, sources, registry),
                super::workspace_links::LinkEvidence::Fresh(_)
            ))
        {
            return true;
        }
        if links.implicit_optional(importer, name, spec, registry) {
            return !config.resolution.lock.exclude_links_from_lockfile;
        }
        registry.and_then(|r| excluded_on_all_targets(config, r, targets, name, spec)) != Some(true)
    });
}

pub(crate) fn excluded_on_all_targets(
    config: &WorkspaceConfig,
    registry: &crate::RegistryMetadata,
    targets: &[Value],
    name: &str,
    spec: &str,
) -> Option<bool> {
    if config.resolution.has_pnpmfile() && !registry.hook_processed {
        return None;
    }
    let (package, selector) = config.registry_request(name, config.catalog_specifier(name, spec)?);
    let key = registry.selected_direct(package, selector)?;
    let manifest = &registry.releases[key].manifest;
    let excludes = |field: &str, target: &str| {
        let constraint = &manifest[field];
        let rules = constraint
            .as_array()
            .map_or(std::slice::from_ref(constraint), Vec::as_slice);
        let mut has_allowlist = false;
        let mut allowed = false;
        for rule in rules.iter().filter_map(Value::as_str) {
            if let Some(excluded) = rule.strip_prefix('!') {
                if excluded == target {
                    return true;
                }
            } else {
                has_allowlist = true;
                allowed |= rule == "any" || rule == target;
            }
        }
        has_allowlist && !allowed
    };
    Some(targets.iter().all(|target| {
        target
            .as_str()
            .and_then(|t| t.split_once('-'))
            .is_some_and(|(os, rest)| {
                let (cpu, suffix) = rest.split_once('-').unwrap_or((rest, ""));
                excludes("os", os)
                    || excludes("cpu", cpu)
                    || os == "linux"
                        && excludes(
                            "libc",
                            if suffix.starts_with("musl") {
                                "musl"
                            } else {
                                "glibc"
                            },
                        )
            })
    }))
}

/// Runner policy for published optional release and promoted peer declarations.
/// These boundaries also change the evidence that can be transferred between
/// lockfiles, even when the override selection itself is identical.
pub(crate) fn records_fallback_peers(config: &WorkspaceConfig) -> bool {
    config.runner_semantics().peer_override() != crate::PeerOverridePolicy::Promote
}

pub(crate) fn promotes_nonrange_peers(config: &WorkspaceConfig) -> bool {
    config.runner_semantics().peer_override() != crate::PeerOverridePolicy::KeepOriginalPeer
}

pub(crate) fn removes_metadata_only_peers(config: &WorkspaceConfig) -> bool {
    config.runner_semantics().removes_metadata_only_peers()
}

pub(crate) fn promotes_over_optional(config: &WorkspaceConfig) -> bool {
    config.runner_semantics().promotes_over_optional()
}

pub(crate) fn unresolvable_optional_specifier(specifier: &str, config: &WorkspaceConfig) -> bool {
    let release = crate::model::pin::alias(specifier).map_or(specifier, |(_, v)| v);
    if config.runner_semantics().native_optional_release_grammar() {
        return release.parse::<node_semver::Range>().is_err()
            && js_semver::Version::parse(release).is_ok();
    }

    // An npm alias can hide a runner-specific range even though the whole
    // expression is not a peer range. Keep dist-tags and non-range protocols
    // out of this check; require positive range evidence in another JS stage.
    use crate::model::config::NpmRangeSyntax;
    config.runner_semantics().javascript_resolver()
        && pin::alias(config.registry_specifier(specifier)).is_some_and(|(_, selector)| {
            !config.valid_range(selector)
                && !pin::is_dist_tag(selector)
                && [
                    NpmRangeSyntax::VersionBuild,
                    NpmRangeSyntax::ComparatorBuild,
                    NpmRangeSyntax::GlobalBuild,
                    NpmRangeSyntax::OrderedWildcards,
                ]
                .into_iter()
                .any(|syntax| NpmRange::parse_with_syntax(selector, syntax).is_some())
        })
}

pub(crate) fn valid_peer_range(specifier: &str, config: &WorkspaceConfig) -> bool {
    specifier.contains("workspace:")
        || specifier.contains("catalog:")
        || config.valid_range(specifier)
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

// Project flags follow the final dependency set after overrides, exclusions
// and workspace link elision. Keep standalone maps for older writers.
pub(crate) fn dependencies_meta<'a>(
    id: &str,
    manifest: &'a Value,
    record: &Value,
    declarations: &Declarations<'_>,
    overrides: &Overrides<'_>,
) -> Result<Option<Cow<'a, Value>>, LockfileError> {
    let Some(meta) = manifest.get("dependenciesMeta") else {
        return Ok(None);
    };
    let fields = meta
        .as_object()
        .ok_or_else(|| LockfileError::InvalidManifest(id.into()))?;
    let config = overrides.config;
    if !schema::is_v13(overrides.document)
        || config.runner_semantics().separate_v13_metadata()
        || (config.pnpm_version.is_none() && !schema::can_inline_meta(record))
    {
        return Ok(Some(Cow::Borrowed(meta)));
    }
    let mut recorded = serde_json::Map::new();
    for (name, flags) in fields {
        if !declarations.contains_key(name.as_str()) {
            continue;
        }
        let flags: serde_json::Map<_, _> = schema::PROJECT_FLAGS
            .into_iter()
            .filter(|flag| {
                flags[*flag] == true && (*flag != "tool" || config.runner_semantics().v13_tools())
            })
            .map(|flag| (flag.into(), Value::Bool(true)))
            .collect();
        if !flags.is_empty() {
            recorded.insert(name.clone(), flags.into());
        }
    }
    Ok((!recorded.is_empty()).then(|| Cow::Owned(recorded.into())))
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
                    ws.check_pin(document, importer, name, specifier, version, importer)?;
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
                let wildcard = range == "*"
                    && overrides
                        .config
                        .runner_semantics()
                        .accepts_wildcard_prerelease(specifier);
                if !wildcard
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
    // Match pnpm's frozen check. Mutations verify new omissions separately.
    if let Some(targets) = overrides.config.resolution_platforms()
        && document["settings"]["resolvePlatforms"]
            .as_array()
            .map(Vec::as_slice)
            == Some(targets)
    {
        expected.retain(|name, (group, _)| {
            *group != "optionalDependencies" || actual.contains_key(name)
        });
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
    if dependencies_meta(importer, manifest, record, &expected, overrides)?
        .as_deref()
        .unwrap_or(&empty)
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

impl OverrideRule<'_> {
    fn applies_to(&self, parent: &str, version: &str) -> bool {
        self.parent
            .as_ref()
            .is_none_or(|p| p.matches(Some(parent), Some(version)))
    }
}

// The parent has already matched its actual release in Overrides::relevant.
// The target still depends on the original child declaration and runner.
#[derive(PartialEq)]
pub(crate) struct OverrideTarget<'a> {
    pub(crate) selector: &'a str,
    range: Option<OverrideRange<'a>>,
    group: Option<schema::OverrideGroup>,
    pub(crate) value: &'a Value,
}

impl OverrideTarget<'_> {
    pub(crate) fn requires_authored_group(&self) -> bool {
        self.group.is_some()
    }

    /// A checked ordinary edge can be retained under the effective extension
    /// selector but cannot be rewritten without knowing the published role.
    /// With no recorded peer declaration, a range-valued peer override
    /// cannot promote a peer into an ordinary dependency.
    pub(crate) fn compatible_recorded_group(
        rules: &[&Self],
        field: &str,
        config: &WorkspaceConfig,
    ) -> bool {
        !rules.is_empty()
            && rules.iter().all(|rule| {
                rule.group.is_none_or(|group| group.matches(field))
                    || rule.group == Some(schema::OverrideGroup::Peer)
                        && rule
                            .value
                            .as_str()
                            .is_some_and(|spec| valid_peer_range(spec, config))
            })
    }

    pub(crate) fn removes_any_optional(&self) -> bool {
        self.group == Some(schema::OverrideGroup::Optional)
            && self.range.is_none()
            && self.value.as_str() == Some("-")
    }

    pub(crate) fn excludes_group(&self, field: &str) -> bool {
        self.group.is_some_and(|group| !group.matches(field))
    }

    pub(crate) fn depends_on_authored_range(&self) -> bool {
        self.range.is_some()
    }

    pub(crate) fn is_conditional(&self) -> bool {
        self.range.is_some() || self.group.is_some()
    }

    /// A nonempty set of applicable, unconditional target selectors has a
    /// replacement independent of the package's authored dependency range.
    pub(crate) fn all_unconditional(rules: &[&Self]) -> bool {
        match rules {
            [] => false,
            rules => rules.iter().all(|rule| !rule.is_conditional()),
        }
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
    group_names: BTreeMap<Option<&'a str>, BTreeSet<&'a str>>,
    ignored_optional: OnceCell<Vec<String>>,
    lock_settings: OnceCell<crate::LockSettings>,
    range_cache: RefCell<HashMap<String, Option<node_semver::Range>>>,
    version_cache: RefCell<HashMap<String, Option<node_semver::Version>>>,
    verified_pairs: RefCell<Vec<(String, String)>>,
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
        if npm_range_grammar(self.config) {
            // A non-registry selector or pin has no range-membership check.
            let ok = npm_range_membership(range, version, self.config).unwrap_or(true);
            if ok {
                let mut pairs = self.verified_pairs.borrow_mut();
                if pairs.len() < 128 {
                    pairs.push((range.to_owned(), version.to_owned()));
                }
            }
            return ok;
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
                pairs.push((range.to_owned(), version.to_owned()));
            }
        }
        ok
    }

    pub(crate) fn optional_exclusion(&self) -> Result<impl Fn(&str) -> bool + '_, LockfileError> {
        let patterns = match self.ignored_optional.get() {
            Some(patterns) => patterns,
            None => {
                let raw = self.config.optional_exclusions_for(self.document).as_ref();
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
        let sorted = config.runner_semantics().sorted_frozen_optional_patterns();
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
        let rules: Vec<_> = self
            .by_name
            .get(name)
            .into_iter()
            .flatten()
            .filter(|rule| rule.applies_to(parent, version))
            .collect();
        // An unconditional parent-qualified selector always matches the
        // declaration, so generic selectors can never enter the ranking.
        let qualified = rules
            .iter()
            .any(|rule| rule.parent.is_some() && !rule.target.is_conditional());
        rules
            .into_iter()
            .filter(|rule| !qualified || rule.parent.is_some())
            .map(|rule| &rule.target)
            .collect()
    }

    /// An unconditional override can identify an ordinary link without the
    /// original published selector or a snapshot for the linked directory.
    pub(crate) fn fixed_link_target(
        &self,
        parent: &str,
        version: &str,
        name: &str,
    ) -> Result<Option<Cow<'a, str>>, LockfileError> {
        if !OverrideTarget::all_unconditional(&self.relevant(name, parent, version)) {
            return Ok(None);
        }
        let manifest = serde_json::json!({"name":parent, "version":version});
        Ok(self
            .apply(&manifest, ".", name, "*", None)?
            .filter(|target| target.starts_with("link:")))
    }

    /// Compare the complete ordered rule context, not only individual
    /// selectors. A witness is transferable only if both contexts apply the
    /// same competing rules under the same tie-breaking policy.
    pub(crate) fn same_applicable_rules(
        &self,
        other: &Self,
        name: &str,
        parent: &str,
        version: &str,
    ) -> bool {
        let rules = self.relevant(name, parent, version);
        rules == other.relevant(name, parent, version)
            && (rules.len() <= 1 || self.same_ranking_policy(other))
            && rules.iter().all(|rule| {
                rule.value.as_str().is_none_or(|value| {
                    unresolvable_optional_specifier(value, self.config)
                        == unresolvable_optional_specifier(value, other.config)
                        && (value != "-"
                            || removes_metadata_only_peers(self.config)
                                == removes_metadata_only_peers(other.config))
                        && (value == "-" || {
                            let range = valid_peer_range(value, self.config);
                            range == valid_peer_range(value, other.config)
                                && (range
                                    || (promotes_over_optional(self.config)
                                        == promotes_over_optional(other.config)
                                        && records_fallback_peers(self.config)
                                            == records_fallback_peers(other.config)
                                        && promotes_nonrange_peers(self.config)
                                            == promotes_nonrange_peers(other.config)))
                        })
                })
            })
    }

    /// Compare inherited records from the same runner. Only rules for their
    /// dependencies matter, including those that could have hidden an edge.
    pub(crate) fn record_compatibility(self, target: &Self) -> impl Fn(&str, &Value) -> bool {
        let same = self.same_rules(target);
        let mut omitted = Vec::new();
        if !same {
            for (&name, rules) in &self.by_name {
                if rules.iter().any(|rule| {
                    rule.target.value.as_str().is_some_and(|value| {
                        value == "-" || unresolvable_optional_specifier(value, self.config)
                    })
                }) {
                    omitted.push(name);
                }
            }
        }
        move |key, record| {
            if same {
                return true;
            }
            let pkg = pin::package_key(key);
            pin::manifest_identity(pkg, &self.document["packages"][pkg]).is_some_and(
                |(parent, version)| {
                    [
                        "dependencies",
                        "optionalDependencies",
                        "peerDependencies",
                        "peerDependenciesMeta",
                    ]
                    .into_iter()
                    .flat_map(|group| schema::section(record, group).into_iter().flatten())
                    .map(|(name, _)| name.as_str())
                    .chain(omitted.iter().copied())
                    .all(|name| self.same_applicable_rules(target, name, parent, version))
                },
            )
        }
    }

    /// Test whether an entire parent snapshot has the same rule context.
    /// Inspect names in both configurations, including absent edges: a rule
    /// change may restore a dependency omitted by the source installation.
    pub(crate) fn same_parent_rules(&self, other: &Self, parent: &str, version: &str) -> bool {
        self.by_name
            .keys()
            .chain(other.by_name.keys())
            .all(|name| self.same_applicable_rules(other, name, parent, version))
    }

    /// Group-qualified rule changes require the authored dependency role
    /// regardless of the installed edge or whether its selected pin changed.
    pub(crate) fn changed_group_rule(
        &self,
        previous: &Self,
        name: &str,
        parent: &str,
        version: &str,
    ) -> bool {
        self.relevant(name, parent, version)
            .iter()
            .chain(&previous.relevant(name, parent, version))
            .any(|rule| rule.requires_authored_group())
            && !self.same_applicable_rules(previous, name, parent, version)
    }

    /// Group-qualified changes can alter a recorded peer's role even when
    /// the package manager version did not change.
    pub(crate) fn changed_group_overrides(
        &self,
        previous: &Self,
        parent: &str,
        version: &str,
        changed: Option<&BTreeSet<&'a str>>,
    ) -> Vec<&'a str> {
        // Convergence knows which names changed. Intersect before evaluating
        // parent ranges, including rules that left no edge in either graph.
        // Merge also accounts for changes in the runner's rule semantics.
        let mut names = BTreeSet::new();
        for rules in [self, previous] {
            for key in [None, Some(parent)] {
                if let Some(bucket) = rules.group_names.get(&key) {
                    match changed {
                        Some(changed) => names.extend(bucket.intersection(changed).copied()),
                        None => names.extend(bucket.iter().copied()),
                    }
                }
            }
        }
        names
            .into_iter()
            .filter(|name| self.changed_group_rule(previous, name, parent, version))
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
        if self.config.runner_semantics().npm_range_syntax()
            == previous.config.runner_semantics().npm_range_syntax()
            && promotes_over_optional(self.config) == promotes_over_optional(previous.config)
            && records_fallback_peers(self.config) == records_fallback_peers(previous.config)
            && self.same_ranking_policy(previous)
            && promotes_nonrange_peers(self.config) == promotes_nonrange_peers(previous.config)
            && removes_metadata_only_peers(self.config)
                == removes_metadata_only_peers(previous.config)
        {
            return Vec::new();
        }
        // The change can affect the parent selector, the target selector, or
        // the set/order of applicable rules. A previously omitted edge may
        // need restoring even when one side has no applicable rules at all.
        self.by_name
            .keys()
            .chain(previous.by_name.keys())
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|name| {
                crate::model::graph::dependency(body, name).is_none()
                    && !self.same_applicable_rules(previous, name, parent, version)
            })
            .collect()
    }

    pub(crate) fn new(document: &'a Value, config: &'a WorkspaceConfig) -> Self {
        let mut by_name: BTreeMap<_, Vec<_>> = BTreeMap::new();
        let mut group_names = BTreeMap::<_, BTreeSet<_>>::new();
        for (rule, value) in schema::section(document, "overrides").into_iter().flatten() {
            let (parent, name, range) = override_selector(rule);
            let group = schema::OverrideGroup::split(rule).1;
            if group.is_some() {
                group_names
                    .entry(parent.map(|p| pin::selector(p).0))
                    .or_default()
                    .insert(name);
            }
            by_name.entry(name).or_default().push(OverrideRule {
                parent: parent.map(|p| OverrideParent::new(p, config)),
                target: OverrideTarget {
                    selector: rule,
                    group,
                    range: range.map(|r| OverrideRange::new(r, config)),
                    value,
                },
            });
        }
        Self {
            document,
            by_name,
            group_names,
            ignored_optional: OnceCell::new(),
            lock_settings: OnceCell::new(),
            range_cache: RefCell::new(HashMap::new()),
            version_cache: RefCell::new(HashMap::new()),
            verified_pairs: RefCell::new(Vec::new()),
            // pnpm's native resolver began applying optional exclusions to fresh
            // importer and package manifests in 12.4.1. Earlier 12.x frozen
            // checks already used the configured patterns.
            optional_rules: if !config.runner_semantics().fresh_optional_exclusions() {
                OptionalRules::Disabled
            } else {
                OptionalRules::Configured
            },
            config,
        }
    }

    fn same_ranking_policy(&self, other: &Self) -> bool {
        self.config.override_tie_break == other.config.override_tie_break
            && self.config.runner_semantics().subset_override_precedence()
                == other.config.runner_semantics().subset_override_precedence()
    }

    pub(crate) fn same_rules(&self, other: &Self) -> bool {
        if !self.same_ranking_policy(other) && self.by_name.values().any(|rules| rules.len() > 1) {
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
        group: Option<&str>,
    ) -> Result<Option<Cow<'a, str>>, LockfileError> {
        match self.select(manifest, name, specifier, group)? {
            Some(value) => self.resolve(importer, name, value),
            None => Ok(Some(Cow::Borrowed(specifier))),
        }
    }

    pub(crate) fn select(
        &self,
        manifest: &Value,
        name: &str,
        specifier: &str,
        group: Option<&str>,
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
        let mut generic = Vec::new();
        let mut qualified = Vec::new();
        let mut unknown_generic_group = None;
        let mut unknown_parent_group = None;
        let declaration = DeclarationRange::default();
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
                .is_some_and(|range| !range.intersects(specifier, &declaration))
            {
                continue;
            }
            if let Some(required) = rule.target.group {
                let Some(group) = group else {
                    let unknown = if rule.parent.is_some() {
                        &mut unknown_parent_group
                    } else {
                        &mut unknown_generic_group
                    };
                    *unknown = Some(rule.target.selector);
                    continue;
                };
                if !required.matches(group) {
                    continue;
                }
            }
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
            best.push((rule, value));
        }
        if let Some(selector) = unknown_parent_group.or({
            if qualified.is_empty() {
                unknown_generic_group
            } else {
                None
            }
        }) {
            return Err(missing(
                &["overrides", selector],
                "group-qualified override requires the authored dependency group",
            ));
        }
        let mut matches = if qualified.is_empty() {
            generic
        } else {
            qualified
        };
        // Authored group specificity predates Cartesian subset ranking.
        // Both runner ranking policies operate within the same typed tier.
        let typed = matches.iter().any(|(rule, _)| rule.target.group.is_some());
        matches.retain(|(rule, _)| !typed || rule.target.group.is_some());
        if self.config.runner_semantics().subset_override_precedence() {
            let covers = |broad: &OverrideRule<'_>, narrow: &OverrideRule<'_>| {
                broad.parent.as_ref().is_none_or(|parent| {
                    narrow
                        .parent
                        .as_ref()
                        .is_some_and(|other| parent.covers(other))
                }) && broad
                    .target
                    .range
                    .as_ref()
                    .is_none_or(|range| range.covers(narrow.target.range.as_ref()))
            };
            // A narrower rule often rules out several equivalent selectors.
            // Recheck it first without changing the order of tied candidates.
            let mut narrower = None;
            let mut undominated = matches.iter().filter(|(candidate, _)| {
                let dominates = |other: &OverrideRule<'_>| {
                    covers(candidate, other) && !covers(other, candidate)
                };
                if narrower.is_some_and(dominates) {
                    return false;
                }
                narrower = matches
                    .iter()
                    .map(|&(rule, _)| rule)
                    .find(|other| dominates(other));
                narrower.is_none()
            });
            return Ok(match self.config.override_tie_break {
                OverrideTieBreak::Last => undominated.next_back(),
                _ => undominated.next(),
            }
            .map(|(_, value)| *value));
        }
        let mut matches: Vec<_> = matches
            .into_iter()
            .map(|(rule, value)| (rule.target.range.as_ref(), value))
            .collect();
        let intersects = |left: Option<&OverrideRange<'_>>, right| {
            left.is_none_or(|left| left.intersects_selector(right))
        };
        if override_selector::npm_range_grammar(self.config)
            && self.config.override_tie_break == OverrideTieBreak::Last
        {
            legacy_order::order(&mut matches, |(a, _), (b, _)| intersects(b, a));
            return Ok(matches.first().map(|(_, value)| *value));
        }
        Ok(matches
            .into_iter()
            .reduce(|old, candidate| {
                if intersects(old.0, candidate.0)
                    && (self.config.override_tie_break == OverrideTieBreak::Last
                        || !intersects(candidate.0, old.0))
                {
                    candidate
                } else {
                    old
                }
            })
            .map(|(_, value)| value))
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
                && let super::workspace_links::LocalPathIdentity::Workspace(path) =
                    super::workspace_links::local_path_identity(path)
            {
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

/// Expand catalog targets before interpreting the ordinary override rules.
/// An expanded selector cannot compete with another rule for the same
/// package at the same parent priority, even when their ranges differ.
fn expand_catalog_targets<'a>(
    config: &'a WorkspaceConfig,
    overrides: &'a [(String, String)],
) -> Result<Cow<'a, [(String, String)]>, LockfileError> {
    if !config.runner_semantics().catalog_wildcards()
        || !overrides
            .iter()
            .any(|(k, v)| k.contains('*') && schema::catalog_name(v).is_some())
    {
        return Ok(Cow::Borrowed(overrides));
    }
    let mut expanded = Vec::new();
    let mut seen = HashMap::new();
    for (selector, value) in overrides {
        let rule = selector.trim();
        let (parent, target, _) = override_selector(rule);
        let scope = parent.map(|p| pin::selector(p).0);
        let mut record = |name, from_catalog| {
            if let Some(wildcard) = seen.insert((scope, name), from_catalog)
                && (wildcard || from_catalog)
            {
                return Err(LockfileError::InvalidDocument(format!(
                    "catalog wildcard overlaps another override for {name} in {selector:?}"
                )));
            }
            Ok(())
        };
        if let Some(catalog) = schema::catalog_name(value).filter(|_| target.contains('*')) {
            let names = config
                .catalogs
                .get(catalog)
                .into_iter()
                .flat_map(|c| c.keys())
                .filter(|n| {
                    super::registry::valid_name(n)
                        && super::config::matches_patterns(std::iter::once(target), n)
                });
            let start = expanded.len();
            let (_, suffix) = rule[parent.map_or(0, str::len)..]
                .split_once(target)
                .expect("the target is part of the override selector");
            for name in names {
                record(name.as_str(), true)?;
                let key = match parent {
                    Some(p) => format!("{p}>{name}{suffix}"),
                    None => format!("{name}{suffix}"),
                };
                expanded.push((key, value.clone()));
            }
            if expanded.len() == start {
                return Err(missing(
                    &["overrides", selector],
                    format!("catalog {catalog:?} has no package matching {target:?}"),
                ));
            }
        } else {
            record(target, false)?;
            expanded.push((selector.clone(), value.clone()));
        }
    }
    Ok(Cow::Owned(expanded))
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
    for (selector, replacement) in expand_catalog_targets(config, overrides)?.iter() {
        let rule = selector.trim();
        let semantics = config.runner_semantics();
        let group_selector = schema::OverrideGroup::split(rule).1;
        let (parent, target, range) = override_selector(rule);
        let wildcard = target.contains('*')
            || parent.is_some_and(|parent| pin::selector(parent).0.contains('*'));
        // Fail explicitly on newer selector families whose graph-wide
        // applicability/reconstruction is not represented by this model.
        // A wildcard version range is not a wildcard package name.
        if (group_selector.is_some()
            && (!semantics.extended_override_selectors() || target.trim().is_empty()))
            || parent.is_some_and(|p| schema::OverrideGroup::split(p).1.is_some())
            || (wildcard && semantics.extended_override_selectors())
            || (range == Some("") && semantics.convergence_overrides())
        {
            return Err(LockfileError::InvalidDocument(format!(
                "unsupported pnpm override selector {selector:?}"
            )));
        }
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
        let recorded_selector = if semantics.native_resolver() {
            rule.to_owned()
        } else {
            selector.clone()
        };
        if rules
            .insert(recorded_selector, Value::from(value))
            .is_some_and(|previous| previous.as_str() != Some(value))
        {
            return Err(LockfileError::InvalidDocument(format!(
                "multiple authored override selectors normalize to {rule:?}"
            )));
        }
    }
    Ok((!rules.is_empty()).then_some(Value::Object(rules)))
}

#[cfg(test)]
mod override_contracts {
    use super::*;
    use serde_json::json;

    #[test]
    fn legacy_membership_cache_remains_bounded_without_skipping_validation() {
        let document = json!({});
        let config =
            WorkspaceConfig::from_pnpm_version(&document, &"11.28.12".parse().unwrap()).unwrap();
        let overrides = Overrides::new(&document, &config);
        for patch in 0..128 {
            assert!(overrides.version_satisfies_range("^1", &format!("1.2.{patch}")));
        }
        assert_eq!(overrides.verified_pairs.borrow().len(), 128);
        // A new valid pair may still be verified when the bounded cache is
        // full, but it must not grow the cache or accept a mismatching pin.
        assert!(overrides.version_satisfies_range("^1", "1.2.128"));
        assert!(!overrides.version_satisfies_range("^1", "2.0.0"));
        assert!(overrides.version_satisfies_range("^1", "1.2.0"));
        assert_eq!(overrides.verified_pairs.borrow().len(), 128);
    }

    #[test]
    fn cached_registry_membership_uses_resolver_grammar() {
        let doc = json!({});
        for runner in ["12.21.0", "12.22.0", "12.29.0"] {
            let config =
                WorkspaceConfig::from_pnpm_version(&doc, &runner.parse().unwrap()).unwrap();
            let overrides = Overrides::new(&doc, &config);
            for _ in 0..2 {
                assert!(overrides.version_satisfies_range("^1 trailing", "1.2.0"));
                assert!(!overrides.version_satisfies_range("^1 trailing", "2.0.0"));
            }
        }
    }

    #[test]
    fn unsupported_new_selector_families_are_reported_before_graph_rewrite() {
        for (runner, selector, supported) in [
            ("12.21.0", "leaf@*", true),
            ("12.21.0", "@org/leaf@*", true),
            ("12.21.0", "@org/consumer@*>@org/leaf@*", true),
            ("12.21.0", "leaf:prod", true),
            ("12.22.0", "consumer>leaf:optional", true),
            ("12.22.0", "consumer:prod>leaf:optional", false),
            ("12.22.0", "@org/consumer@^1:peer>leaf", false),
            ("12.16.0", "leaf:prod", false),
            ("12.21.0", "@org/*", false),
            ("12.21.0", "consumer*>leaf", false),
            ("12.21.0", "leaf@", false),
            ("10.34.9", "leaf@", true),
            ("10.34.9", "@org/*", true),
        ] {
            let config = WorkspaceConfig::from_pnpm_version(
                &json!({"overrides":{selector:"1.0.0"}}),
                &runner.parse().unwrap(),
            )
            .unwrap();
            assert_eq!(
                effective_overrides(&config, None).is_ok(),
                supported,
                "{runner}: {selector}"
            );
        }
        let doc = json!({"overrides":{"leaf@^1":"1.0.0","leaf@>=1.1 <2":"1.2.0",
            "other@^1":"2.0.0","other@1.x":"3.0.0"}});
        let parent = json!({"name":"consumer","version":"1.0.0"});
        for (runner, expected, equivalent) in [
            ("12.21.0", "1.0.0", "2.0.0"),
            ("12.22.0", "1.2.0", "2.0.0"),
            ("11.28.12", "1.2.0", "3.0.0"),
            ("11.28.13", "1.2.0", "2.0.0"),
        ] {
            let config =
                WorkspaceConfig::from_pnpm_version(&doc, &runner.parse().unwrap()).unwrap();
            let rules = Overrides::new(&doc, &config);
            assert_eq!(
                rules.select(&parent, "leaf", "1.2.0", None).unwrap(),
                Some(expected),
                "{runner}"
            );
            assert_eq!(
                rules.select(&parent, "other", "1.2.0", None).unwrap(),
                Some(equivalent),
                "{runner}"
            );
        }
    }

    #[test]
    fn strict_subset_order_is_cartesian_and_dependency_role_precedes_ranges() {
        let parent = json!({"name":"consumer","version":"1.2.0"});
        let cases = [
            (
                json!({"consumer@^1>leaf@1.x || 2.x":"broad","consumer@1.2.0>leaf@1.x":"narrow"}),
                "narrow",
            ),
            (
                json!({"consumer@1.2.0>leaf@1.x || 2.x":"first","consumer@^1>leaf@1.x":"second"}),
                "first",
            ),
            (
                json!({"consumer@1.2.0>leaf@1.x":"untyped","consumer@^1>leaf:optional":"typed"}),
                "typed",
            ),
        ];
        for (overrides, expected) in cases {
            let doc = json!({"overrides":overrides});
            let config =
                WorkspaceConfig::from_pnpm_version(&doc, &"12.22.0".parse().unwrap()).unwrap();
            assert_eq!(
                Overrides::new(&doc, &config)
                    .select(&parent, "leaf", ">=1 <3", Some("optionalDependencies"))
                    .unwrap(),
                Some(expected)
            );
        }
    }

    #[test]
    fn explicit_last_tie_break_keeps_nondominated_cartesian_constraints() {
        let doc = json!({"overrides":{
            "consumer@1.2.0>leaf@1.x || 2.x":"first",
            "consumer@^1>leaf@1.x":"second",
            "consumer@^1>leaf@1.x || 2.x":"dominated"
        }});
        let mut config =
            WorkspaceConfig::from_pnpm_version(&doc, &"12.22.0".parse().unwrap()).unwrap();
        let parent = json!({"name":"consumer","version":"1.2.0"});
        config.override_tie_break = OverrideTieBreak::Last;
        assert_eq!(
            Overrides::new(&doc, &config)
                .select(&parent, "leaf", ">=1 <3", None)
                .unwrap(),
            Some("second")
        );
    }

    #[test]
    fn group_overrides_require_the_authored_dependency_role() {
        let config = WorkspaceConfig::from_pnpm_version(
            &json!({"overrides": {"consumer@1.0.0>leaf:optional": "-",
                "consumer@1.0.0>leaf:peer":"2.0.0"}}),
            &"12.25.1".parse().unwrap(),
        )
        .unwrap();
        let raw = effective_overrides(&config, None).unwrap().unwrap();
        let doc = json!({"overrides":raw});
        let rules = Overrides::new(&doc, &config);
        let parent = json!({"name":"consumer", "version":"1.0.0"});
        for (field, expected) in [
            ("optionalDependencies", Some("-")),
            ("peerDependencies", Some("2.0.0")),
            ("dependencies", None),
            ("devDependencies", None),
        ] {
            assert_eq!(
                rules.select(&parent, "leaf", "1.0.0", Some(field)).unwrap(),
                expected
            );
        }
        assert!(rules.select(&parent, "leaf", "1.0.0", None).is_err());
        assert!(!OverrideTarget::all_unconditional(
            &rules.relevant("leaf", "consumer", "1.0.0")
        ));
        assert!(schema::unconditional_overrides(&doc).is_empty());
    }

    #[test]
    fn generic_override_evidence_preserves_unaffected_recorded_roles() {
        let doc = json!({"overrides":{"leaf":"2.0.0","leaf:optional":"3.0.0"}});
        let overrides = schema::unconditional_overrides(&doc);
        assert_eq!(overrides.get(&("devDependencies", "leaf")), Some(&"2.0.0"));
        assert!(!overrides.contains_key(&("optionalDependencies", "leaf")));
        assert!(!overrides.contains_key(&("dependencies", "leaf")));
    }

    #[test]
    fn ambiguous_generic_names_are_left_to_runner_aware_validation() {
        let doc = json!({"overrides":{"leaf":"2.0.0"," leaf ":"3.0.0","other":"1.0.0"}});
        let overrides = schema::unconditional_overrides(&doc);
        for group in schema::DEPENDENCY_GROUPS {
            assert!(!overrides.contains_key(&(group, "leaf")));
            assert_eq!(overrides.get(&(group, "other")), Some(&"1.0.0"));
        }
    }

    #[test]
    fn normalized_override_headers_require_agreeing_replacements() {
        let settings = json!({"overrides":{"leaf":"2.0.0"," leaf ":"3.0.0"}});
        let config =
            WorkspaceConfig::from_pnpm_version(&settings, &"12.21.0".parse().unwrap()).unwrap();
        assert!(matches!(
            effective_overrides(&config, None),
            Err(LockfileError::InvalidDocument(_))
        ));

        let settings = json!({"overrides":{"leaf":"2.0.0"," leaf ":"2.0.0"}});
        let config =
            WorkspaceConfig::from_pnpm_version(&settings, &"12.21.0".parse().unwrap()).unwrap();
        assert_eq!(
            effective_overrides(&config, None).unwrap(),
            Some(json!({"leaf":"2.0.0"}))
        );
    }

    #[test]
    fn extended_override_headers_reject_a_group_without_a_package() {
        for selector in [":optional", "host>:prod"] {
            let settings = json!({"overrides":{(selector):"2.0.0"}});
            let config =
                WorkspaceConfig::from_pnpm_version(&settings, &"12.21.0".parse().unwrap()).unwrap();
            assert!(matches!(
                effective_overrides(&config, None),
                Err(LockfileError::InvalidDocument(_))
            ));
        }
    }

    #[test]
    fn group_specificity_precedes_range_ranking_on_all_extended_runners() {
        for runner in ["12.17.0", "12.21.0", "12.28.0", "12.29.0"] {
            for replacements in [
                json!({"leaf":"2.0.0","leaf:optional ":"3.0.0"}),
                json!({"leaf:optional ":"3.0.0","leaf":"2.0.0"}),
            ] {
                let settings = json!({"overrides":replacements});
                let config =
                    WorkspaceConfig::from_pnpm_version(&settings, &runner.parse().unwrap())
                        .unwrap();
                let doc = json!({"overrides":effective_overrides(&config,None).unwrap().unwrap()});
                assert_eq!(doc["overrides"]["leaf:optional"], "3.0.0");
                let rules = Overrides::new(&doc, &config);
                let parent = json!({"name":"host","version":"1.0.0"});
                assert_eq!(
                    rules
                        .select(&parent, "leaf", "1.0.0", Some("optionalDependencies"))
                        .unwrap(),
                    Some("3.0.0")
                );
                assert_eq!(
                    rules
                        .select(&parent, "leaf", "1.0.0", Some("dependencies"))
                        .unwrap(),
                    Some("2.0.0")
                );
            }
        }
    }

    #[test]
    fn removed_optional_declaration_does_not_resurrect_production_duplicate() {
        let doc = json!({"overrides":{"leaf:optional":"-"}});
        let config = WorkspaceConfig::from_pnpm_version(&doc, &"12.25.1".parse().unwrap()).unwrap();
        let rules = Overrides::new(&doc, &config);
        for (independent, expected) in [
            (None, None),
            (Some("devDependencies"), Some("devDependencies")),
            (Some("peerDependencies"), Some("dependencies")),
        ] {
            let mut manifest =
                json!({"dependencies":{"leaf":"1.0.0"},"optionalDependencies":{"leaf":"1.0.0"}});
            if let Some(group) = independent {
                manifest[group] = json!({"leaf":"1.0.0"});
            }
            let projected = declarations(&manifest, &rules, ".").unwrap();
            assert_eq!(projected.get("leaf").map(|(group, _)| *group), expected);
        }
    }

    #[test]
    fn changed_group_rules_only_name_affected_authored_roles() {
        let config = WorkspaceConfig::default();
        let old = json!({"overrides":{
            "consumer>removed:peer":"-",
            "consumer>unchanged:prod":"1.0.0",
            "other>unrelated:optional":"1.0.0",
            "consumer>ordinary":"1.0.0"
        }});
        let new = json!({"overrides":{
            "consumer>added:optional":"-",
            "consumer>unchanged:prod":"1.0.0",
            "other>unrelated:optional":"2.0.0",
            "consumer>ordinary":"2.0.0"
        }});
        let before = Overrides::new(&old, &config);
        let after = Overrides::new(&new, &config);
        assert_eq!(
            after.changed_group_overrides(&before, "consumer", "1.0.0", None),
            ["added", "removed"]
        );
        assert_eq!(
            after.changed_group_overrides(&before, "other", "1.0.0", None),
            ["unrelated"]
        );
        assert!(
            after
                .changed_group_overrides(&before, "unrelated", "1.0.0", None)
                .is_empty()
        );
        assert!(
            after
                .changed_group_overrides(&after, "consumer", "1.0.0", None)
                .is_empty()
        );
    }

    #[test]
    fn pin_only_selection_respects_parent_precedence_without_guessing_roles() {
        let parent = json!({"name":"consumer","version":"1.0.0"});
        let config = WorkspaceConfig::default();
        for (rules, expected) in [
            (json!({"leaf:prod":"1.0.0"}), None),
            (
                json!({"leaf:prod":"1.0.0","consumer>leaf":"2.0.0"}),
                Some("2.0.0"),
            ),
            (json!({"leaf":"1.0.0","consumer>leaf:prod":"2.0.0"}), None),
        ] {
            let doc = json!({"overrides":rules});
            let rules = Overrides::new(&doc, &config);
            let result = rules.select(&parent, "leaf", "*", None);
            match expected {
                Some(value) => assert_eq!(result.unwrap(), Some(value)),
                None => assert!(result.is_err()),
            }
        }
    }

    #[test]
    fn ranked_override_selection_uses_the_same_runner_as_applicability() {
        let parent = json!({"name":"consumer", "version":"1.2.0"});
        for (runner, wanted) in [
            ("9.15.9", "4.0.0"),
            ("10.34.9", "4.0.0"),
            ("11.28.12", "4.0.0"),
            ("12.21.0", "3.0.0"),
        ] {
            for prefix in ["", "consumer>", "consumer@^1>"] {
                let rules = json!({"overrides": {
                    format!("{prefix}foo@^2"): "3.0.0",
                    format!("{prefix}foo@> =1.0.0"): "4.0.0"
                }});
                let config =
                    WorkspaceConfig::from_pnpm_version(&rules, &runner.parse().unwrap()).unwrap();
                let overrides = Overrides::new(&rules, &config);
                assert_eq!(
                    overrides.select(&parent, "foo", "2.2.0", None).unwrap(),
                    Some(wanted),
                    "runner {runner}, {prefix}"
                );
            }
        }
    }

    #[test]
    fn competing_generic_and_ranged_rules_respect_runner_tie_break() {
        let parent = json!({"name":"consumer","version":"1.0.0"});
        for runner in ["9.15.9", "10.34.9", "11.28.12", "12.21.0"] {
            for ranged_first in [false, true] {
                let rules = if ranged_first {
                    json!({"overrides":{"leaf@^1":"2.0.0","leaf":"3.0.0"}})
                } else {
                    json!({"overrides":{"leaf":"3.0.0","leaf@^1":"2.0.0"}})
                };
                let config =
                    WorkspaceConfig::from_pnpm_version(&rules, &runner.parse().unwrap()).unwrap();
                let overrides = Overrides::new(&rules, &config);
                assert_eq!(
                    overrides.select(&parent, "leaf", "1.2.0", None).unwrap(),
                    Some(if runner.starts_with("12.") == ranged_first {
                        "2.0.0"
                    } else {
                        "3.0.0"
                    }),
                    "{runner}, ranged_first={ranged_first}"
                );
                assert_eq!(
                    overrides.select(&parent, "leaf", "2.0.0", None).unwrap(),
                    Some("3.0.0")
                );
            }
        }
    }

    #[test]
    fn explicit_override_tie_break_is_independent_of_runner_grammar() {
        let parent = json!({"name":"consumer","version":"1.0.0"});
        let rules = json!({"overrides":{"leaf@^1":"2.0.0","leaf@1.x":"3.0.0"}});
        for runner in ["10.34.9", "12.21.0"] {
            for (tie_break, expected) in [
                (OverrideTieBreak::First, "2.0.0"),
                (OverrideTieBreak::Last, "3.0.0"),
            ] {
                let mut config =
                    WorkspaceConfig::from_pnpm_version(&rules, &runner.parse().unwrap()).unwrap();
                config.override_tie_break = tie_break;
                assert_eq!(
                    Overrides::new(&rules, &config)
                        .select(&parent, "leaf", "1.2.0", None)
                        .unwrap(),
                    Some(expected),
                    "{runner}, {tie_break:?}"
                );
            }
        }
    }

    #[test]
    fn frozen_optional_patterns_follow_the_runner_order_boundary() {
        let doc = json!({"ignoredOptionalDependencies":["*","!foo"]});
        for (runner, sorted) in [
            ("10.34.9", false),
            ("11.20.0", false),
            ("11.21.0", true),
            ("11.28.12", true),
            ("12.21.0", false),
        ] {
            let config =
                WorkspaceConfig::from_pnpm_version(&doc, &runner.parse().unwrap()).unwrap();
            let fresh = Overrides::new(&doc, &config);
            let frozen = Overrides::for_frozen_workspace(&doc, &config);
            assert!(!fresh.optional_exclusion().unwrap()("foo"));
            let ignored = frozen.optional_exclusion().unwrap();
            assert_eq!(ignored("foo"), sorted, "{runner}");
            assert!(ignored("bar"));
        }
    }

    #[test]
    fn complete_matching_rule_order_agrees_with_runner() {
        // Independently verified by native pnpm 9.15.9, 10.34.9, 11.28.12,
        // and 12.21.0 local-only installs. The two disjoint selectors can
        // each intersect the declaration and the overlapping third rule.
        let orders = [
            ["1.x", "2.x", "1.x || 2.x"],
            ["1.x", "1.x || 2.x", "2.x"],
            ["2.x", "1.x", "1.x || 2.x"],
            ["2.x", "1.x || 2.x", "1.x"],
            ["1.x || 2.x", "1.x", "2.x"],
            ["1.x || 2.x", "2.x", "1.x"],
        ];
        let legacy = ["2", "2", "2", "2", "1", "1"];
        for runner in ["9.15.9", "10.34.9", "11.28.12", "12.21.0"] {
            for (ranges, expected) in orders.iter().zip(legacy) {
                for prefix in ["", "consumer>", "consumer@^1>"] {
                    let rules = json!({"overrides": ranges.iter().enumerate().map(|(i, range)|
                        (format!("{prefix}leaf@{range}"), json!(i.to_string())))
                        .collect::<serde_json::Map<_,_>>()});
                    let config =
                        WorkspaceConfig::from_pnpm_version(&rules, &runner.parse().unwrap())
                            .unwrap();
                    let overrides = Overrides::new(&rules, &config);
                    let parent = json!({"name":"consumer","version":"1.0.0"});
                    assert_eq!(
                        overrides
                            .select(&parent, "leaf", ">=1.0.0 <3.0.0", None)
                            .unwrap(),
                        Some(if runner.starts_with("12.") {
                            "0"
                        } else {
                            expected
                        }),
                        "{runner}, {ranges:?}, {prefix}"
                    );
                }
            }
        }
    }

    #[test]
    fn applicable_rules_preserve_order_and_tie_break_only_for_competing_rules() {
        let contexts = [
            json!({}),
            json!({"leaf":"1.0.0"}),
            json!({"leaf":"1.0.0","leaf@^1":"2.0.0"}),
        ];
        for (index, rules) in contexts.iter().enumerate() {
            let rules = json!({"overrides":rules});
            for first in [OverrideTieBreak::First, OverrideTieBreak::Last] {
                for second in [OverrideTieBreak::First, OverrideTieBreak::Last] {
                    let a = WorkspaceConfig {
                        override_tie_break: first,
                        ..Default::default()
                    };
                    let b = WorkspaceConfig {
                        override_tie_break: second,
                        ..Default::default()
                    };
                    let old = Overrides::new(&rules, &a);
                    let new = Overrides::new(&rules, &b);
                    assert_eq!(
                        old.same_applicable_rules(&new, "leaf", "consumer", "1.0.0"),
                        index < 2 || first == second
                    );
                }
            }
        }
    }

    #[test]
    fn unconditional_parent_override_shadows_generic_rules_across_runners() {
        // Native pnpm 10.34.9 and 12.21.0 omit leaf from the consumer
        // importer in both rule orders.
        let old_doc = json!({"overrides":{"leaf":"2.0.0","consumer>leaf":"-"}});
        let new_doc = json!({"overrides":{"consumer>leaf":"-","leaf":"3.0.0"}});
        let legacy =
            WorkspaceConfig::from_pnpm_version(&old_doc, &"10.34.9".parse().unwrap()).unwrap();
        let native =
            WorkspaceConfig::from_pnpm_version(&new_doc, &"12.21.0".parse().unwrap()).unwrap();
        let old = Overrides::new(&old_doc, &legacy);
        let new = Overrides::new(&new_doc, &native);
        let parent = json!({"name":"consumer","version":"1.0.0"});
        for rules in [&old, &new] {
            assert_eq!(
                rules.select(&parent, "leaf", "1.0.0", None).unwrap(),
                Some("-")
            );
            assert_eq!(rules.relevant("leaf", "consumer", "1.0.0").len(), 1);
        }
        // Ordinary declarations still choose the same removal override, but
        // metadata-only optional peers have a different effective role.
        assert!(!old.same_applicable_rules(&new, "leaf", "consumer", "1.0.0"));
        assert!(!old.same_parent_rules(&new, "consumer", "1.0.0"));
        assert_eq!(
            new.unrecorded_runner_overrides(&old, "consumer", "1.0.0", &json!({})),
            vec!["leaf"]
        );
        assert!(!old.same_applicable_rules(&new, "leaf", "other", "1.0.0"));

        let ranged_doc = json!({"overrides":{"leaf":"2.0.0","consumer>leaf@^1":"-"}});
        let ranged = Overrides::new(&ranged_doc, &legacy);
        assert_eq!(ranged.relevant("leaf", "consumer", "1.0.0").len(), 2);
        assert_eq!(
            ranged.select(&parent, "leaf", "2.0.0", None).unwrap(),
            Some("2.0.0")
        );
    }

    #[test]
    fn parent_context_includes_every_applicable_target_in_either_source() {
        let config = WorkspaceConfig::default();
        let source =
            json!({"overrides":{"one":"1.0.0","consumer>two":"2.0.0","other>three":"3.0.0"}});
        let source = Overrides::new(&source, &config);
        for (document, same) in [
            (
                json!({"overrides":{"one":"1.0.0","consumer>two":"2.0.0","other>three":"4.0.0"}}),
                true,
            ),
            (
                json!({"overrides":{"one":"1.0.0","consumer>two":"2.0.0","other>four":"4.0.0"}}),
                true,
            ),
            (
                json!({"overrides":{"one":"1.0.0","consumer>two":"2.0.0","consumer>three":"3.0.0"}}),
                false,
            ),
            (
                json!({"overrides":{"one":"1.0.0","other>three":"3.0.0"}}),
                false,
            ),
            (
                json!({"overrides":{"one":"1.0.0","consumer>two":"4.0.0"}}),
                false,
            ),
            (
                json!({"overrides":{"one":"2.0.0","consumer>two":"2.0.0"}}),
                false,
            ),
        ] {
            let target = Overrides::new(&document, &config);
            assert_eq!(
                source.same_parent_rules(&target, "consumer", "1.0.0"),
                same,
                "{document}"
            );
            assert_eq!(
                target.same_parent_rules(&source, "consumer", "1.0.0"),
                same,
                "{document}"
            );
        }
    }

    #[test]
    fn role_policy_is_part_of_the_applicable_rule_context() {
        let huge = "1.0.900719925474100";
        for (value, runners, equivalent) in [
            (huge, ["11.28.12", "12.21.0"], false),
            ("1.2.0", ["11.28.12", "12.21.0"], true),
            ("npm:replacement@0.5.0", ["12.15.0", "12.18.0"], false),
            ("npm:replacement@0.5.0", ["11.28.6", "11.28.12"], false),
            ("npm:replacement@0.5.0", ["12.18.0", "12.21.0"], true),
            ("-", ["12.15.0", "12.18.0"], true),
        ] {
            let doc = json!({"overrides":{"consumer>leaf":value}});
            let configs = runners
                .map(|v| WorkspaceConfig::from_pnpm_version(&doc, &v.parse().unwrap()).unwrap());
            let [a, b] = configs.each_ref().map(|c| Overrides::new(&doc, c));
            for (before, after) in [(&a, &b), (&b, &a)] {
                assert_eq!(
                    after.same_parent_rules(before, "consumer", "1.0.0"),
                    equivalent
                );
                assert_eq!(
                    after.unrecorded_runner_overrides(before, "consumer", "1.0.0", &json!({})),
                    if equivalent { Vec::new() } else { vec!["leaf"] }
                );
                assert!(after.same_parent_rules(before, "unrelated", "1.0.0"));
            }
        }
    }

    #[test]
    fn missing_edges_transfer_only_when_applicable_rule_context_is_unchanged() {
        // Orthogonal inputs cover entering and leaving parent matches, target
        // grammar changes, changes to the replacement, and order/tie changes.
        let choices = [
            (json!({}), json!({}), false),
            (
                json!({"consumer@> =1.0.0>leaf":"2.0.0"}),
                json!({"consumer@> =1.0.0>leaf":"2.0.0"}),
                true,
            ),
            (
                json!({"consumer>leaf@> =1.0.0":"2.0.0"}),
                json!({"consumer>leaf@> =1.0.0":"2.0.0"}),
                true,
            ),
            (
                json!({"consumer>leaf@1.2.0":"2.0.0"}),
                json!({"consumer>leaf@1.2.0":"2.0.0"}),
                true,
            ),
            (json!({"consumer>leaf":"2.0.0"}), json!({}), true),
            (
                json!({"consumer>leaf":"2.0.0"}),
                json!({"consumer>leaf":"3.0.0"}),
                true,
            ),
            (
                json!({"leaf":"2.0.0","consumer>leaf":"3.0.0"}),
                json!({"leaf":"2.0.0","consumer>leaf":"3.0.0"}),
                false,
            ),
            (
                json!({"other>leaf":"2.0.0"}),
                json!({"other>leaf":"3.0.0"}),
                false,
            ),
        ];
        let config = |runner: &str| {
            WorkspaceConfig::from_pnpm_version(&json!({}), &runner.parse().unwrap()).unwrap()
        };
        let legacy = config("10.34.9");
        let native = config("12.21.0");
        for (left, right, changed) in choices {
            let [left, right] = [left, right].map(|rules| json!({"overrides":rules}));
            for (source, target) in [(&legacy, &native), (&native, &legacy)] {
                let before = Overrides::new(&left, source);
                let after = Overrides::new(&right, target);
                assert_eq!(
                    after.same_applicable_rules(&before, "leaf", "consumer", "1.2.0"),
                    !changed,
                    "{left} -> {right}"
                );
                assert_eq!(
                    after.same_parent_rules(&before, "consumer", "1.2.0"),
                    !changed,
                    "{left} -> {right}"
                );
                for group in [None, Some("dependencies"), Some("optionalDependencies")] {
                    let body = group.map_or_else(|| json!({}), |g| json!({g:{"leaf":"1.0.0"}}));
                    let expected = if changed && group.is_none() {
                        vec!["leaf"]
                    } else {
                        vec![]
                    };
                    assert_eq!(
                        after.unrecorded_runner_overrides(&before, "consumer", "1.2.0", &body),
                        expected,
                        "{left} -> {right}: {group:?}"
                    );
                }
            }
        }
    }
}
