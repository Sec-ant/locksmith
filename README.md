# locksmith

locksmith merges and validates pnpm lockfiles in formats 9.0 and 13.0, keeps unrelated dependency changes out of your diff, and traces peer dependency issues to the workspaces they affect.

When `pnpm-lock.yaml` conflicts during a merge or rebase, regenerating it with pnpm can change unrelated versions and peer bindings. Even a routine dependency edit can alter how pnpm resolves peers in other workspace projects.

locksmith operates directly on the lockfile graph and reuses compatible versions and peer bindings. It runs offline by default. `repair` returns a healthy lockfile byte-for-byte. `merge` and `converge` reuse unchanged source blocks and normalize ordering or formatting only where assembly requires it.

| Starting point                                                                      | Command                                                   |
| ----------------------------------------------------------------------------------- | --------------------------------------------------------- |
| Two branches changed the lockfile                                                   | [`merge`](#merge-two-branches)                            |
| You edited dependencies and `pnpm install` changed more than you expected           | [`converge`](#reduce-changes-after-an-install)            |
| Git already merged the lockfile, but some records are duplicated, stale, or missing | [`repair`](#repair-an-already-merged-lockfile)            |
| You want to check a lockfile for errors or compare it with the workspace             | [`validate`](#validate-a-lockfile)                        |
| You want to trace a peer warning or find packages with multiple locked instances    | [`inspect`](#inspect-peer-bindings-and-package-instances) |

## Install

Install `es-locksmith` as a dev dependency to get both the `locksmith` CLI and the Node.js API. Prebuilt binaries ship for Node.js 22+ on macOS, Windows, and Linux (glibc 2.28+ or musl), on x64 and arm64.

```sh
pnpm add -D --save-exact es-locksmith
pnpm exec locksmith --help
```

For a shared installation at a pnpm workspace root, use `pnpm add -Dw --save-exact es-locksmith`.

On macOS or Linux, you can also install the CLI with Homebrew:

```sh
brew tap sec-ant/locksmith https://github.com/Sec-ant/locksmith.git
brew install sec-ant/locksmith/locksmith
```

To build from a checkout with Rust 1.100.1+, run `cargo install --locked --path crates/locksmith-cli` from the repository root. In `package.json` scripts or after a Homebrew or Cargo install, invoke `locksmith` directly.

## Agent skill

The [locksmith skill](/skills/locksmith/SKILL.md) guides lockfile merges, repairs, convergence, and inspection. Install the CLI above and add `skills/locksmith/` to your agent's skills.

Try asking “Resolve the `pnpm-lock.yaml` conflict in this rebase.” The skill reads workspace context when available and enables registry lookups as needed. Say “offline” to skip network access.

## Merge two branches

Pass the common ancestor, your lockfile, and the incoming lockfile in that order. This command works outside a Git repository.

```sh
pnpm exec locksmith merge base.yaml ours.yaml theirs.yaml > merged.yaml
```

Without workspace context, locksmith runs a three-way graph comparison and reports a conflict when a reachable record disagrees. When both branches edit the same dependency, the final workspace manifests decide which version to keep. The Git driver collects those manifests automatically; scripts can pass them with `--context FILE` (see [Merge context](/docs/design.md#merge-context)). A contextual merge starts from a source lockfile with compatible recorded settings and reports any setting mismatch that requires a regenerated lockfile.

### Configure the Git merge driver

Add this line to the repository's `.gitattributes` and commit it:

```gitattributes
/pnpm-lock.yaml merge=locksmith
```

Then register the driver once per clone (requires Git 2.38+):

```sh
pnpm exec locksmith driver setup --apply
```

`driver setup --apply` writes `merge.locksmith.name` and `merge.locksmith.driver` to the repository's local Git config. It uses `node_modules/.bin/locksmith` in the current directory or in the nearest pnpm project within the same Git worktree. When no matching local executable is available, it records the bare name `locksmith`. With `--global`, it writes to your user-wide Git config and defaults to the bare name even when the project has a local executable. Git resolves that name through `PATH` when the driver runs. Use `--bin <PATH>` to select the executable in either scope.

Omit `--apply` to preview the Git commands. Use `--allow-network` to enable registry lookups during a merge. For a nested lockfile, `--lockfile <PATTERN>` prints the matching `.gitattributes` entry. If its first directory starts with a hyphen, rerun `driver setup --apply` with the original scope, executable (`--bin`) and network setting (`--allow-network`) to refresh an existing driver configuration.

If a nested lockfile references sibling packages, run `locksmith driver setup --apply --workspace-root .` from their common ancestor inside the Git worktree. The default boundary is the directory containing each lockfile.

During merges and rebases, Git calls the driver when the lockfile needs a three-way merge. The driver validates a clean text merge against the merged workspace. New dependency subtrees can reuse compatible ordinary dependencies and automatically installed peers from the preferred branch. The driver preserves one-sided importer upgrades and returns the original text, including comments, when the graph needs no edits. If the text conflicts, a check fails or an active `pnpmfile` requires hook execution, locksmith resolves dependencies using the original three lockfiles and the merged workspace. Mainline preference breaks ties during that resolution. For hook verification limits, see [Hooks and compatibility](/docs/hooks-and-compatibility.md#git-merge-driver).

By default, the driver treats `origin/HEAD` as mainline and falls back to `ours` on ties. Override the mainline ref per clone with:

```sh
git config --local locksmith.mainline refs/heads/trunk
```

If Git pauses on the lockfile, resolve any project files named in the diagnostic, then open `pnpm-lock.yaml`. Fix any conflict markers, or review the reported dependency when the text merged cleanly. Stage the resolved files with `git add` and continue the merge or rebase.

## Reduce changes after an install

After editing dependencies or changing the pinned pnpm version (including minor or patch upgrades), run `pnpm install` as usual. From the workspace root, pass the Git ref that holds the pre-edit lockfile and manifests:

```sh
pnpm exec locksmith converge origin/main --diff
pnpm exec locksmith converge origin/main --write
```

`converge` keeps the changes your edit requires and restores earlier versions and peer bindings wherever the new declarations still accept them. Both the baseline lockfile and the installed lockfile must match the manifests and settings they came from. Convergence includes generated workspace members that match the workspace globs and appear in either lockfile. When Git has no earlier manifest for an importer, the baseline importer supplies its post-override specifiers. Use `--verbose` to compare the number of new snapshots and package releases before and after convergence, including how many new snapshots use a release already in the baseline. Use `--check` in CI to exit with `1` if the lockfile can be converged further. See the [convergence design](/docs/design.md#4-converge) for selection rules and a worked example.

### Review what changed

```sh
pnpm exec locksmith converge HEAD --diff --explain
pnpm exec locksmith converge HEAD --check --report decisions.json
```

`--diff` compares the installed file with the proposed file. `--explain` also shows what survives relative to the baseline, including dependency changes when the diff is empty. It writes a summary to stderr. `--report FILE` writes a separate versioned JSON report. `--json` prints both the proposed YAML and the report as `{ yaml, report }` instead of the usual YAML.

A changed range can exclude the old version while allowing several replacements. By default locksmith follows the installed choice in that case. To compare compatible assignments already present in the graph, use `--strategy stable`. It can change an in-range version. Review the result before writing.

```sh
pnpm exec locksmith converge HEAD --strategy stable --explain --diff
pnpm exec locksmith converge HEAD --keep-installed apps/web:react --write
```

When manifests, resolution settings and direct pins stay unchanged, `converge` preserves transitive version updates, including fixes from `pnpm audit --fix=update`. It also keeps newly satisfied required peers and respects `autoDedupe` when pnpm has consolidated compatible releases.

For an intentional direct update or a transitive fix mixed with other dependency edits, use `--keep-installed IMPORTER:DEPENDENCY` on the direct dependency that brings in the update. For example, `--keep-installed .:rehype-parse` protects an update to `parse5` under `rehype-parse` at the workspace root. Repeat the flag for independent updates. For a catalog dependency, the request also keeps its installed catalog entry. Other consumers follow that entry when the project's pnpm version requires it. See [selection and reporting](/docs/design.md#selection-and-reporting) for the search limits and what the evidence establishes.

Review security updates with `--diff --explain` and run `pnpm audit` on the final lockfile. The lockfile records selected versions without identifying which changes address advisories.

## Repair an already merged lockfile

A clean Git text merge can still leave duplicate records, stale importer declarations, or references to missing snapshots. From the workspace root, repair the committed lockfile (`HEAD` by default, or pass a Git `[REF]`):

```sh
pnpm exec locksmith repair --diff
pnpm exec locksmith repair --write
```

`repair` checks dependencies reachable from the workspace projects and reuses valid pins. By default, it leaves unrelated unreachable records untouched and returns a healthy lockfile byte-for-byte; pass `--no-orphans` to prune unreachable records or run `locksmith validate` to check every record in the file.

When a record is missing, `repair` recovers it from agreeing parent commits or, with `--allow-network`, from registry metadata. For standalone lockfiles outside Git, pass a file path with `--context FILE`. If available evidence leaves a dependency unresolved, `repair` reports it on stderr and leaves stdout empty. See [Revision repair](/docs/hooks-and-compatibility.md#revision-repair) for `pnpmfile` replay, parent hook inputs, and rootless workspaces.

## Validate a lockfile

Run `locksmith validate [FILE]` (defaults to `pnpm-lock.yaml`) to check YAML structure, duplicate keys, and internal references offline.

Standalone validation uses the pnpm version recorded in the bootstrap document for patch selection. pnpm 12.30 accepts larger numeric bounds in patch ranges. If the lockfile omits the runner version, pass the exact version with `--pnpm-version 12.30.1`. For an unpinned v9 lockfile, validation requires any binding implied by a unique legacy match and rejects an unpatched snapshot if multiple legacy selectors could apply.

Add `--workspace` to also verify that workspace members, dependency declarations, recorded settings, patches, and active `pnpmfile` outputs match the lockfile:

```sh
pnpm exec locksmith validate --workspace
```

The workspace check reads local files, works outside Git, and never installs packages. It exits with `1` on a mismatch and `2` if a hook is unavailable or an input is unsupported. In a merge gate, validate the final candidate lockfile; `pnpm install --frozen-lockfile` still checks package availability and integrity.

On POSIX, write a transitive override such as `file:a:/../x.tgz` as `file:./x.tgz`. Starting with pnpm 11.29 in the 11.x line and 12.23 in the 12.x line, a frozen install can interpret `a:` as a drive and look for a different archive. `locksmith` reports the affected dependency when it cannot verify the intended archive.

When the competing overrides point to the same archive, an unrestricted selector such as `host>leaf@*` can verify it offline. If the rules point to different archives or depend on a range such as `host>leaf@^1`, `locksmith` may need the original dependency group and range to check which archive a clean install would select.

Use `locksmith validate --workspace --allow-network` to fetch that declaration on demand. The published distribution must match the lockfile integrity. `locksmith` uses the declaration before package extensions or `readPackage` hooks change it. For a patched host, `locksmith` also verifies that the patch leaves its `package.json` unchanged.

Workspace validation, revision repair, convergence, and the Git driver share an embedded QuickJS runtime for `pnpmfile` hooks. See [Hooks and compatibility](/docs/hooks-and-compatibility.md) for sandbox boundaries, `workspace:` link rules, and fresh-vs-frozen pnpm version differences.

## Inspect peer bindings and package instances

Run `pnpm exec locksmith inspect [FILE]` for a text report, or pass `--json` for structured output:

```sh
pnpm exec locksmith inspect
pnpm exec locksmith inspect --json
```

```text
2 workspaces, 2 package records, 2 of 2 snapshots reachable
1 peer finding group

out of range  react-dom@18.3.1 requires react ^18.3.1, bound to react 19.0.0
  1 instance, 1 direct workspace, 2 reachable workspaces
  packages/ui -> react-dom@18.3.1(react@19.0.0)
```

Inspection runs offline against the lockfile and adjacent workspace settings and applies peer rules returned by the workspace's `updateConfig` hook. For a linked provider or a local `file:` directory with no version in the lockfile, it reads `package.json` from the directory the consumer loads. This includes publish directories inside the inspection boundary, even when they are outside the workspace member list. For a standalone lockfile, pass `--pnpm-version` (for example `--pnpm-version 10.33.2`) to select the peer resolver policy explicitly.

If a local provider's manifest is missing or unreadable, `inspect` keeps the other findings and reports the provider version as unknown. If the file is readable but malformed, `inspect` reports its path on stderr and exits with code 2 without emitting a partial report.

For pnpm 12, JSON reports keep `peerPolicy` set to `pnpm12`. The optional `peerRangePolicy` field reports `pnpm12Strict` (12.22–12.27), `pnpm12UpdatedWildcards` (12.28–12.29), or `pnpm12NpmRanges` (12.30 and later in the 12.x line). Earlier versions use the original pnpm 12 rules and omit the field.

Each finding includes the requester's declared range, locked bindings, matching versions already in the lockfile, direct and reachable workspaces, and a shortest example path across dependencies, optional dependencies, and each starting workspace's dev dependencies. The report also flags packages with multiple locked releases or instances, external links outside the workspace graph, exemption rules, and missing evidence for unknown findings.

## Scripting contract

- **Output modes**: `merge`, `converge`, and `repair` write YAML to stdout on success and accept `-o`/`--output`. `converge` and `repair` also accept `-w`/`--write`, `--diff`, and `--check`. `driver run` writes the merged result atomically to Git's `OURS` file. `inspect` writes to stdout and exits `0` even when it finds peer issues.
- **Shared flags**: Pass `--no-orphans` (`converge`, `repair`, `validate`) to prune or reject unreachable `snapshots` and `packages`. Pass `--canonical` (`merge`, `converge`, `repair`, `validate`) to emit or enforce the canonical pnpm layout for the file's format while preserving `overrides` order. Use `validate --pnpm-version <VERSION>` to target a specific pnpm version. Pass `-C`/`--directory <DIR>` to run in another directory. For `driver`, `converge`, revision-based `repair`, `inspect`, and `validate --workspace`, use `--workspace-root <DIR>` to allow parent-relative workspace paths, such as Rush subspace members.
- **Diagnostics**: Errors and TTY progress go to stderr, controlled via `-q`/`--quiet`, `-v`/`--verbose`, `--color`, `NO_COLOR`, and `FORCE_COLOR`.
- **Exit codes**: `validate` is silent on success (`0`) in text mode or prints JSON with `--json` / `--format json`, exits `1` on invalid content or workspace mismatch, and exits `2` when it cannot complete the check (including unsupported lockfile versions). Other commands exit `1` on a conflict, unresolved dependency, unmet peer requirement, or `--check` mismatch, and `2` on other errors. If semantic merge fails, `driver run` writes Git's text merge to the lockfile and exits `1` so Git keeps the file unmerged; it exits `2` if it cannot run or write.
- **Shell helpers**: Generate shell completions with `locksmith completions <shell>` and roff manual pages with `locksmith man [command]`.

## Optional registry access

With a complete Git clone, locksmith works offline by default. In a partial clone, Git may fetch missing objects from its remote.

Contextual `merge`, `converge`, `repair`, `validate --workspace`, and `driver run` accept `--allow-network` to query the configured registry for missing package metadata. A contextual merge collects independent missing workspace and transitive versions before retrying resolution. The CLI uses your project's registry settings and credentials, respects release-age and version-selection settings, and caches metadata for the command. Package installation remains pnpm's job.

When `supportedArchitectures.resolve` matches the lockfile, pnpm's frozen check and `validate --workspace` allow missing optional dependencies. `converge` can preserve an unchanged omission from the baseline. For a new or changed declaration, or when `merge` or `repair` has no earlier manifest to compare, use `--allow-network` if locksmith requests the selected release. Its platform requirements determine whether the dependency can be omitted.

## Node.js API

Workspace helpers invoke the bundled CLI and return YAML or reports without modifying the working tree:

```js
import { convergeWorkspace } from 'es-locksmith'

const yaml = await convergeWorkspace('origin/main', { cwd: process.cwd() })
```

`convergeWorkspace(ref, options?)` compares a Git ref against an installed worktree. `repairWorkspace(ref?, options?)` repairs a committed lockfile (`HEAD` by default). Both accept `cwd`, `signal`, `allowNetwork`, `noOrphans`, and `canonical`. `inspectWorkspace({ cwd?, signal? })` inspects a workspace on disk, and `getCliPath()` returns the bundled CLI executable path.

For a proposal with its report, call `planWorkspaceConvergence(ref, options?)` or `planConvergence(baseline, candidate, changes, options?)`. Both return a promise for `{ yaml, report }`. These functions and their YAML-only counterparts accept `strategy: 'stable'` and `keepInstalled: [{ importer: 'apps/web', name: 'react' }]`.

For in-memory work, `merge(base, ours, theirs, context?, options?)`, `converge(baseline, candidate, changes, options?)`, `repair(yaml, context)`, `validate(lock, options?)`, `inspect(lock, options?)`, `inspectPeers(lock, options?)`, `dependencyClosure(lock, importer, options?)`, and `lockfile.toYaml(options?)` call the Rust engine directly. Supply workspace manifests, effective pnpm settings, patch contents, and registry evidence in the context. Pass raw YAML to contextual `merge` or `repair` to allow duplicate-key recovery. `FormatOptions` and `ValidateOptions` accept `canonical` and `pnpmMajor`, and `validate` also accepts `noOrphans`. Pass `{ pnpmVersion: "12.30.1" }` to `parse`, `validate`, or `dependencyClosure` to select patch rules before decoding compact references.

For contextual `merge`, `configurations` describes the base, ours, and theirs inputs in that order. If a branch was installed with a different pnpm version from its bootstrap pin, set `packageManager` in that branch's entry. The separate `configuration` describes the final workspace.

For `converge`, the workspace's `packageManager` setting takes precedence over an exact root declaration, followed by the parsed handle's `pnpmVersion` and the recorded bootstrap pin. With matching bootstrap pins, the candidate configuration applies to both inputs unless you supply `baselineConfiguration`. If the effective runner differs from the pin retained in the returned YAML, pass its `pnpmVersion` when reading that YAML again.

When upgrading to pnpm 12.30, generate the candidate with the selected version of pnpm. A v13 catalog range or tag needs an explicit version even when every consumer links to a workspace package. With matching bootstrap pins and no `baselineConfiguration`, `converge` can read the older link-only shorthand from a baseline pinned to a pre-12.30 native runner. The same input rules apply to YAML and parsed handles.

Use `parse(yaml)` to reuse a parsed lockfile across calls. In-memory errors expose `code` and `details`, including conflict paths and requests for missing registry metadata. Both ESM and CommonJS are supported. See the [TypeScript API](/npm/index.d.ts).

## Rust API

Add the library with `cargo add es-locksmith` and import it as `locksmith` ([crates.io](https://crates.io/crates/es-locksmith)).

Rust callers invoke `merge`, `converge`, `repair`, `Lockfile::validate`, `inspect`, and `inspect_peers` on in-memory inputs, with `FormatOptions` and `ValidateOptions` controlling canonical formatting and orphan checks. Use `Lockfile::parse_for_pnpm(yaml, Some(&version))?` to select patch rules before decoding a standalone lockfile. Use `lock.with_pnpm_version(&version)?` to change the selection on an existing handle. Callers supply manifests, workspace configuration, and optional registry metadata. The library performs no I/O.

Use `Convergence::new(&baseline, &candidate, &changes, options)` to configure `.strategy(ConvergeStrategy::Stable)` or `.keep_installed("apps/web", "react")`. Call `.plan()?` for a `ConvergePlan` containing the lockfile and report, or `.resolve()?` for the lockfile alone.

Use `converge_in` with `FileRoots` to compare absolute `file:` selectors with pins relative to the lockfile directory. Providing the home directory also allows matching transitive `~/` selectors on pnpm 9–10, 11.x before 11.29, and 12.x before 12.23. The CLI supplies these directories automatically.

```rust
use locksmith::{Lockfile, LockfileError, merge};

fn main() -> Result<(), LockfileError> {
    let base = Lockfile::parse("lockfileVersion: '9.0'\nimporters: {app: {}}\n")?;
    let ours = Lockfile::parse("lockfileVersion: '9.0'\nimporters: {app: {}, lib: {}}\n")?;
    let merged = merge(&base, &ours, &base, None)?;
    assert!(merged.project().unwrap()["importers"].get("lib").is_some());
    Ok(())
}
```

Run `cargo doc -p es-locksmith --no-deps --open` from a checkout for full API docs. For the data model and algorithms, see [How locksmith works](/docs/design.md).

## Performance

[CodSpeed](https://app.codspeed.io/Sec-ant/locksmith) tracks simulated CPU work and memory for the file-based benchmarks. Pull requests that change the Rust build, source, or benchmark inputs also run wall-clock comparisons, including loopback-registry workloads. To time the commands locally, install hyperfine and run `just bench`. See [Benchmarks](/CONTRIBUTING.md#benchmarks) for workload details.

## Compatibility and limits

- locksmith detects `lockfileVersion` per document. The same commands work with `9.0` (the default in pnpm 9–12) and `13.0` (opt-in on pnpm 12.19+, the default in pnpm 13 alpha). A v9 environment document can precede a v13 project.
- On pnpm 12, set `lockfile.format` to `v13` in `pnpm-workspace.yaml` and run `pnpm install` to migrate. `--canonical` formats the existing version. An unchanged v13 document keeps its source text. Edits rewrite the document in pnpm's compact flow style, which drops comments in that document.
- locksmith never installs packages. Run `pnpm install` for that.
- The library performs no I/O. The CLI reads project files, Git, and the registry.
- Registry access is opt-in with `--allow-network`. For project-backed lookups, the CLI follows the selected pnpm release's registry settings. If the release is unknown and competing default registries would route a needed lookup differently, declare `packageManager` or make the configured default URLs agree. With `merge --context` or `repair --context`, the applicable registry environment variable takes precedence over the supplied default registry. A configured scope route takes precedence over that default.
- Git-backed commands (`converge`, revision-based `repair`, and the Git driver) require Git 2.38 or later.
- Writing commands finish assembling and checking their result before writing YAML. Use `validate` to check every record in a lockfile, including records outside repair scope.
