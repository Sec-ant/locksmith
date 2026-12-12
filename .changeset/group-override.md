---
default: patch
---

# Match the workspace’s pnpm rules for overrides and peers

Match dependency-group overrides against the group declared in the manifest on pnpm 12.17 and later. Use strict workspace and override range parsing from pnpm 12.22. When selectors overlap, follow pnpm’s subset precedence from 11.28.13 on the 11.x line and 12.22 on the 12.x line.

Check competing `file:` overrides relative to the lockfile in `converge`, `repair`, and `validate --workspace`. Use `validate --workspace --allow-network` when choosing an archive requires the published dependency group and range. Rust callers can supply the same evidence through `converge_in`, `RepairInput::with_lockfile_dir`, and `Lockfile::validate_workspace_with`.

Keep compatible workspace pins when resolving peer cycles. Restore an orphaned dependency tree only when its shared packages and snapshots still match. Check ownership only for disputed snapshots and reuse verified providers until a relevant dependency or alias changes.

Match pnpm 12 peer checks for 0.x prereleases, combined comparators and the wildcard bounds introduced in 12.28. In `inspect --json`, `peerPolicy` stays `pnpm12` and `peerRangePolicy` identifies the specific comparison rules from 12.22 onward.
