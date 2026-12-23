//! Recover an installed assignment with dangling edges using its input graphs.
use crate::{
    DocumentKind, Lockfile, LockfileError, ValidationIssue, Value, WorkspaceConfig,
    lockfile::CheckedProjectLockfile,
    model::{config::ResolutionCompatibility, graph, manifest::Overrides, patch, pin, schema},
    peer,
    resolve::published::HookWitness,
};
use std::{
    cell::OnceCell,
    collections::{BTreeSet, HashSet},
};

fn missing_snapshot_edge(issue: &ValidationIssue) -> Option<(&str, &str)> {
    let [section, parent, name] = issue.path.as_slice() else {
        return None;
    };
    (issue.document == DocumentKind::Project
        && section == "snapshots"
        && issue.message.starts_with("missing snapshot "))
    .then_some((parent, name))
}

/// Drop a broken installed-only branch only when all callers of its records
/// can also be discarded. A baseline record or a live importer keeps the whole
/// chain relevant, including references through an explicit v13 below binding.
pub(super) fn discard_dangling_orphans(
    baseline: &CheckedProjectLockfile<'_, '_>,
    candidate: &Lockfile,
    assembled: Option<&Lockfile>,
    issues: &[ValidationIssue],
) -> Option<Lockfile> {
    let base = baseline.project().document();
    let native = candidate.project()?;
    let mut pending = issues
        .iter()
        .map(|issue| missing_snapshot_edge(issue).map(|(parent, _)| parent))
        .collect::<Option<Vec<_>>>()?;
    let sources = [Some(base), assembled.and_then(Lockfile::project)];
    let owners = graph::ReverseOwners::including_orphans(
        native,
        candidate.peer_selections(DocumentKind::Project),
    );
    let mut discarded = HashSet::new();
    while let Some(key) = pending.pop() {
        if !discarded.insert(key) {
            continue;
        }
        let package = pin::package_key(key);
        if owners.importers_of(key).next().is_some()
            || sources.iter().flatten().any(|source| {
                source["snapshots"].get(key).is_some()
                    || source["packages"]
                        .get(package)
                        .is_some_and(|old| !graph::same_package(old, &native["packages"][package]))
            })
        {
            return None;
        }
        pending.extend(owners.parents_of(key));
    }
    let mut output = candidate.clone();
    output
        .document_mut(DocumentKind::Project)
        .expect("installed project")["snapshots"]
        .as_object_mut()
        .expect("a missing snapshot edge has an existing parent record")
        .retain(|key, _| !discarded.contains(key.as_str()));
    Some(output)
}

pub(super) fn complete(
    baseline: &CheckedProjectLockfile<'_, '_>,
    candidate: &Lockfile,
    assembled: &Lockfile,
    after: &WorkspaceConfig,
    hook: Option<&HookWitness<'_>>,
    mut issues: Vec<ValidationIssue>,
    completion: super::Completion,
) -> Result<Lockfile, LockfileError> {
    let before = baseline
        .project()
        .configuration()
        .expect("baseline configuration");
    let base = baseline.project().document();
    let native = candidate.project().expect("installed project");
    assembled.checked_project_with_config(Some(after))?;
    let sources = Sources {
        baseline: baseline.lockfile(),
        candidate,
        assembled,
        base,
        selected: assembled.project().expect("assembled project"),
        native,
        policy: ResolutionCompatibility::for_documents(before, after, base, native),
        rules: [Overrides::new(base, before), Overrides::new(native, after)],
        owners: OnceCell::new(),
        inherit_root: after.resolution.workspace_root_peers,
    };
    let mut output = candidate.clone();
    let mut copied = Vec::new();
    loop {
        let project = output.project().expect("installed project");
        let mut copies = BTreeSet::new();
        let mut edits = Vec::new();
        for issue in &issues {
            let Some(repair) = sources.repair(&output, issue) else {
                return Err(LockfileError::InvalidGraph(issues));
            };
            match repair {
                Repair::Copy(target) => {
                    copies.insert(target);
                }
                Repair::Restore(parent, group, name, reference) => {
                    if completion == super::Completion::ExactSnapshots {
                        return Err(LockfileError::InvalidGraph(issues));
                    }
                    edits.push((parent, group, name, reference));
                }
            }
        }
        if !copies.is_empty() {
            let competing = graph::competing_named_targets(project, |_| true);
            if copies.iter().any(|key| competing.contains(*key)) {
                return Err(LockfileError::InvalidGraph(issues));
            }
        }
        // Every edit resolves an absent edge. Every copy adds an exact physical
        // record. Its previously hidden descendants must pass the same proof.
        let doc = output
            .document_mut(DocumentKind::Project)
            .expect("installed project");
        for (parent, group, name, reference) in &edits {
            doc["snapshots"][parent][group][name] = (*reference).clone();
        }
        for key in &copies {
            doc["snapshots"][key] = base["snapshots"][key].clone();
        }
        output.adopt_project_peers(baseline.lockfile(), copies.iter().copied());
        if completion == super::Completion::ExactSnapshots {
            copied.extend(copies.iter().map(|key| key.to_string()));
        }
        if let Some(hook) = hook {
            let doc = output.project().expect("installed project");
            for key in edits
                .iter()
                .map(|(key, ..)| *key)
                .chain(copies.iter().map(|key| key.as_str()))
            {
                let wire = output.project_peer_selection(key);
                if !hook.has_peer_identity(key, &doc["snapshots"][key], wire)
                    || !hook.admits(doc, key)?
                {
                    return Err(LockfileError::InvalidGraph(issues));
                }
            }
        }
        // Only the project was edited. The installed solver checks the complete
        // lockfile again before it can accept the recovered graph.
        let project = output.project().expect("installed project");
        match graph::RawGraph::new(project, DocumentKind::Project).check(Some(after)) {
            Ok(_) => {
                // A checked source for the missing record also has to witness
                // the installed children its restored references now resolve to.
                for source in [assembled, &output] {
                    let mut verified = HashSet::new();
                    if copied.iter().any(|key| {
                        !crate::resolve::immutable_subtree(
                            baseline.lockfile(),
                            source,
                            key,
                            &mut verified,
                        )
                    }) {
                        return Err(LockfileError::InvalidGraph(issues));
                    }
                }
                return Ok(output);
            }
            Err(next) => issues = next,
        }
    }
}

struct Sources<'a> {
    baseline: &'a Lockfile,
    candidate: &'a Lockfile,
    assembled: &'a Lockfile,
    base: &'a Value,
    selected: &'a Value,
    native: &'a Value,
    policy: ResolutionCompatibility<'a>,
    rules: [Overrides<'a>; 2],
    owners: OnceCell<[graph::ReverseOwners<'a>; 2]>,
    inherit_root: bool,
}

enum Repair<'a> {
    Copy(&'a String),
    Restore(&'a str, &'static str, &'a str, &'a Value),
}

impl<'a> Sources<'a> {
    fn same_release(&self, key: &str) -> bool {
        let release = pin::package_key(key);
        let package = &self.base["packages"][release];
        package["resolution"]["integrity"].is_string()
            && self.native["packages"].get(release) == Some(package)
            && self.selected["packages"].get(release) == Some(package)
            && self.policy.unchanged(release)
            && pin::manifest_identity(release, package).is_some_and(|(name, version)| {
                self.rules[0].same_parent_rules(&self.rules[1], name, version)
            })
    }

    fn repair<'i>(&'i self, output: &Lockfile, issue: &'i ValidationIssue) -> Option<Repair<'i>> {
        let (parent, name) = missing_snapshot_edge(issue)?;
        if !self.same_release(parent)
            || !self.baseline.same_project_peers(self.assembled, parent)
            || !self.baseline.same_project_peers(output, parent)
        {
            return None;
        }
        let current = output.project()?;
        let body = current["snapshots"].get(parent)?;
        let (group, raw) = graph::dependency(body, name)?;
        let from = &self.base["snapshots"][parent];
        let selected = &self.selected["snapshots"][parent];
        let witnessed = from[group].get(name)?;
        let reference = witnessed.as_str()?;
        let target =
            |doc: &Value, raw| graph::snapshot_key(name, raw, graph::section(doc, "snapshots"));
        let requested = target(current, raw);
        let expected = target(self.base, reference);
        let (key, record) = graph::section(self.base, "snapshots")?.get_key_value(&expected)?;
        if current["snapshots"].get(&requested).is_some()
            || expected != target(self.selected, reference)
            || self.selected["snapshots"].get(key) != Some(record)
            || !self.baseline.same_project_peers(self.assembled, key)
            || !self.same_release(key)
        {
            return None;
        }
        if raw == reference {
            return (selected[group].get(name) == Some(witnessed)).then_some(Repair::Copy(key));
        }
        // A different pin is justified only by the complete original ordinary
        // parent, with the same peer scope and a concrete target already present.
        let pkg = &self.base["packages"][pin::package_key(parent)];
        let mut restored = body.clone();
        restored[group][name] = witnessed.clone();
        if restored != *from
            || restored != *selected
            || graph::declares_peer(current, pkg, name)
            || [self.base, self.selected]
                .iter()
                .any(|doc| doc["snapshots"].get(target(doc, raw)).is_some())
            || target(current, reference) != expected
            || self.native["snapshots"].get(key) != Some(record)
            || !output.same_project_peers(self.baseline, key)
            || pin::package_key(&requested) != pin::package_key(key)
            || patch::checked_hash_in_key(&requested).ok()?
                != patch::checked_hash_in_key(key).ok()?
            || !self.same_scope(parent, &requested, key)
        {
            return None;
        }
        Some(Repair::Restore(parent, group, name, witnessed))
    }

    fn same_scope(&self, parent: &str, requested: &str, selected: &str) -> bool {
        let [Some(broken), Some(known)] = [requested, selected].map(peer::explicit_bindings) else {
            return false;
        };
        if broken.keys().ne(known.keys()) {
            return false;
        }
        let docs = [self.base, self.native];
        let selections =
            [self.baseline, self.candidate].map(|lock| lock.peer_selections(DocumentKind::Project));
        let owners = self.owners.get_or_init(|| {
            [0, 1].map(|i| graph::ReverseOwners::with_selections(docs[i], selections[i]))
        });
        broken
            .iter()
            .filter(|(name, raw)| known[*name] != **raw)
            .all(|(name, _)| {
                let [old, new] = [0, 1].map(|i| {
                    suppliers(
                        docs[i],
                        selections[i],
                        &owners[i],
                        parent,
                        name,
                        self.inherit_root,
                    )
                });
                new.is_subset(&old)
            })
    }
}

/// A former ancestor may have disappeared. Each remaining nearest supplier
/// must have supplied the same concrete peer on a baseline path to this parent.
fn suppliers<'a>(
    doc: &'a Value,
    selections: Option<&'a graph::PeerSelections>,
    owners: &graph::ReverseOwners<'a>,
    parent: &'a str,
    name: &str,
    inherit_root: bool,
) -> HashSet<(&'static str, &'a str, &'static str, String)> {
    let mut seen = HashSet::new();
    let mut supplied = HashSet::new();
    let mut pending = vec![parent];
    let snapshots = graph::section(doc, "snapshots");
    while let Some(key) = pending.pop() {
        if !seen.insert(key) {
            continue;
        }
        let below = || Some(("below", selections?.get(key)?.get(name)?.below()?));
        if let Some((group, raw)) = graph::dependency(&doc["snapshots"][key], name).or_else(below) {
            supplied.insert((
                "snapshots",
                key,
                group,
                graph::snapshot_key(name, raw, snapshots),
            ));
            continue;
        }
        if pin::package_parts(pin::package_key(key)).is_some_and(|(pkg, _)| pkg == name) {
            supplied.insert(("snapshots", key, "", key.to_owned()));
            continue;
        }
        for id in owners.importers_of(key) {
            let importer = |source: &'a str| {
                schema::DEPENDENCY_GROUPS.into_iter().find_map(|group| {
                    let raw = doc["importers"][source][group][name]["version"].as_str()?;
                    let target = if raw.starts_with("link:") {
                        peer::root_provider(source, raw)
                    } else {
                        graph::snapshot_key(name, raw, snapshots)
                    };
                    Some((source, group, target))
                })
            };
            match importer(id).or_else(|| inherit_root.then(|| importer(".")).flatten()) {
                Some((source, group, target)) => {
                    supplied.insert(("importers", source, group, target));
                }
                None => {
                    supplied.insert(("importers", id, "", String::new()));
                }
            }
        }
        pending.extend(owners.parents_of(key));
    }
    supplied
}
