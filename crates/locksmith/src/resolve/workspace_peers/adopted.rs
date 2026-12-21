//! Check local peer sharing on importer paths actually adopted from the installation.
use std::collections::HashSet;

use super::collect_disputes;
use crate::{
    Lockfile,
    model::{graph, pin},
    resolve::locked_subtree::{adopted_paths, resolved},
};

pub(crate) fn loses_adopted_local_provider(sources: [&Lockfile; 2], result: &Lockfile) -> bool {
    let inputs @ [base, installed] = sources.map(|lock| lock.project().expect("source project"));
    let output = result.project().expect("assembled project");
    if std::ptr::eq(output, installed) {
        return false;
    }
    let mut peers = super::local_pairs::LocalPairs::new([sources[0], sources[1], result]);
    let owners = std::cell::OnceCell::new();
    let mut source_scope = None;
    let paths = std::cell::OnceCell::new();
    let mut scratch = String::new();
    for peer in collect_disputes(output, inputs, &mut Default::default()) {
        let name = peer.name;
        let raw = output["snapshots"][peer.key][peer.group][name]
            .as_str()
            .expect("disputed edge");
        let Some(expected) = resolved(installed, name, peer.refs[1], &mut scratch) else {
            continue;
        };
        if resolved(output, name, raw, &mut scratch) == Some(expected) {
            continue;
        }
        if peers.loses(&peer, expected) {
            let native = source_scope.get_or_insert_with(|| {
                super::native_group::source_adoption(
                    [result, sources[1], sources[0]],
                    owners.get_or_init(|| {
                        graph::ReverseOwners::with_selections(
                            output,
                            result.peer_selections(crate::DocumentKind::Project),
                        )
                    }),
                )
            });
            // One adopted importer already witnesses the shared binding in both
            // sources. Retained roots must also reach it through the native graph.
            if native(peer.key, &|_, _| true).is_some() {
                return true;
            }
        }
        let parents = paths.get_or_init(|| adopted_paths(base, installed, output));
        let mut seen = HashSet::new();
        let mut pending = vec![peer.key];
        while let Some(child) = pending.pop() {
            if !seen.insert(child) {
                continue;
            }
            for &parent in parents.get(child).into_iter().flatten() {
                let bodies = [installed, output].map(|doc| &doc["snapshots"][parent]);
                let supply = bodies.map(|body| graph::dependency(body, name));
                match supply {
                    [Some((first, a)), Some((second, b))] if first == second => {
                        let pkg = pin::package_key(parent);
                        if !graph::declares_peer(installed, &installed["packages"][pkg], name)
                            && !graph::declares_peer(output, &output["packages"][pkg], name)
                            && resolved(installed, name, a, &mut scratch) == Some(expected)
                            && resolved(output, name, b, &mut scratch) == Some(expected)
                        {
                            return true;
                        }
                    }
                    [None, None]
                        if bodies
                            .iter()
                            .all(|body| graph::transitive(body).any(|n| n == name)) =>
                    {
                        pending.push(parent)
                    }
                    _ => {}
                }
            }
        }
    }
    false
}
