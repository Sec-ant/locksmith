//! Preserve a retained direct dependency's complete baseline tree when every
//! caller reaches the disputed ordinary records through that dependency.
mod readers;

use std::collections::{HashMap, HashSet};

use crate::{
    Conflict, DocumentKind, Lockfile, Value, WorkspaceConfig,
    model::{graph, pin, schema},
    resolve::{
        WorkspaceProjects, immutable_subtree, platform,
        required_peers::{Adopter, PeerChecks},
    },
};

pub(crate) fn restore(
    [base, installed]: [&Lockfile; 2],
    assembled: &Lockfile,
    conflicts: &[Conflict],
    retained: &Value,
    config: &WorkspaceConfig,
    projects: &WorkspaceProjects<'_>,
) -> Option<Lockfile> {
    let [baseline, native, output] =
        [base, installed, assembled].map(|l| l.project().expect("project graph"));
    let mut targets = HashSet::new();
    let mut keys = Vec::with_capacity(conflicts.len());
    for conflict in conflicts {
        let key = conflict.path[1].as_str();
        let original = &baseline["snapshots"][key];
        if conflict.ours.as_ref() != Some(original)
            || conflict
                .theirs
                .as_ref()
                .is_none_or(|chosen| !graph::same_snapshot(chosen, &output["snapshots"][key]))
            || !base.same_project_peers(installed, key)
            || !base.same_project_peers(assembled, key)
            || !ordinary_drift(
                [baseline, native],
                &output["snapshots"][key],
                key,
                &mut targets,
            )
        {
            return None;
        }
        keys.push(key);
    }
    let b_owners = owners(base);
    let possible = ancestors(&b_owners, keys.first()?);
    let mut anchors = HashMap::<String, HashSet<&str>>::new();
    let [base_snapshots, installed_snapshots, result_snapshots] =
        [baseline, native, output].map(|doc| graph::section(doc, "snapshots"));
    for (id, record) in retained.as_object().expect("retained importers") {
        for group in schema::DEPENDENCY_GROUPS {
            for (alias, entry) in graph::section(record, group).into_iter().flatten() {
                if [baseline, native, output]
                    .iter()
                    .any(|doc| doc["importers"][id][group].get(alias) != Some(entry))
                {
                    continue;
                }
                let raw = pin::ImporterReference::from_record(entry)
                    .expect("validated importer pin")
                    .as_str();
                let anchor = graph::snapshot_key(alias, raw, base_snapshots);
                if possible.contains(anchor.as_str())
                    && !keys.contains(&anchor.as_str())
                    && graph::snapshot_key(alias, raw, installed_snapshots) == anchor
                    && graph::snapshot_key(alias, raw, result_snapshots) == anchor
                    && [native, output].iter().all(|doc| {
                        graph::same_snapshot(
                            &baseline["snapshots"][&anchor],
                            &doc["snapshots"][&anchor],
                        ) && graph::same_package(
                            &baseline["packages"][pin::package_key(&anchor)],
                            &doc["packages"][pin::package_key(&anchor)],
                        )
                    })
                    && base.same_project_peers(installed, &anchor)
                {
                    anchors.entry(anchor).or_default().insert(id.as_str());
                }
            }
        }
    }
    if anchors.is_empty() {
        return None;
    }
    let c_owners = owners(installed);
    let mut checks = PeerChecks::new(native, baseline, config, projects);
    anchors.retain(|anchor, importers| {
        only_below(&b_owners, &keys, anchor)
            && recorded_owners(&b_owners, anchor, importers)
            && recorded_owners(&c_owners, anchor, importers)
            && only_below(&c_owners, &keys, anchor)
            && platform::accepts((native, anchor), (baseline, anchor))
            && checks.preserves(anchor, anchor, Adopter::Candidate)
    });
    if anchors.is_empty() {
        return None;
    }
    let mut trial = assembled.clone();
    let output = trial
        .document_mut(DocumentKind::Project)
        .expect("assembled project");
    for key in &keys {
        output["snapshots"][*key] = baseline["snapshots"][*key].clone();
    }
    let final_owners = owners(&trial);
    if !readers::still_shared(base, &trial, &b_owners, &final_owners, &targets) {
        return None;
    }
    let mut verified = HashSet::new();
    anchors
        .iter()
        .any(|(anchor, importers)| {
            recorded_owners(&final_owners, anchor, importers)
                && only_below(&final_owners, &keys, anchor)
                && immutable_subtree(base, &trial, anchor, &mut verified)
        })
        .then_some(trial)
}

fn owners(lock: &Lockfile) -> graph::ReverseOwners<'_> {
    graph::ReverseOwners::with_selections(
        lock.project().expect("project graph"),
        lock.peer_selections(DocumentKind::Project),
    )
}

fn ancestors<'a>(owners: &graph::ReverseOwners<'a>, key: &'a str) -> HashSet<&'a str> {
    let mut seen = HashSet::new();
    let mut pending = vec![key];
    while let Some(key) = pending.pop() {
        if seen.insert(key) {
            pending.extend(owners.parents_of(key));
        }
    }
    seen
}

fn recorded_owners<'a>(
    owners: &graph::ReverseOwners<'a>,
    anchor: &'a str,
    declared: &HashSet<&str>,
) -> bool {
    ancestors(owners, anchor)
        .into_iter()
        .all(|parent| owners.importers_of(parent).all(|id| declared.contains(id)))
}

fn only_below<'a>(owners: &graph::ReverseOwners<'a>, keys: &[&'a str], anchor: &str) -> bool {
    if keys
        .iter()
        .any(|key| owners.parents_of(key).next().is_none())
    {
        return false;
    }
    let mut reached = false;
    let mut seen = HashSet::new();
    let mut pending = keys.to_vec();
    while let Some(key) = pending.pop() {
        if key == anchor {
            reached = true;
        } else if seen.insert(key) {
            if owners.importers_of(key).next().is_some() {
                return false;
            }
            pending.extend(owners.parents_of(key));
        }
    }
    reached
}

fn ordinary_drift(
    [base, installed]: [&Value; 2],
    chosen: &Value,
    key: &str,
    targets: &mut HashSet<String>,
) -> bool {
    let package = pin::package_key(key);
    let meta = &base["packages"][package];
    let old = &base["snapshots"][key];
    let new = &installed["snapshots"][key];
    if !meta["resolution"]["integrity"].is_string()
        || !graph::same_package(meta, &installed["packages"][package])
        || [new, chosen]
            .iter()
            .any(|body| graph::dep_edges(old).count() != graph::dep_edges(body).count())
        || old
            .as_object()
            .expect("snapshot")
            .keys()
            .chain(new.as_object().expect("snapshot").keys())
            .any(|field| {
                !matches!(
                    field.as_str(),
                    "dependencies"
                        | "optionalDependencies"
                        | "transitivePeerDependencies"
                        | "optional"
                ) && old.get(field) != new.get(field)
            })
    {
        return false;
    }
    let mut changed = false;
    let valid = graph::dep_edges(old).all(|(group, name, old)| {
        let (Some(a), Some(b)) = (old.as_str(), new[group][name].as_str()) else {
            return false;
        };
        let selected = chosen[group][name].as_str();
        if selected != Some(a) && selected != Some(b) {
            return false;
        }
        if a == b {
            return true;
        }
        let restoring = selected != Some(a);
        if graph::declares_peer(base, meta, name) {
            return false;
        }
        let [a, b] = [(base, a), (installed, b)]
            .map(|(doc, raw)| graph::snapshot_key(name, raw, graph::section(doc, "snapshots")));
        let [pa, pb] = [a.as_str(), b.as_str()].map(pin::package_key);
        let (Some((na, va)), Some((nb, vb))) = (pin::package_parts(pa), pin::package_parts(pb))
        else {
            return false;
        };
        let ordinary = na == nb
            && !graph::declares_peer(base, meta, na)
            && va != vb
            && va.parse::<node_semver::Version>().is_ok()
            && vb.parse::<node_semver::Version>().is_ok()
            && a[pa.len()..] == b[pb.len()..];
        if ordinary && restoring {
            changed = true;
            targets.insert(a);
        }
        ordinary
    });
    valid && changed
}
