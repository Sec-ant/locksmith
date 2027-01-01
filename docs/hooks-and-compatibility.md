# Hooks and compatibility details

This reference covers the embedded `pnpmfile` runtime, hook verification during merges and repairs, workspace discovery rules, and pnpm version edge cases. For installation and command usage, see the [README](../README.md).

## Embedded pnpmfile runtime

Workspace validation, revision repair, convergence, and the Git merge driver share an embedded QuickJS runtime. Projects without hooks skip runtime initialization.

When these commands read workspace manifests, they apply the project's `packageExtensions` and the applicable pnpm-supplied project fixes before `readPackage`. For example, pnpm 11.24 adds `unplugin@^3.3.0` to `@nuxt/vite-builder@4.5.2`. Starting with pnpm 11.28.1 on the 11.x line, that fix applies only to published dependencies. Setting `ignoreCompatibilityDb` disables pnpm's project fixes and keeps the workspace's own extensions active. Callers of `merge --context` supply the effective manifests, including any additions or removals made by their hooks.

The runtime loads CommonJS and ES modules, runs asynchronous `readPackage` hooks, and supports Node path operations plus read-only UTF-8 file access inside the selected workspace root (up to 64 MiB per file). Workspace TypeScript helpers require a `node` executable on `PATH` with `node:module.stripTypeScriptTypes` (Node 22.13+ on the 22.x line, or Node 23.2 and later). locksmith uses it to strip erasable types, then runs the helper inside QuickJS under the same file boundary.

A project-configured `global-pnpmfile` must resolve inside the selected workspace root. Git operations read imported helpers from the target revision. The host supports `updateConfig` and `preResolution` when their inputs are available, and checks `afterAllResolved` against the resulting lockfile.

locksmith reports an error before writing when:
- A CommonJS hook synchronously calls `require()` on an ES module (which requires the native Node loader).
- A hook needs extra pnpm install state, mutates an already-resolved lockfile, or calls unavailable Node APIs.

Manifests passed through explicit `--context` files are already treated as effective and bypass workspace hook execution.

## Hook verification in merges and repairs

### Git merge driver

The merge driver runs the merged workspace's `pnpmfile` on its package manifests. When a `readPackage` hook can alter published dependencies, the driver reuses existing records across unrelated edits only if both revisions use the same pnpm version and the driver proves the same local CommonJS hook derives those changes solely from each package manifest.

If a hook reads literal fields from a local JSON file, reuse requires matching tracked inputs and a verified JSON source. Other `readPackage` hooks require verified package records in the input lockfiles; if those records are missing from all three inputs, regenerate the lockfile with pnpm. A hook that only checks the final lockfile still runs after the merge. When Git pauses, `merge --context` can supply effective workspace manifests and settings directly.

### Revision repair

`repair` runs the revision's `pnpmfile` on workspace declarations and on original registry manifests fetched with `--allow-network`.

Recovering a published snapshot from a parent commit lockfile (or a parent lock supplied through `--context`) requires compatible hook inputs. For example, an edited helper file can change a snapshot even when the `pnpmfile` checksum is unchanged.

When you combine a Git revision with `--context FILE`, `repair` uses the supplied effective manifests for workspace importers. If the revision's hooks match the context, `repair` checks the final lockfile with any `afterAllResolved` hook before writing, including during offline repair. It replays `readPackage` on the revision's original workspace manifests when a fetched publication or final lockfile hook depends on that session state.

A standalone lockfile has no revision hook source. For a workspace without a root manifest, set `"rootless": true` in the explicit repair context.

## Workspace discovery and pnpm version rules

### Workspace links and member discovery

During `validate --workspace`, a `workspace:` dependency must carry a local pin:
- A relative `workspace:` link must point to the declared path, which pnpm allows to be absent from the checkout.
- A named `workspace:` dependency must resolve to a member with the declared name that satisfies any explicit version range.

Some pnpm releases reuse a frozen link after its target changes. Member discovery follows matching directory symlinks, including links whose targets sit outside the glob's starting directory.

When checking permission cleanup on pnpm 12.31, `converge` counts direct link aliases and reads the target package name only within the configured workspace boundary. Use `--workspace-root` to include a linked package outside the lockfile directory. A link present only in a snapshot does not keep a permission rule in use.

By default, hooks load inside the lockfile directory and workspace globs start there. During `driver setup`, `driver run`, `converge`, revision-based `repair`, `inspect`, and `validate --workspace`, pass `--workspace-root <DIR>` to allow parent-relative workspace paths up to that ancestor. With `-C`, the CLI resolves `DIR` relative to the selected directory. For the Git driver, the chosen ancestor must contain the lockfile and lie inside the Git worktree. `driver setup` records it relative to the worktree root so the same configuration works in linked worktrees.

A workspace with `pnpm-workspace.yaml` may omit its root `package.json`. When a workspace omits `packages` and the pnpm version is unknown, locksmith selects only the root package. Projects that rely on pnpm's pre-10.5 recursive default should declare their pnpm version in `packageManager`.

### Fresh vs. frozen install checks

In a merge gate, validate the final candidate lockfile. `validate` checks every recorded snapshot, including records unused by the workspace, while `pnpm install --frozen-lockfile` also checks package availability and integrity.

Contextual `merge` and `repair` first check the recorded directory against the final workspace declaration. Adding a higher matching version or a second copy of a package leaves a valid link in place. Fresh selection ranks versions only when there is no eligible recorded directory. On pnpm 12.26 and later, a catalog entry for a workspace link records the original selector in both `specifier` and `version`. An explicit link in the importer can also stand on its own without a catalog entry.

pnpm 12.30 and 12.31 can select a prerelease for `workspace:x` on a fresh install, then reject the same link on a frozen install. `validate --workspace` checks the original range. Use `workspace:*` to allow a prerelease in both checks.

Mixed `ignoredOptionalDependencies` rules can differ between fresh and frozen installs. For example, pnpm 11.21+ on the 11.x line keeps `is-number` on a fresh install with `["*", "!is-number"]`, then rejects that lockfile on a frozen install. locksmith's writing commands preserve the fresh resolution, while `validate --workspace` follows the frozen check for the workspace's pnpm version. This includes the extra pnpm 12.10+ settings when `lockfile.includeResolutionSettings` is enabled and `lockfile.integrityTarget` in pnpm 12.15+.
