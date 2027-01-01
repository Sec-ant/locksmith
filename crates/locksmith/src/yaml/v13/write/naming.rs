//! Choose distinguishing peer columns before expanding any nested selectors.
use super::{Instances, PEERS, Selection, entries, pin, version};
use crate::model::workspace_links::local_path_identity;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ops::Range,
};

pub(super) const MAX_DEPTH: usize = 32;

// A bare binding compares only the version. A nested binding compares the
// provider's entire selector, which must already distinguish that provider.
pub(super) struct Edge<'a> {
    pub name: &'a str,
    pub version: &'a str,
    pub nested: Option<usize>,
}

struct Binding<'a> {
    row: usize,
    version: &'a str,
    provider: Option<usize>,
    flat: bool,
}

#[derive(Default)]
struct Bucket {
    count: usize,
    first: Option<usize>,
    nested: bool,
}

// Deploy can rewrite a link and a directory to the same file reference.
// The lockfile may be shared with Windows and its root is unknown here.
// Each distinct bare version is visited just once.
fn survives_deploy<'a>(versions: impl Iterator<Item = &'a str>) -> bool {
    let mut roots = None;
    let mut paths = HashSet::new();
    let mut locals = versions.filter_map(|raw| {
        raw.strip_prefix("link:")
            .or_else(|| pin::file_pin("", raw).map(|(_, p)| p))
    });
    while let Some(path) = locals.next() {
        // Split the drive before native path parsing. On POSIX "c:" is a
        // directory, but a reader on Windows may anchor this path at C:\.
        // A drive-relative path depends on an unknown working directory.
        let path = path.to_lowercase();
        let (drive, tail) = match path.as_bytes() {
            [d @ b'a'..=b'z', b':', b'/' | b'\\', ..] => (Some(*d), &path[2..]),
            [b'a'..=b'z', b':', ..] => return paths.is_empty() && locals.next().is_none(),
            _ => (None, path.as_str()),
        };
        let path = local_path_identity(tail);
        let root = (drive, std::mem::discriminant(&path));
        if roots.replace(root).is_some_and(|old| old != root) || !paths.insert(path) {
            return false;
        }
    }
    true
}

struct Group<'a> {
    rows: Range<usize>,
    // Sorted by peer name. Only providers in a repeated version bucket
    // require a nested proof.
    candidates: Vec<(&'a str, Vec<usize>)>,
}

impl<'a> Group<'a> {
    fn column(
        &mut self,
        name: &'a str,
        bindings: &[Binding<'a>],
        components: &[usize],
        labels: &mut [Vec<Edge<'a>>],
        plain: &mut HashSet<&'a str>,
    ) {
        let mut versions = HashMap::new();
        for binding in bindings {
            let bucket = versions
                .entry(binding.version)
                .or_insert_with(Bucket::default);
            bucket.count += 1;
            if !binding.flat
                && let Some(j) = binding.provider
            {
                bucket.nested |= *bucket.first.get_or_insert(j) != j;
            }
        }

        // Keep the original expansion for optional peers and groups for
        // which neither a version tuple nor one provider proves uniqueness.
        for binding in bindings {
            let bucket = &versions[binding.version];
            if bucket.count != self.rows.len() || bucket.nested {
                labels[binding.row].push(Edge {
                    name,
                    version: binding.version,
                    nested: binding
                        .provider
                        .filter(|&j| bucket.nested && components[binding.row] != components[j]),
                });
            }
        }
        if bindings.len() != self.rows.len() || !survives_deploy(versions.keys().copied()) {
            return;
        }
        let distinct = bindings
            .iter()
            .map(|b| (b.version, b.provider))
            .collect::<HashSet<_>>()
            .len();
        if distinct == versions.len() {
            if distinct > 1 {
                plain.insert(name);
            }
        } else if distinct == bindings.len() {
            let mut nested = Vec::new();
            for b in bindings {
                if versions[b.version].count > 1 {
                    let Some(j) = b
                        .provider
                        .filter(|&j| !b.flat && components[b.row] != components[j])
                    else {
                        return;
                    };
                    nested.push(j);
                }
            }
            self.candidates.push((name, nested));
        }
    }
}

pub(super) fn selectors<'a>(
    graph: &'a Instances,
    wanted: &Selection,
    keys: &[&str],
    components: &[usize],
) -> Vec<Vec<Edge<'a>>> {
    let mut labels: Vec<Vec<Edge<'_>>> = (0..graph.roots).map(|_| Vec::new()).collect();
    let mut proven = vec![false; graph.roots];
    let mut pending = Vec::new();
    for rows in graph.packages.values().filter(|r| r.len() > 1) {
        let mut columns = BTreeMap::<&str, Vec<_>>::new();
        for i in rows.clone() {
            let tokens = pin::context_tokens(keys[i]);
            for (name, peer) in entries(&graph.nodes[i].1, PEERS) {
                let raw = version(peer).expect("shortened peer");
                let flat = peer["below"] == true
                    && tokens
                        .as_ref()
                        .is_some_and(|items| items.iter().any(|&(n, v)| n == name && v == raw));
                columns.entry(name).or_default().push(Binding {
                    row: i,
                    version: raw,
                    provider: wanted.providers[i].get(name).copied(),
                    flat,
                });
            }
        }
        let mut group = Group {
            rows: rows.clone(),
            candidates: Vec::new(),
        };
        let mut plain = HashSet::new();
        for (name, bindings) in columns {
            group.column(name, &bindings, components, &mut labels, &mut plain);
        }
        let mut seen = HashSet::new();
        if !plain.is_empty()
            && rows.clone().all(|i| {
                let tuple: Vec<_> = labels[i]
                    .iter()
                    .filter(|b| plain.contains(b.name))
                    .map(|b| b.version)
                    .collect();
                seen.insert(tuple)
            })
        {
            for i in rows.clone() {
                labels[i].retain(|b| plain.contains(b.name));
                proven[i] = true;
            }
        } else if !group.candidates.is_empty() {
            pending.push(group);
        }
    }

    // Commit a round together. Each nested reference goes to a strictly
    // earlier round, independent of package order or the graph traversal.
    for _ in 1..MAX_DEPTH {
        let mut ready = Vec::new();
        pending.retain(|group| {
            if let Some((name, _)) = group
                .candidates
                .iter()
                .find(|(_, deps)| deps.iter().all(|&i| proven[i]))
            {
                ready.push((group.rows.clone(), *name));
                false
            } else {
                true
            }
        });
        if ready.is_empty() {
            break;
        }
        for (rows, name) in ready {
            for i in rows {
                labels[i].retain(|b| b.name == name);
                proven[i] = true;
            }
        }
    }
    labels
}

#[cfg(test)]
mod tests;
