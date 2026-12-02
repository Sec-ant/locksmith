# Build merge context

Run `locksmith merge --context` from the affected pnpm workspace root so registry lookups use its `.npmrc`. Use the same `base`, `ours`, and `theirs` revisions for both the lockfiles and the source configurations.

- **Two-branch merge**: use the common ancestor, `HEAD`, and the incoming tip (`MERGE_HEAD` during a paused merge).
- **Paused rebase (single-parent commit)**: use `REBASE_HEAD^`, `HEAD`, and `REBASE_HEAD`. During a rebase, stage 2 is the target branch plus already-replayed commits, and stage 3 is the commit being replayed.
- **Final inputs**: read the resolved worktree. Include the root `package.json` under `"."` and each workspace member's `package.json` under its path relative to the workspace root. Keep the root manifest's `packageManager` field when present.

Template for a single-package workspace with no pnpm settings or patches:

```json
{
  "target": "ours",
  "manifests": {
    ".": { "dependencies": { "is-number": "7.0.0" } }
  },
  "configurations": [{}, {}, {}],
  "configuration": {},
  "patches": {}
}
```

- `target`: `"ours"` or `"theirs"`; breaks ties between valid pins (use the intended mainline side when known).
- `configurations`: effective pnpm settings for `[base, ours, theirs]` in order. During a pnpm upgrade, copy each revision's root `packageManager` string into its entry so Locksmith selects peer bindings for the matching pnpm version.
- `configuration`: final merged pnpm settings (including `catalogs`, `overrides`, and `packageExtensions` where present). The Git driver merges `package.json`'s `pnpm` field, recognized legacy `.npmrc` settings for pnpm <11 (or unspecified version), and `pnpm-workspace.yaml` in that order. Keep registry credentials in the normal `.npmrc` auth config.
- `patches`: map each configured `patchedDependencies` path to its final file contents (omit when unused).

For custom `.pnpmfile` hooks, the driver records hook contents by path in `pnpmfileChecksum`. See [crates/locksmith-cli/src/workspace/mod.rs](https://github.com/Sec-ant/locksmith/blob/main/crates/locksmith-cli/src/workspace/mod.rs) for exact settings resolution.
