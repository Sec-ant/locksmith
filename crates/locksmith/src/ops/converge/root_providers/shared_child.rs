use super::FinalScope;
use crate::{
    PeerVersionMatching, Value,
    model::{graph, pin, schema},
};
use std::collections::HashSet;

use crate::resolve::ordinary::shared::reader_children::{
    Pair, Suppliers, named_publications, requires_upgrade, targets,
};
/// In the installed importer scope, a retained v9 wrapper can follow an
/// explicitly upgraded root it already used as an ordinary dependency.
/// Its other children must preserve their baseline subtrees or follow a link
/// independently selected by the final workspace override.
pub(super) fn upgraded_root<'d>(
    locks: [&'d crate::Lockfile; 2],
    importer: &str,
    root: &super::Pin,
    scope: &FinalScope<'_>,
    peers: &mut crate::peer::Merger<'_>,
    direct: bool,
) -> Result<Option<(&'d str, &'d str)>, crate::LockfileError> {
    let Some(config) = scope.config else {
        return Ok(None);
    };
    let docs = locks.map(|lock| lock.project().expect("checked project"));
    let right = &docs[1]["importers"][importer][root.group][&root.name];
    // A retained pin may move to another dependency group in the final manifest.
    let same_root = super::super::importer_dependency(docs[0], importer, &root.name).is_some_and(
        |(_, prior)| prior["version"] == root.reference && prior["specifier"] == right["specifier"],
    );
    let mut scratch = String::new();
    let Some((reference, pair @ [old, new])) = right["version"]
        .as_str()
        .filter(|_| same_root && !docs.iter().any(|doc| schema::is_v13(doc)))
        .and_then(|reference| {
            Some((
                reference,
                targets(docs, &root.name, [&root.reference, reference], &mut scratch)?,
            ))
        })
    else {
        return Ok(None);
    };
    let release = pin::package_key(old);
    let package = &docs[0]["packages"][release];
    let records = [0, 1].map(|i| &docs[i]["snapshots"][pair[i]]);
    if old == new
        || release != pin::package_key(new)
        || !named_publications(docs, &root.name, pair)
        || !graph::same_package(package, &docs[1]["packages"][release])
        || graph::direct_peer_names(docs[0], package, records[0])
            .next()
            .is_some()
        || records[0] == records[1]
    {
        return Ok(None);
    }
    let mut added = HashSet::new();
    let mut previous = std::borrow::Cow::Borrowed(records[0]);
    if records[0].get("transitivePeerDependencies") != records[1].get("transitivePeerDependencies")
    {
        added.extend(graph::transitive(records[1]));
        if !graph::transitive(records[0]).all(|name| added.remove(name)) || added.is_empty() {
            return Ok(None);
        }
        previous.to_mut()["transitivePeerDependencies"] =
            records[1]["transitivePeerDependencies"].clone();
    }
    if !direct && added.is_empty() {
        return Ok(None);
    }
    let mut upgraded = false;
    let mut verified = HashSet::new();
    let mut links = Vec::new();
    let compatible = graph::matching_snapshot_edges(&previous, records[1], |_, name, a, b| {
        if a.starts_with("link:") && b.starts_with("link:") {
            links.push((name, b.to_owned()));
            return true;
        }
        let edge = targets(docs, name, [a, b], &mut scratch);
        if let Some([l, r]) = edge
            && l == r
        {
            return crate::resolve::immutable_subtree(locks[0], locks[1], l, &mut verified);
        }
        let declaration = |doc: &'d Value| {
            let (_, dep) = super::super::importer_dependency(doc, importer, name)?;
            Some((dep, dep["specifier"].as_str()?))
        };
        let (Some(edge), [Some((prior, old_spec)), Some((selected, new_spec))]) =
            (edge, docs.map(declaration))
        else {
            return false;
        };
        let before_config = scope.baseline_config.unwrap_or(config);
        let Some((old_decl, new_decl)) = before_config
            .catalog_specifier(name, old_spec)
            .zip(config.catalog_specifier(name, new_spec))
        else {
            return false;
        };
        if old_decl == new_decl
            || prior["version"] != a
            || selected["version"] != b
            || scope.declared.get(name).map(String::as_str) != Some(b)
            || !named_publications(docs, name, edge)
            || schema::catalog_name(new_spec).is_some_and(|catalog| {
                docs[1]["catalogs"][catalog][name]["specifier"] != new_decl
                    || !crate::model::catalog::accepts_pin(name, new_spec, b, docs[1], config)
            })
        {
            return false;
        }
        let required = requires_upgrade(config, name, new_decl, edge);
        if !required {
            return false;
        }
        if !added.is_empty()
            && let Some(wrapper) = peers.recorded_bindings(1, pair[1])
            && let Some(provider) = peers.recorded_bindings(1, edge[1])
        {
            // A newly forwarded name must identify the same concrete peer in
            // the wrapper and in a child already selected by this importer.
            added.retain(|name| {
                provider
                    .get(*name)
                    .is_none_or(|pin| wrapper.get(*name) != Some(pin))
            });
        }
        upgraded = true;
        true
    });
    if !compatible || !upgraded || !added.is_empty() {
        return Ok(None);
    }
    if !links.is_empty() {
        // Snapshot links are relative to the lockfile root. The final override
        // must select that target for this publication and dependency name.
        let (parent, version) = pin::package_parts(release).expect("named registry release");
        let rules = crate::model::manifest::Overrides::new(docs[1], config);
        for (name, reference) in links {
            if !rules
                .fixed_link_target(parent, version, name)?
                .as_deref()
                .is_some_and(|target| {
                    crate::model::workspace_links::same_link_target(target, &reference)
                })
            {
                return Ok(None);
            }
        }
    }
    Ok(Some((reference, new)))
}

/// A changed direct root can supply a peer through its own ordinary dependency.
/// Compare the complete native reader trees up to those independently selected
/// instances. An unrelated publication or a differently shaped record must keep
/// the original projection refusal.
pub(super) fn proven<'d>(
    peers: &mut crate::peer::Merger<'_>,
    docs: [&'d Value; 2],
    name: &str,
    keys: Pair<'d>,
    importer: &str,
    scope: &FinalScope<'_>,
) -> bool {
    let mut suppliers = Suppliers::default();
    let mut scratch = String::new();
    let inherit = scope
        .config
        .is_none_or(|c| c.resolution.workspace_root_peers);
    let declared =
        docs.map(|doc| crate::peer::importer_providers(&doc["importers"], importer, inherit));
    for (other, selected) in scope.declared {
        let Some(prior) = declared[0].get(other) else {
            continue;
        };
        if other == name || prior == selected || declared[1].get(other) != Some(selected) {
            continue;
        }
        let Some(pair) = targets(docs, other, [prior, selected], &mut scratch) else {
            continue;
        };
        if pin::package_key(pair[0]) == pin::package_key(pair[1])
            || !named_publications(docs, other, pair)
        {
            continue;
        }
        suppliers.roots.insert(pair);
        let records = [0, 1].map(|i| &docs[i]["snapshots"][pair[i]]);
        for (group, alias, old) in graph::dep_edges(records[0]) {
            let [Some(a), Some(b)] = [old.as_str(), records[1][group][alias].as_str()] else {
                continue;
            };
            if [0, 1].into_iter().any(|i| {
                docs[i]["packages"][pin::package_key(pair[i])]["peerDependencies"]
                    .get(alias)
                    .is_some()
            }) {
                continue;
            }
            if let Some([l, r]) = targets(docs, alias, [a, b], &mut scratch)
                && named_publications(docs, alias, [l, r])
            {
                suppliers.children.entry(l).or_default().insert(r);
            }
        }
    }
    if suppliers.children.is_empty() {
        return false;
    }
    suppliers.matches(
        peers,
        docs,
        keys,
        PeerVersionMatching::for_pnpm(scope.config.and_then(|c| c.pnpm_version.as_ref())),
        |_| {},
        |_, _| {},
    )
}
