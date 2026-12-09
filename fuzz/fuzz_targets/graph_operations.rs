#![no_main]

#[path = "../../crates/locksmith/tests/support/graph/mod.rs"]
mod graph;
#[path = "../../crates/locksmith/tests/support/graph/records.rs"]
mod records;
#[path = "../../crates/locksmith/tests/support/graph/recovery.rs"]
mod recovery;

use graph::{
    GraphCase, PeerEdit,
    scopes::{Scope, ScopedGraph},
};
use libfuzzer_sys::{
    arbitrary::{Arbitrary, Result, Unstructured},
    fuzz_target,
};

#[derive(Debug)]
enum Scenario {
    Graph(GraphCase),
    Peer(PeerEdit),
    Scoped(ScopedGraph, Vec<Scope>, usize, Scope),
    Recovery([u8; 3], u8, bool),
}

fn optional_minor(input: &mut Unstructured<'_>) -> Result<Option<u8>> {
    if input.arbitrary()? {
        Ok(Some(input.int_in_range(0..=2)?))
    } else {
        Ok(None)
    }
}

impl<'a> Arbitrary<'a> for Scenario {
    fn arbitrary(input: &mut Unstructured<'a>) -> Result<Self> {
        match input.int_in_range(0u8..=3)? {
            1 => {
                return Ok(Self::Peer(PeerEdit {
                    workspaces: input.int_in_range(1..=3)?,
                    before: input.int_in_range(0..=2)?,
                    after: input.int_in_range(0..=2)?,
                    optional: input.arbitrary()?,
                    direct: input.arbitrary()?,
                    catalog: input.arbitrary()?,
                }));
            }
            2 => {
                let count = input.int_in_range(2..=4)?;
                let scopes = (0..count)
                    .map(|_| {
                        Ok(Scope {
                            host: input.int_in_range(0..=2)?,
                            accent: optional_minor(input)?,
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                let edited = input.int_in_range(0..=count - 1)?;
                let change = Scope {
                    host: (scopes[edited].host + input.int_in_range(1..=2)?) % 3,
                    accent: optional_minor(input)?,
                };
                let depth = input.int_in_range(1..=3)?;
                let shadow = (0..depth)
                    .map(|_| optional_minor(input))
                    .collect::<Result<_>>()?;
                let graph = ScopedGraph {
                    shadow,
                    cycle: input.arbitrary()?,
                    auto_install: input.arbitrary()?,
                    reverse_overrides: input.arbitrary()?,
                    last_override_wins: input.arbitrary()?,
                };
                return Ok(Self::Scoped(graph, scopes, edited, change));
            }
            3 => {
                return Ok(Self::Recovery(
                    [
                        input.int_in_range(0..=2)?,
                        input.int_in_range(0..=2)?,
                        input.int_in_range(0..=2)?,
                    ],
                    input.int_in_range(0..=2)?,
                    input.arbitrary()?,
                ));
            }
            _ => {}
        }
        let packages = input.int_in_range(2..=6)?;
        let workspaces = input.int_in_range(1..=3)?;
        let mask = (1u8 << packages) - 1;
        let mut versions = Vec::new();
        let mut edges = Vec::new();
        for _ in 0..packages {
            versions.push(input.int_in_range(0..=2)?);
            edges.push(input.int_in_range(0..=mask)?);
        }
        let roots = (0..workspaces)
            .map(|_| input.int_in_range(0..=mask))
            .collect::<Result<_>>()?;
        Ok(Self::Graph(GraphCase {
            versions,
            roots,
            edges,
            left: input.int_in_range(0..=mask)?,
            right: input.int_in_range(0..=mask)?,
        }))
    }
}

fuzz_target!(|case: Scenario| match case {
    Scenario::Graph(graph) => graph::check_graph(&graph),
    Scenario::Peer(edit) => graph::check_peer_edit(&edit),
    Scenario::Scoped(graph, scopes, edited, change) =>
        graph::check_scopes(&graph, &scopes, edited, change),
    Scenario::Recovery(pins, group, reverse) => recovery::check_repair(pins, group, reverse),
});
