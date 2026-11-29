---
default: major
---

# Add canonical lockfile formatting and orphan checks

Use `--canonical` to format or validate pnpm 9–12 lockfiles while preserving override order. Use `--no-orphans` to prune unreachable snapshots and packages in `converge` and `repair`, or report them in `validate`. Node.js callers can use the corresponding `canonical` and `noOrphans` options.

Rust callers must now pass `ValidateOptions` to `Lockfile::validate` and `Lockfile::validate_workspace`, and `FormatOptions` to `Lockfile::to_yaml`. Pass `Default::default()` to keep the previous defaults. Set `no_orphans: false` in `RepairContext` struct literals to preserve orphan handling. The Node.js `LockfileError` type no longer includes the `UNMET_PEERS` variant.
