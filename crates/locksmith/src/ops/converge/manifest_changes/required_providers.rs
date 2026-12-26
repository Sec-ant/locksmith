//! Keep an installed importer provider when an adopted consumer requires it.
use super::{SelectedEdges, importer_dependency, projection::ProjectionError};
use crate::{
    Lockfile, PeerVersionMatching, Value, WorkspaceConfig,
    model::{catalog, graph, pin, schema},
    peer::{self, range::PeerRange},
    resolve::{DirectBindings, resolved_snapshot},
};
use std::collections::HashSet;

impl SelectedEdges<'_> {
    /// A changed consumer can narrow a peer range without changing the
    /// provider's own declaration. Settle those pins before rebinding roots.
    pub(super) fn keep_required_providers(
        &mut self,
        candidate: &Lockfile,
        config: &WorkspaceConfig,
        projected: Option<&Value>,
    ) -> Result<(), ProjectionError> {
        let doc = candidate.project().expect("candidate project");
        let mut bindings = DirectBindings::new([Some(candidate), None, None]);
        let mut pending = Vec::new();
        for (id, roots) in &self.adopted {
            let mut walk = graph::Traversal::from_importers(doc, [(id, roots)], false);
            while let Some((key, _)) = walk.pop() {
                pending.push((id.clone(), key));
            }
        }
        let mut scratch = String::new();
        while let Some((id, key)) = pending.pop() {
            let package = &doc["packages"][pin::package_key(key)];
            let body = &doc["snapshots"][key];
            for name in graph::peer_names(doc, package, body) {
                let (owner, group, provider) = match importer_dependency(doc, &id, name) {
                    Some((group, provider)) => (id.as_str(), group, provider),
                    None if config.resolution.workspace_root_peers => {
                        let Some((group, provider)) = importer_dependency(doc, ".", name) else {
                            continue;
                        };
                        (".", group, provider)
                    }
                    None => continue,
                };
                let prior = self.output.get(owner).and_then(|i| i[group].get(name));
                let Some((prior, old, new, target)) = prior.and_then(|p| {
                    let old = p["version"].as_str()?;
                    let new = provider["version"].as_str()?;
                    let target = resolved_snapshot(doc, name, new, &mut scratch)?;
                    Some((p, old, new, target))
                }) else {
                    continue;
                };
                if old == new
                    || prior["specifier"] != provider["specifier"]
                    || !prior["specifier"]
                        .as_str()
                        .is_some_and(|s| catalog::accepts_pin(name, s, new, doc, config))
                    || required_by(doc, key, name, [old, new], config, &mut bindings, |_, _| {})
                        .is_none()
                {
                    continue;
                }
                // A retained catalog release is shared by every consumer of
                // its slot. Recover their checked installation together.
                if let Some(selected) = projected
                    && let Some(slot) = provider["specifier"]
                        .as_str()
                        .and_then(schema::catalog_name)
                    && selected["catalogs"][slot][name] != doc["catalogs"][slot][name]
                {
                    return Err(ProjectionError::MixedPeers);
                }
                let importer = self.output.get_mut(owner).expect("selected provider");
                if self.unchanged.remove(owner) {
                    self.retained.insert(owner.to_owned(), importer.clone());
                }
                importer[group][name] = provider.clone();
                graph::remove_from_section(&mut self.retained[owner], group, name);
                self.adopted
                    .entry(owner)
                    .or_insert_with(|| serde_json::json!({}))[group][name] = provider.clone();
                // Each pin can move only once, to its installed instance. That
                // provider may in turn require another retained sibling.
                pending.push((owner.to_owned(), target));
            }
        }
        Ok(())
    }
}

/// Only descend through parents forwarding this specific peer. A child with
/// its own ordinary provider cannot require an importer to change versions.
pub(in crate::ops::converge) fn required_by<'doc>(
    doc: &'doc Value,
    root: &'doc str,
    name: &str,
    [old, new]: [&str; 2],
    config: &WorkspaceConfig,
    bindings: &mut DirectBindings<'_>,
    mut descend: impl FnMut(&'doc str, &'doc str),
) -> Option<(&'doc str, &'doc str)> {
    let versions = [old, new]
        .map(|raw| peer::canonical_binding(name, raw).1)
        .map(|raw| pin::package_key(raw).parse().ok());
    let mode = PeerVersionMatching::for_pnpm(config.pnpm_version.as_ref());
    let mut pending = vec![root];
    let mut seen = HashSet::from([root]);
    let mut scratch = String::new();
    while let Some(key) = pending.pop() {
        let release = pin::package_key(key);
        let package = &doc["packages"][release];
        let body = &doc["snapshots"][key];
        if let Some((_, raw)) = graph::dependency(body, name) {
            if raw == new
                && let [Some(previous), Some(installed)] = &versions
                && let Some(range) = package["peerDependencies"][name].as_str()
                && bindings.matches(0, key, name, new)
                && !config.peer_rules.allows_binding(
                    pin::package_identity(release, package),
                    name,
                    Some(old),
                    Some(previous),
                )
            {
                let requirement = PeerRange::new(range, mode);
                if requirement.reports_out_of_range(previous) && requirement.accepts(installed) {
                    return Some((key, range));
                }
            }
        } else if graph::transitive(body).any(|n| n == name) {
            for (_, child, value) in graph::dep_edges(body) {
                if let Some(raw) = value.as_str()
                    && !graph::declares_peer(doc, package, child)
                    && let Some(child_key) = resolved_snapshot(doc, child, raw, &mut scratch)
                    && seen.insert(child_key)
                {
                    descend(key, child_key);
                    pending.push(child_key);
                }
            }
        }
    }
    None
}
