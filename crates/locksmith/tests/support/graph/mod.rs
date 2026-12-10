//! Small registry graphs consumed by both property tests and the structured fuzzer.
mod peer_workflow;
pub mod peers;
use super::records;

pub use peer_workflow::check_peer_edit;
pub use peers::PeerEdit;

use locksmith::{
    ConvergeOptions, FormatOptions, Lockfile, ManifestChange, MergeContext, MergeTarget,
    RepairContext, ValidateOptions, WorkspaceConfig, converge, inspect, merge, repair,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug)]
pub struct GraphCase {
    /// One registry release per package, encoded as the minor of 1.x.0.
    pub versions: Vec<u8>,
    /// One direct package membership mask per importer.
    pub roots: Vec<u8>,
    /// One outgoing dependency mask per package.
    pub edges: Vec<u8>,
    /// Independent add/remove edits on even/odd package IDs in the root importer.
    pub left: u8,
    pub right: u8,
}

impl GraphCase {
    fn members(&self, mask: u8) -> impl Iterator<Item = usize> {
        (0..self.versions.len()).filter(move |&id| mask & (1 << id) != 0)
    }

    fn name(id: usize) -> String {
        format!("pkg-{id}")
    }

    fn pin(&self, id: usize) -> String {
        peers::version(self.versions[id])
    }

    fn key(&self, id: usize) -> String {
        format!("{}@{}", Self::name(id), self.pin(id))
    }

    fn importer(index: usize) -> String {
        if index == 0 {
            ".".into()
        } else {
            format!("apps/w{index}")
        }
    }

    fn document(&self, roots: &[u8]) -> Value {
        let mut doc =
            json!({"lockfileVersion":"9.0", "importers":{}, "packages":{}, "snapshots":{}});
        for (index, &mask) in roots.iter().enumerate() {
            let mut importer = json!({});
            for id in self.members(mask) {
                let pin = self.pin(id);
                importer["dependencies"][Self::name(id)] = json!({"specifier":pin, "version":pin});
            }
            doc["importers"][Self::importer(index)] = importer;
        }
        for (id, &outgoing) in self.edges.iter().enumerate() {
            let key = self.key(id);
            doc["packages"][&key] = json!({"resolution":{"integrity":format!("sha512-{key}")}});
            let mut snapshot = json!({});
            for child in self.members(outgoing) {
                snapshot["dependencies"][Self::name(child)] = self.pin(child).into();
            }
            doc["snapshots"][key] = snapshot;
        }
        doc
    }

    fn manifests(&self, roots: &[u8]) -> BTreeMap<String, Value> {
        roots
            .iter()
            .enumerate()
            .map(|(index, &mask)| {
                let mut manifest = json!({});
                for id in self.members(mask) {
                    manifest["dependencies"][Self::name(id)] = self.pin(id).into();
                }
                (Self::importer(index), manifest)
            })
            .collect()
    }

    fn one_hop(&self, reached: u8) -> u8 {
        self.members(reached)
            .fold(reached, |all, id| all | self.edges[id])
    }

    /// Least fixed point of the input relation, independent of traversal order.
    fn closure(&self, roots: u8) -> BTreeSet<String> {
        let mut seen = roots;
        loop {
            let next = self.one_hop(seen);
            if next == seen {
                return self.members(seen).map(|id| self.key(id)).collect();
            }
            seen = next;
        }
    }

    /// A fresh candidate advances every release in a cyclic graph. The edited
    /// importer pins one release exactly; every other direct range still admits
    /// the old pin. Different workspaces can therefore need both closures.
    fn check_version_drift(&self) {
        let mut fresh = self.clone();
        for minor in &mut fresh.versions {
            *minor += 1;
        }
        let edited = usize::from(self.right) % self.roots.len();
        let package = usize::from(self.left) % self.versions.len();
        let bit = 1 << package;
        let mut roots = self.roots.clone();
        roots[edited] |= bit;
        let id = Self::importer(edited);
        let name = Self::name(package);
        let build = |case: &GraphCase, exact: bool| {
            let mut doc = case.document(&roots);
            for (importer, record) in doc["importers"].as_object_mut().unwrap() {
                for (dep, pin) in record
                    .get_mut("dependencies")
                    .and_then(Value::as_object_mut)
                    .into_iter()
                    .flatten()
                {
                    if !(exact && importer == &id && dep == &name) {
                        pin["specifier"] = "^1.0.0".into();
                    }
                }
            }
            Lockfile::parse(&doc.to_string()).unwrap()
        };
        let baseline = build(self, false);
        let installed = build(&fresh, true);
        let mut before = json!({"dependencies":{}});
        for id in self.members(roots[edited]) {
            before["dependencies"][Self::name(id)] = "^1.0.0".into();
        }
        let mut after = before.clone();
        after["dependencies"][&name] = fresh.pin(package).into();
        let changes = [ManifestChange {
            importer: &id,
            before: Some(&before),
            after: Some(&after),
        }];
        let out = converge(
            &baseline,
            &installed,
            &changes,
            ConvergeOptions {
                no_orphans: true,
                ..Default::default()
            },
        )
        .unwrap();
        let doc = out.project().unwrap();
        let mut expected_importers = json!({});
        let mut expected_reachable = BTreeSet::new();
        for (index, &mask) in roots.iter().enumerate() {
            let importer = Self::importer(index);
            let expected = if index == edited {
                let mut old = self.closure(mask & !bit);
                old.extend(fresh.closure(bit));
                old
            } else {
                self.closure(mask)
            };
            let mut record = json!({});
            for root in self.members(mask) {
                let (selected, specifier) = if index == edited && root == package {
                    (fresh.pin(root), fresh.pin(root))
                } else {
                    (self.pin(root), "^1.0.0".to_owned())
                };
                record["dependencies"][Self::name(root)] =
                    json!({"specifier":specifier,"version":selected});
            }
            expected_importers[&importer] = record;
            assert_eq!(
                out.dependency_closure(&importer).unwrap().snapshots,
                expected
            );
            expected_reachable.extend(expected);
        }
        // The independent union covers every reachable record, even if no
        // importer path in isolation would expose a stray retained package.
        let mut expected = json!({"importers":expected_importers,"packages":{},"snapshots":{}});
        for key in expected_reachable {
            let source = [baseline.project().unwrap(), installed.project().unwrap()]
                .into_iter()
                .find(|source| source["snapshots"].get(&key).is_some())
                .unwrap();
            for section in ["packages", "snapshots"] {
                expected[section][&key] = source[section][&key].clone();
            }
        }
        records::assert_graph_records(doc, &expected);
    }

    fn check_peer_impact(&self, base: &Lockfile, reachable: usize) {
        let id = usize::from(self.left) % self.versions.len();
        let requester = self.key(id);
        let optional = self.right & 1 == 0;
        let mut doc = base.project().unwrap().clone();
        let record = &mut doc["packages"][&requester];
        record["peerDependencies"] = json!({"missing-provider":"*"});
        if optional {
            record["peerDependenciesMeta"] = json!({"missing-provider":{"optional":true}});
        }
        let input = Lockfile::parse(&doc.to_string()).unwrap();
        let report = inspect(&input, &Default::default(), None).unwrap();
        assert_eq!(report.summary.reachable_snapshots, reachable);
        if optional {
            assert!(report.peers.is_empty());
            return;
        }
        let [finding] = report.peers.as_slice() else {
            panic!("expected one missing required peer")
        };
        assert_eq!(finding.requirement.status, locksmith::PeerStatus::Missing);
        assert_eq!(finding.requirement.requester, requester);
        let mut direct = BTreeSet::new();
        let mut affected = BTreeSet::new();
        for (i, &mask) in self.roots.iter().enumerate() {
            if mask & (1 << id) != 0 {
                direct.insert(Self::importer(i));
            }
            if self.closure(mask).contains(&requester) {
                affected.insert(Self::importer(i));
            }
        }
        assert_eq!(
            finding
                .direct_workspaces
                .iter()
                .cloned()
                .collect::<BTreeSet<_>>(),
            direct
        );
        assert_eq!(
            finding
                .reachable_workspaces
                .iter()
                .cloned()
                .collect::<BTreeSet<_>>(),
            affected
        );
        assert_eq!(finding.example_path.is_some(), !affected.is_empty());
        if let Some(path) = &finding.example_path {
            let (from, hops) = path.split_first().unwrap();
            let start = (0..self.roots.len())
                .find(|&i| &Self::importer(i) == from)
                .unwrap();
            let mut children = self.roots[start];
            let mut reachable_from_any_root = self.roots.iter().fold(0, |all, mask| all | mask);
            for (i, hop) in hops.iter().enumerate() {
                let child = self
                    .members(children)
                    .find(|&id| &self.key(id) == hop)
                    .unwrap_or_else(|| panic!("path {path:?} has no edge to {hop}"));
                children = self.edges[child];
                if i + 1 < hops.len() {
                    assert_eq!(
                        reachable_from_any_root & (1 << id),
                        0,
                        "a shorter path exists"
                    );
                    reachable_from_any_root = self.one_hop(reachable_from_any_root);
                }
            }
            assert_eq!(hops.last(), Some(&requester));
        }
    }

    fn check_pruned(&self, out: &Lockfile, roots: &[u8]) {
        let doc = out.project().unwrap();
        let mut expected = self.document(roots);
        let reachable = self.closure(roots.iter().fold(0, |mask, r| mask | r));
        for section in ["snapshots", "packages"] {
            expected[section]
                .as_object_mut()
                .unwrap()
                .retain(|key, _| reachable.contains(key));
        }
        records::assert_graph_records(doc, &expected);
        out.validate(ValidateOptions {
            no_orphans: true,
            ..Default::default()
        })
        .unwrap();
    }
}

#[test]
fn graph_oracles_reject_group_drift_with_identical_releases_and_closure() {
    let case = GraphCase {
        versions: vec![0, 0],
        roots: vec![1, 2],
        edges: vec![0, 0],
        left: 0,
        right: 0,
    };
    let source = case.document(&case.roots);
    let baseline = Lockfile::parse(&source.to_string()).unwrap();
    case.check_pruned(&baseline, &case.roots);
    // pkg-0 remains reachable from the root either way. An extra importer
    // edge to that package is still an invalid graph transformation.
    for group in ["devDependencies", "optionalDependencies"] {
        let mut mutated = source.clone();
        mutated["importers"]["apps/w1"][group]["pkg-0"] =
            source["importers"]["."]["dependencies"]["pkg-0"].clone();
        let altered = Lockfile::parse(&mutated.to_string()).unwrap();
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                case.check_pruned(&altered, &case.roots);
            }))
            .is_err(),
            "oracle accepted an unexpected {group} edge"
        );
    }

    let peer = PeerEdit {
        workspaces: 1,
        before: 0,
        after: 0,
        optional: false,
        direct: false,
        catalog: false,
    };
    let lock = peer.lock(&[0], 0, None);
    let doc = lock.project().unwrap();
    peer.assert_workspace(doc, ".", "1.0.0", "1.0.0");
    let mut altered = doc.clone();
    let consumer = doc["importers"]["."]["dependencies"]["consumer"]["version"]
        .as_str()
        .unwrap();
    let key = format!("consumer@{consumer}");
    let mut duplicate = doc.clone();
    duplicate["snapshots"][&key]["optionalDependencies"]["adapter"] =
        doc["snapshots"][&key]["dependencies"]["adapter"].clone();
    assert!(
        std::panic::catch_unwind(|| peer.assert_workspace(&duplicate, ".", "1.0.0", "1.0.0"))
            .is_err(),
        "oracle accepted an ordinary adapter duplicated as optional"
    );
    let record = &mut altered["snapshots"][&key];
    let adapter = record["dependencies"]
        .as_object_mut()
        .unwrap()
        .remove("adapter")
        .unwrap();
    record.as_object_mut().unwrap().remove("dependencies");
    record["optionalDependencies"]["adapter"] = adapter;
    assert!(
        std::panic::catch_unwind(|| peer.assert_workspace(&altered, ".", "1.0.0", "1.0.0"))
            .is_err(),
        "oracle accepted an optional edge in place of an ordinary declaration"
    );

    let direct = PeerEdit {
        direct: true,
        ..peer
    };
    let lock = direct.lock(&[0], 0, None);
    let doc = lock.project().unwrap();
    direct.assert_workspace(doc, ".", "1.0.0", "1.0.0");
    for (parent, dependency) in [("consumer", "adapter"), ("adapter", "host")] {
        let reference = doc["importers"]["."]["dependencies"][parent]["version"]
            .as_str()
            .unwrap();
        let key = format!("{parent}@{reference}");
        for group in ["optionalDependencies", "devDependencies"] {
            let mut duplicate = doc.clone();
            duplicate["snapshots"][&key][group][dependency] =
                doc["snapshots"][&key]["dependencies"][dependency].clone();
            assert!(
                std::panic::catch_unwind(
                    || direct.assert_workspace(&duplicate, ".", "1.0.0", "1.0.0")
                )
                .is_err(),
                "oracle accepted duplicate peer {parent} -> {dependency} in {group}"
            );
        }
    }
}

pub fn check_graph(case: &GraphCase) {
    case.check_version_drift();
    let config = WorkspaceConfig::default();
    let patches = BTreeMap::new();
    let text = case.document(&case.roots).to_string();
    let base = Lockfile::parse(&text).unwrap();
    let manifests = case.manifests(&case.roots);
    let context = RepairContext {
        manifests: &manifests,
        configuration: &config,
        patches: &patches,
        parents: &[],
        registry: None,
        no_orphans: false,
    };
    let expected = case.closure(case.roots.iter().fold(0, |mask, r| mask | r));
    case.check_peer_impact(&base, expected.len());
    for (index, &mask) in case.roots.iter().enumerate() {
        assert_eq!(
            base.dependency_closure(&GraphCase::importer(index))
                .unwrap()
                .snapshots,
            case.closure(mask)
        );
    }
    let strict = ValidateOptions {
        no_orphans: true,
        ..Default::default()
    };
    assert_eq!(
        base.validate(strict).is_ok(),
        expected.len() == case.versions.len()
    );
    assert_eq!(
        repair(&text, &context)
            .unwrap()
            .to_yaml(Default::default())
            .unwrap(),
        text
    );
    let pruned = repair(
        &text,
        &RepairContext {
            no_orphans: true,
            ..context
        },
    )
    .unwrap();
    case.check_pruned(&pruned, &case.roots);

    if let Some(key) = expected.first() {
        let mut damaged = base.project().unwrap().clone();
        damaged["snapshots"].as_object_mut().unwrap().remove(key);
        let parents = [(&base, &config)];
        let restored = repair(&damaged.to_string(), &context.with_parents(&parents)).unwrap();
        records::assert_graph_records(restored.project().unwrap(), base.project().unwrap());
        restored.validate(Default::default()).unwrap();
    }

    let mut left = case.roots.clone();
    let mut right = case.roots.clone();
    let mut both = case.roots.clone();
    left[0] ^= case.left & 0b010101;
    right[0] ^= case.right & 0b101010;
    both[0] ^= (case.left & 0b010101) | (case.right & 0b101010);
    let ours = Lockfile::parse(&case.document(&left).to_string()).unwrap();
    let theirs = Lockfile::parse(&case.document(&right).to_string()).unwrap();
    let final_manifests = case.manifests(&both);
    let candidate = Lockfile::parse(&case.document(&both).to_string()).unwrap();
    let changes = [ManifestChange {
        importer: ".",
        before: manifests.get("."),
        after: final_manifests.get("."),
    }];
    let options = ConvergeOptions {
        no_orphans: true,
        ..Default::default()
    };
    let converged = converge(&base, &candidate, &changes, options).unwrap();
    case.check_pruned(&converged, &both);
    assert_eq!(
        converge(&base, &converged, &changes, options)
            .unwrap()
            .project(),
        converged.project()
    );
    assert_eq!(
        converge(&converged, &candidate, &[], options)
            .unwrap()
            .project(),
        converged.project()
    );

    let context = MergeContext {
        target: MergeTarget::Ours,
        manifests: &final_manifests,
        configurations: [&config; 3],
        configuration: &config,
        patches: &patches,
        registry: None,
    };
    for ctx in [None, Some(&context)] {
        let out = merge(&base, &ours, &theirs, ctx).unwrap();
        case.check_pruned(&out, &both);
        let format = FormatOptions {
            canonical: true,
            ..Default::default()
        };
        let yaml = out.to_yaml(format).unwrap();
        let roundtrip = Lockfile::parse(&yaml).unwrap();
        assert_eq!(out.project(), roundtrip.project());
        assert_eq!(roundtrip.to_yaml(format).unwrap(), yaml);
    }
}

mod scoped_workflow;
pub mod scopes;
pub use scoped_workflow::check_scopes;
