//! A re-keyed reader can lose a child shared with a separately upgraded root.
//! Once ordinary retention is complete, use the installed reader roots only
//! when their full component restores both the common and distinct source paths.
use super::reader_children::{self, Pair, Suppliers, named_publications, requires_upgrade};
use crate::{
    DocumentKind, Lockfile, PeerVersionMatching, Value, WorkspaceConfig,
    model::{graph, pin, schema},
    peer,
    resolve::{
        immutable_subtree,
        locked_subtree::{
            importers::{ImporterReference, ImporterSlots, restore_importer_closures},
            paths::matches_paths,
            resolved,
        },
        platform,
        published::verified_peer_binding,
    },
};
use std::collections::HashSet;

pub(crate) fn restore<'a>(
    locks: [&Lockfile; 3],
    edited_importers: impl Iterator<Item = &'a str>,
    configs: [Option<&WorkspaceConfig>; 2],
) -> Result<Option<Lockfile>, crate::LockfileError> {
    let docs @ [base, native, output] =
        locks.map(|lock| lock.project().expect("converged project"));
    let mut edited = edited_importers
        .filter(|id| has_generated_root(docs, id))
        .peekable();
    if std::ptr::eq(native, output) || edited.peek().is_none() {
        return Ok(None);
    }
    let inferred;
    let config = match configs[1] {
        Some(config) => config,
        None => {
            inferred = WorkspaceConfig::from_lock_settings(
                native,
                locks[1].recorded_pnpm_version().as_ref(),
            )?;
            &inferred
        }
    };
    if configs[0].is_some_and(|before| before != config) {
        return Ok(None);
    }
    let mut sources = Sources {
        locks,
        docs: [base, native, output],
        native: peer::Merger::from_locks(
            DocumentKind::Project,
            [Some(locks[0]), Some(locks[1]), None],
        ),
        selected: peer::Merger::from_locks(
            DocumentKind::Project,
            [Some(locks[2]), Some(locks[1]), None],
        ),
        mode: PeerVersionMatching::for_pnpm(config.pnpm_version.as_ref()),
        inherit: config.resolution.workspace_root_peers,
    };
    let mut plan = Plan::default();
    for id in edited {
        for group in schema::DEPENDENCY_GROUPS {
            for (alias, entry) in graph::section(&native["importers"][id], group)
                .into_iter()
                .flatten()
            {
                if base["importers"][id][group][alias]["specifier"] == entry["specifier"]
                    || output["importers"][id][group][alias] != *entry
                {
                    continue;
                }
                let Some([old, installed, _]) = sources.keys(id, group, alias) else {
                    continue;
                };
                let root = [old, installed];
                if pin::package_key(old) != pin::package_key(installed)
                    && named_publications([base, native], alias, root)
                    && entry["specifier"]
                        .as_str()
                        .is_some_and(|range| requires_upgrade(config, alias, range, root))
                    && immutable_subtree(locks[1], locks[2], installed, &mut HashSet::new())
                {
                    sources.check_children(id, alias, root, &mut plan);
                }
            }
        }
    }
    let Some(staged) = restore_importer_closures(
        &plan.roots,
        ImporterReference::FromSource,
        locks[1],
        locks[1],
        locks[2],
        config,
    ) else {
        return Ok(None);
    };
    Ok((matches_paths(locks[1], &staged, &plan.component)
        && matches_paths(&staged, locks[1], &plan.component))
    .then_some(staged))
}

fn has_generated_root([base, native, output]: [&Value; 3], id: &str) -> bool {
    graph::references(
        &output["importers"][id],
        DocumentKind::Project,
        "importers",
        id,
        true,
        &mut Vec::new(),
    )
    .into_iter()
    .any(|(_, name, raw)| {
        resolved(output, name, raw, &mut String::new()).is_some_and(|k| {
            base["snapshots"].get(k).is_none() && native["snapshots"].get(k).is_none()
        })
    })
}

#[derive(Default)]
struct Plan<'d> {
    roots: ImporterSlots,
    component: HashSet<&'d str>,
}

struct Sources<'d> {
    locks: [&'d Lockfile; 3],
    docs: [&'d Value; 3],
    native: peer::Merger<'d>,
    selected: peer::Merger<'d>,
    mode: PeerVersionMatching,
    inherit: bool,
}

impl<'d> Sources<'d> {
    fn keys(&self, id: &str, group: &str, name: &str) -> Option<[&'d str; 3]> {
        let mut scratch = String::new();
        let [Some(a), Some(b), Some(c)] = self.docs.map(|doc| {
            let raw = doc["importers"][id][group][name]["version"].as_str()?;
            resolved(doc, name, raw, &mut scratch)
        }) else {
            return None;
        };
        Some([a, b, c])
    }

    fn check_children(&mut self, id: &str, alias: &str, root: Pair<'d>, plan: &mut Plan<'d>) {
        let [base, native, _] = self.docs;
        let docs = [base, native];
        for (group, child, old) in graph::dep_edges(&base["snapshots"][root[0]]) {
            let (Some(a), Some(b)) = (
                old.as_str(),
                native["snapshots"][root[1]][group][child].as_str(),
            ) else {
                continue;
            };
            if [0, 1].into_iter().any(|i| {
                graph::declares_peer(
                    docs[i],
                    &docs[i]["packages"][pin::package_key(root[i])],
                    child,
                )
            }) {
                continue;
            }
            let Some([from, to]) =
                reader_children::targets(docs, child, [a, b], &mut String::new())
            else {
                continue;
            };
            if pin::package_key(from) == pin::package_key(to)
                || !named_publications(docs, child, [from, to])
                || !platform::accepts((base, from), (native, to))
            {
                continue;
            }
            let mut prior = Suppliers::default();
            prior.roots.insert(root);
            prior.children.entry(from).or_default().insert(to);
            let selected = Suppliers {
                children: prior.children.clone(),
                ..Suppliers::default()
            };
            if self.split(id, alias, root, &prior, &selected) {
                self.readers([alias, child], &prior, &selected, plan);
                plan.component.extend([from, to]);
            }
        }
    }

    fn split(
        &mut self,
        id: &str,
        alias: &str,
        root: Pair<'d>,
        prior: &Suppliers<'d>,
        selected: &Suppliers<'d>,
    ) -> bool {
        let [base, native, output] = self.docs;
        for (group, name, _) in graph::references(
            &output["importers"][id],
            DocumentKind::Project,
            "importers",
            id,
            true,
            &mut Vec::new(),
        ) {
            let Some([a, b, c]) = self.keys(id, group, name) else {
                continue;
            };
            if a == b || base["snapshots"].get(c).is_some() || native["snapshots"].get(c).is_some()
            {
                continue;
            }
            let mut native_parents = HashSet::new();
            let [left, right, result] = self.locks;
            if !prior.matches(
                &mut self.native,
                [base, native],
                [a, b],
                self.mode,
                |_| {},
                |parents, _| {
                    if bound_to([left, right], parents, alias, root) {
                        native_parents.insert(parents[1]);
                    }
                },
            ) || native_parents.is_empty()
            {
                continue;
            }
            let mut broken = false;
            if selected.matches(
                &mut self.selected,
                [output, native],
                [c, b],
                self.mode,
                |_| {},
                |parents, _| {
                    broken |= native_parents.contains(parents[1])
                        && bound_to([result, right], parents, alias, [root[1], root[1]]);
                },
            ) && broken
            {
                return true;
            }
        }
        false
    }

    fn readers(
        &mut self,
        names: [&str; 2],
        prior: &Suppliers<'d>,
        selected: &Suppliers<'d>,
        plan: &mut Plan<'d>,
    ) {
        let [base, native, output] = self.docs;
        for (id, record) in graph::section(output, "importers").into_iter().flatten() {
            let scope = [native, output]
                .map(|doc| peer::importer_providers(&doc["importers"], id, self.inherit));
            if names
                .iter()
                .any(|name| scope[0].get(*name) != scope[1].get(*name))
            {
                continue;
            }
            for (group, alias, _) in graph::references(
                record,
                DocumentKind::Project,
                "importers",
                id,
                true,
                &mut Vec::new(),
            ) {
                let Some([a, b, c]) = self.keys(id, group, alias) else {
                    continue;
                };
                if b == c
                    || pin::package_key(b) != pin::package_key(c)
                    || [base, native].iter().any(|d| {
                        d["importers"][id][group][alias]["specifier"]
                            != record[group][alias]["specifier"]
                    })
                    || !named_publications([base, native], alias, [a, b])
                {
                    continue;
                }
                if !prior.matches(
                    &mut self.native,
                    [base, native],
                    [a, b],
                    self.mode,
                    |_| {},
                    |_, _| {},
                ) {
                    continue;
                }
                let mut changed = Vec::new();
                if selected.matches(
                    &mut self.selected,
                    [output, native],
                    [c, b],
                    self.mode,
                    |pair| {
                        if pair[0] != pair[1] {
                            changed.extend(pair);
                        }
                    },
                    |_, _| {},
                ) {
                    plan.roots.insert((id.clone(), group, alias.to_owned()));
                    plan.component.extend(changed);
                }
            }
        }
    }
}

fn bound_to(locks: [&Lockfile; 2], parents: Pair<'_>, alias: &str, roots: Pair<'_>) -> bool {
    [0, 1].into_iter().all(|i| {
        let doc = locks[i].project().expect("converged project");
        let parent = parents[i];
        let Some((_, raw)) = graph::dependency(&doc["snapshots"][parent], alias) else {
            return false;
        };
        let direct = if schema::is_v13(doc) {
            locks[i]
                .project_peer_selection(parent)
                .and_then(|roles| roles.get(alias))
                == Some(&graph::PeerBinding::Direct)
        } else {
            verified_peer_binding(parent, alias, Some(raw), || None).is_ok_and(|role| role)
        };
        direct
            && graph::declares_peer(doc, &doc["packages"][pin::package_key(parent)], alias)
            && resolved(doc, alias, raw, &mut String::new()) == Some(roots[i])
    })
}
