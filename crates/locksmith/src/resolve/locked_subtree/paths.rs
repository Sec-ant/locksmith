use super::resolved;
use crate::{
    Lockfile, Value,
    model::{graph, pin, workspace_links},
};
use std::collections::HashSet;
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(in crate::resolve) enum Node<'a> {
    Importer(&'a str),
    Snapshot(&'a str),
}

pub(in crate::resolve) struct Graph<'a> {
    bindings: &'a dyn Fn(&str) -> Option<&'a graph::InstancePeers>,
    pub(in crate::resolve) doc: &'a Value,
    links: graph::LinkedProjects<'a>,
}

impl<'a> Graph<'a> {
    pub(in crate::resolve) fn new(
        doc: &'a Value,
        bindings: &'a dyn Fn(&str) -> Option<&'a graph::InstancePeers>,
    ) -> Self {
        Self {
            bindings,
            doc,
            links: graph::LinkedProjects::new(doc.get("importers")),
        }
    }

    pub(in crate::resolve) fn resolve(
        &self,
        node: Node<'_>,
        name: &str,
        raw: &str,
        scratch: &mut String,
    ) -> Option<Node<'a>> {
        if let Some(path) = raw.strip_prefix("link:") {
            let root = match node {
                Node::Importer(id) => id,
                Node::Snapshot(_) => ".",
            };
            let id = self.links.resolve(root, path);
            return graph::section(self.doc, "importers")?
                .get_key_value(&id)
                .map(|(k, _)| Node::Importer(k));
        }
        resolved(self.doc, name, raw, scratch).map(Node::Snapshot)
    }

    pub(in crate::resolve) fn selects(
        &self,
        node: Node<'_>,
        group: Option<&str>,
        name: &str,
        raw: &str,
        next: Node<'_>,
        scratch: &mut String,
    ) -> bool {
        self.raw(node, group, name).is_some_and(|v| {
            self.resolve(node, name, v, scratch) == Some(next)
                && (!matches!(next, Node::Importer(_)) || workspace_links::same_link_target(raw, v))
        })
    }

    pub(in crate::resolve) fn raw(
        &self,
        node: Node<'_>,
        group: Option<&str>,
        name: &str,
    ) -> Option<&'a str> {
        match node {
            Node::Importer(id) => self.doc["importers"][id][group?][name]["version"].as_str(),
            Node::Snapshot(key) => match group {
                Some(g) => self.doc["snapshots"][key][g][name].as_str(),
                None => (self.bindings)(key)?.get(name)?.below(),
            },
        }
    }

    pub(in crate::resolve) fn edges(
        &self,
        node: Node<'_>,
        mut visit: impl FnMut(Option<&'static str>, &str, &str),
    ) {
        let (field, key) = match node {
            Node::Importer(id) => ("importers", id),
            Node::Snapshot(key) => ("snapshots", key),
        };
        graph::for_each_checked_reference(
            &self.doc[field][key],
            field,
            true,
            |group, name, raw| visit(Some(group), name, raw),
        );
        if let Node::Snapshot(key) = node {
            for (name, binding) in (self.bindings)(key).into_iter().flatten() {
                if let Some(raw) = binding.below() {
                    visit(None, name, raw);
                }
            }
        }
    }
}

/// Every actual path into the component must agree with the recorded installation,
/// including distinct sibling instances and callers entering a linked workspace.
pub(in crate::resolve) fn matches_paths(
    current: &Lockfile,
    other: &Lockfile,
    component: &HashSet<&str>,
) -> bool {
    let [doc, source] = [current, other].map(|l| l.project().expect("project graph"));
    let roles = |k: &str| current.project_peer_selection(k);
    let alt = |k: &str| other.project_peer_selection(k);
    let graph = Graph::new(doc, &roles);
    let native = Graph::new(source, &alt);
    let mut pending: Vec<_> = graph::section(doc, "importers")
        .into_iter()
        .flatten()
        .map(|(id, _)| {
            (
                Node::Importer(id.as_str()),
                source["importers"].get(id).is_some(),
            )
        })
        .collect();
    let mut seen = HashSet::new();
    let mut scratch = String::new();
    while let Some((node, mut agrees)) = pending.pop() {
        if !seen.insert((node, agrees)) {
            continue;
        }
        if let Node::Snapshot(key) = node {
            agrees = agrees
                && current.same_project_peers(other, key)
                && graph::same_package(
                    &doc["packages"][pin::package_key(key)],
                    &source["packages"][pin::package_key(key)],
                );
            if component.contains(key) && !agrees {
                return false;
            }
        }
        graph.edges(node, |group, name, raw| {
            if let Some(next) = graph.resolve(node, name, raw, &mut scratch) {
                pending.push((
                    next,
                    agrees && native.selects(node, group, name, raw, next, &mut scratch),
                ));
            }
        });
    }
    true
}
