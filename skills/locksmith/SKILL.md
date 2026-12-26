---
name: locksmith
description: >-
  Use when the requested work targets an existing pnpm-lock.yaml. Read the relevant workflow
  in SKILL.md before choosing which repository inputs to inspect for a merge, convergence,
  graph repair or validation, dependency or peer tracing, or Git merge-driver setup.
  For another lockfile or a package installation, use the corresponding package manager.
---

# locksmith

locksmith edits `pnpm-lock.yaml` as a dependency graph (`lockfileVersion` 9.0 or 13.0, detected per document) and keeps every pin and peer binding that the workspace declarations still accept.

| Task | Command |
| --- | --- |
| Resolve a lockfile merge or rebase conflict | `locksmith merge` (or Git driver) |
| Reduce unrelated diff after `pnpm install` | `locksmith converge <baseline_ref>` |
| Fix stale, duplicate, or missing records after a clean merge | `locksmith repair [ref]` |
| Check lockfile syntax, references, or workspace alignment | `locksmith validate [--workspace]` |
| Trace peer warnings or multiple locked instances | `locksmith inspect --json` |

## Shared rules

- **Workspace discovery**: Locate the pnpm workspace that owns the lockfile, check `git status --short`, and review manifest, configuration, and patch changes first. For `converge`, revision-based `repair`, `inspect`, and `validate --workspace`, pass `--workspace-root <DIR>` when workspace inputs ascend above the lockfile directory (for example, Rush subspaces).
- **CLI availability**: From the workspace root, use `./node_modules/.bin/locksmith` when the project has installed `es-locksmith`. Use that executable for the commands below. For a Homebrew or Cargo installation, use `locksmith` on `PATH`. Verify the executable with `--version`. See the [installation instructions](https://github.com/Sec-ant/locksmith#install).
- **Scratch directory**: Put extracted inputs and candidate outputs in an absolute scratch directory (`scratch=$(mktemp -d)`). Verify candidates before copying them into the worktree, then clean up scratch files.
- **Network access**: Pass `--allow-network` by default where supported so locksmith can fetch missing release metadata using the project's registry settings and credentials. Omit it when the user or environment requires offline operation.
- **Formatting and orphans**: Pass `--no-orphans` (`converge`, `repair`, `validate`) to prune or reject unreachable `snapshots` and `packages`. Pass `--canonical` (`merge`, `converge`, `repair`, `validate`) to emit or enforce the canonical pnpm layout for the file's format while preserving `overrides` order.

## Inspect peer bindings

Run `locksmith inspect --json` from the workspace root (or pass a standalone lockfile with `--pnpm-version <VERSION>`). Read each finding's declaration and binding alongside `examplePath` (`null` means unreachable from any workspace). Check `reason` on `unknown` findings, and treat `matchingVersionsInLock` as review candidates.

## Validate a lockfile

Run `locksmith validate "$lockfile"` (defaults to `pnpm-lock.yaml`) for an offline check of YAML structure, duplicate keys, and internal references. Add `--workspace` to also verify workspace members, dependency declarations, recorded settings, patches, and active `pnpmfile` outputs without installing packages. Because `--workspace` reads files beside the target lockfile, place a scratch candidate beside matching workspace inputs before validating it.

For a standalone pnpm 9 lockfile, pass the project's version with `--canonical --pnpm-version <VERSION>`. With `--workspace --canonical`, locksmith infers the pnpm version from the root manifest and the version recorded in the lockfile.

Both modes run offline and accept `--json` / `--format json`. Exit `0` means valid, `1` means invalid content or a workspace mismatch, and `2` means the check could not complete (for example, an unavailable hook, unsupported runtime input, or unsupported lockfile version). In a merge gate, validate the final merge candidate; `pnpm install --frozen-lockfile` still checks package availability and integrity.

## Resolve a merge or rebase

Use `git rev-parse --show-toplevel` to locate the checkout (works in linked worktrees). For a pending merge or rebase, run `git ls-files -u -- "$lock_path"` with the repo-relative path. Resolve conflicts in `package.json`, `pnpm-workspace.yaml`, `.npmrc`, and patches before selecting pins.

For a worktree-only fix, copy the verified candidate to the lockfile and leave unmerged index stages intact. Run `git add` or continue the merge/rebase only when explicitly asked.

When stages 1, 2, and 3 exist, extract them into `$scratch` (Git uses the same stage order during rebase):

```sh
git show ":1:$lock_path" > "$scratch/base.yaml" &&
git show ":2:$lock_path" > "$scratch/ours.yaml" &&
git show ":3:$lock_path" > "$scratch/theirs.yaml"
```

Outside a pending operation, use the common ancestor and both branch tips. Prefer a contextual merge whenever workspace inputs exist; read [references/merge-context.md](references/merge-context.md) to construct `context.json`.

Run from the workspace root (`$workspace_root`):

```sh
cd "$workspace_root" &&
locksmith merge "$scratch/base.yaml" "$scratch/ours.yaml" "$scratch/theirs.yaml" \
  --context "$scratch/context.json" --allow-network > "$scratch/candidate.yaml"
```

Manual worktree merges require `--context` because only the Git driver derives context from revisions. With three lockfiles alone, run `locksmith merge base.yaml ours.yaml theirs.yaml > "$scratch/candidate.yaml"`; if it reports a conflict, gather the final workspace declarations and retry with `--context`.

If the Git merge driver leaves the lockfile unmerged, read its diagnostic even when the file has no conflict markers.

## Configure the Git merge driver

Preview the attribute rule and Git configuration with `locksmith driver setup`. For a nested lockfile, pass its repository-relative pattern with `--lockfile`. From the repository root, `git check-attr merge -- "$lock_path"` reports the effective rule even when there is no `.gitattributes`.

Add the printed rule to the repository's `.gitattributes`, creating the file if needed and preserving its other rules. Register the driver for the clone with `locksmith driver setup --apply` using the same options as the preview. Linked worktrees share this local Git configuration. Include `--allow-network` when registry lookups are required. Verify the lockfile reports `merge: locksmith`. See [Git driver setup](https://github.com/Sec-ant/locksmith#configure-the-git-merge-driver).

## Reduce lockfile churn after an install

From the workspace root, pick the commit holding the pre-edit lockfile and manifests. After running the project's normal `pnpm install`, run:

```sh
locksmith converge --allow-network "$baseline_ref" -o "$scratch/candidate.yaml"
```

Use `--diff --explain` to preview both the edits and the surviving changes, `--check` in CI, or `--write` to update `pnpm-lock.yaml` in place. For structured review, add `--report "$scratch/decisions.json"`. Check unresolved choices and affected workspaces before applying. Protect an intentional range-compatible update with `--keep-installed IMPORTER:DEPENDENCY`. Use `--strategy stable` when the user wants to minimize installation-order differences among witnessed alternatives. A frozen install checks usability; an unrelated add and removal in a disposable workspace can uncover later churn. Both baseline and installed lockfiles must match their own manifests and settings. For a pnpm major upgrade, use the pre-upgrade baseline and the lockfile installed under the new pnpm version, keeping the exact `packageManager` field in both root manifests. If overlapping `overrides` pick a different release, check their order under the new pnpm version. If convergence rejects an intentional workspace setting, membership, `.npmrc`, or patch change, verify and keep the pnpm-generated lockfile.

## Repair a committed lockfile

From the workspace root, fix stale, duplicate, or missing records after a clean text merge (`HEAD` by default, or pass a commit `[ref]`):

```sh
locksmith repair --allow-network -o "$scratch/candidate.yaml"
```

`repair` reads the lockfile, manifests, and settings at that commit and recovers missing records from agreeing parents (or registry metadata with `--allow-network`). For a standalone lockfile outside Git, pass its path with `--context FILE`. Verify a review-only repair against that same commit, or run `validate --workspace` against uncommitted worktree inputs.

## Review and verify

1. Check exit status: for `merge`, `converge`, and `repair`, exit `1` means a conflict, unresolved dependency evidence, unmet peer policy, or `--check` mismatch; read stderr for the failing input.
2. Inspect the diff against the baseline or stage (`git diff --no-index` exits `1` when files differ) and confirm only intended versions and peer bindings changed.
3. Run `locksmith validate "$scratch/candidate.yaml"` to verify internal references.
4. To verify pnpm's own manifest and settings checks, place the candidate as `pnpm-lock.yaml` in a scratch copy with matching manifests, settings, and patches, and run `pnpm install --frozen-lockfile --lockfile-only --ignore-scripts` (add `--offline` for offline runs). Apply or return the candidate only after verification passes.
