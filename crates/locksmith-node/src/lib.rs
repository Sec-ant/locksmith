//! Node-API bindings for the in-memory engine. File and Git operations use the CLI.
#![warn(missing_docs)]

mod addon;
mod diagnostic;
mod options;
mod worker;

pub use addon::{
    DependencyClosure, ParsedLockfile, converge, dependency_closure, inspect, inspect_peers, merge,
    parse, plan_convergence, repair, validate,
};
pub use worker::Job;
