## 0.6.7 (2027-01-02)

### Fixes

- Record and check the original catalog declaration for linked packages on pnpm 12.26 and later.
- Write compact v13 peer selectors so repeated paths to a shared provider can fit within pnpm's selector limits.
- Allow pnpm 12.31 to prune unrelated permissions in workspaces with direct links outside the configured root.
- Keep independent child versions when restoring a required peer or a shared provider under `autoDedupe` and update publication times from the final direct dependencies.
- Preserve unrelated pins during convergence when a partial update would leave the old version in use despite `autoDedupe`.
- Preserve live transitive updates when an unrelated, newly installed orphan has a dangling snapshot reference.
- Check the runner's interpretation of numeric npm aliases and the recorded package name before reusing a version.
- Resolve registry tags even when an invalid version key has the same name, and reject manifests whose version differs from the selected release.
- Keep large numeric versions eligible during registry tag fallback and avoid rejecting stable wildcard picks because of invalid prerelease dates.
- Recover missing pnpm v13 packages, individual peer instances and injected directories from compatible parent lockfiles. Keep each workspace's selected providers and report conflicts for the same reference. Read catalog ranges stored as scalars for explicitly injected directories by pnpm versions before 12.30.
- Recover missing package metadata and snapshots from agreeing parent lockfiles for injected workspace dependencies and explicit file catalogs, including aliases. Preserve valid catalog entries written by earlier pnpm versions during repair.
- Keep a valid workspace link during `repair` and contextual `merge` even if another directory offers a higher matching version, and reselect links that fail the runner's range check. Preserve injected directories and their deduplicated links only when the recorded target matches the final workspace declaration.
- Match pnpm's fresh and frozen workspace link checks for ranges such as `workspace:x` and `x` with `linkWorkspacePackages` enabled.
- Prefer the canonical workspace version for exact selectors with large numeric components.

## 0.6.6 (2026-12-26)

### Features

- Explain `converge` decisions and workspace impact, compare witnessed assignments with `--strategy stable`, and preserve intentional updates with `--keep-installed`.

### Fixes

- Accept a verified installed peer context when a provider upgrade changes the peers exposed by a transitive dependency.
- Keep forwarded peer selections consistent when updating providers in pnpm v13 lockfiles.

## 0.6.5 (2026-12-25)

### Fixes

- Rebind transitive peer consumers when a direct provider changes during `repair`, keeping peer-of-peer instances on the selected provider.

## 0.6.4 (2026-12-23)

### Fixes

- Reuse compatible dependency subtrees in `converge`, contextual merges and the Git driver. Keep provider upgrades required by new peers and support pnpm 12.30 ranges, catalog overrides and v13 tool references.

## 0.6.3 (2026-12-13)

### Features

- Support pnpm lockfile format 13.0 across merge, repair, converge, validation, inspection and the Git merge driver.

### Fixes

- Preserve compatible upgrades and comments when the Git merge driver verifies a clean text merge of `pnpm-lock.yaml`.
- Allow `driver setup` and `driver run` to use `--workspace-root` when a nested lockfile references sibling packages.

## 0.6.2 (2026-12-12)

### Fixes

#### Match the workspace’s pnpm rules for overrides and peers

Match dependency-group overrides against the group declared in the manifest on pnpm 12.17 and later. Use strict workspace and override range parsing from pnpm 12.22. When selectors overlap, follow pnpm’s subset precedence from 11.28.13 on the 11.x line and 12.22 on the 12.x line.

Check competing `file:` overrides relative to the lockfile in `converge`, `repair`, and `validate --workspace`. Use `validate --workspace --allow-network` when choosing an archive requires the published dependency group and range. Rust callers can supply the same evidence through `converge_in`, `RepairInput::with_lockfile_dir`, and `Lockfile::validate_workspace_with`.

Keep compatible workspace pins when resolving peer cycles. Restore an orphaned dependency tree only when its shared packages and snapshots still match. Check ownership only for disputed snapshots and reuse verified providers until a relevant dependency or alias changes.

Match pnpm 12 peer checks for 0.x prereleases, combined comparators and the wildcard bounds introduced in 12.28. In `inspect --json`, `peerPolicy` stays `pnpm12` and `peerRangePolicy` identifies the specific comparison rules from 12.22 onward.

## 0.6.1 (2026-12-10)

### Fixes

- Accept a pnpm 12 bootstrap lock with a matching `@pnpm/exe` pin during workspace validation and lockfile updates.
- Preserve each workspace’s concrete peer providers when merging or converging locks with shared snapshot identities, including peer cycles beneath a locally shadowed dependency.
- Show Git's diagnostic when a partial clone cannot fetch a lockfile or workspace manifest.
- Reduce `inspect` memory and version-parsing work by constructing release reports and peer recommendations on demand.
- Merge independent edits to the same importer dependency group and omit the group when both branches' deletions leave it empty.
- Update consumers of nested peer instances when `converge` applies an override to a provider.
- Apply conditional overrides using the selected pnpm version’s range rules in merge and converge, and use a matching installation or the parent’s published declaration when a runner change can alter an optional dependency.
- Preserve pnpm's installed peer binding when multiple projects share a snapshot whose key records only the peer's release.
- Speed up contextual merges with sparse shared peer disputes by querying snapshot ownership without repeatedly traversing overlapping workspace dependency graphs.

## 0.6.0 (2026-12-08)

### Breaking Changes

- Require Rust 1.100.1 or later to build locksmith and use the Rust library. Prebuilt CLI and Node.js packages do not require users to install Rust.

### Fixes

- Use the lowercase locksmith name consistently in CLI help, package descriptions, documentation, and agent skills.

## 0.5.6 (2026-12-07)

### Fixes

- Speed up convergence on large workspaces by limiting dependency and peer updates to affected projects. Preserve unrelated pins, adopt compatible local workspace packages for range edits, and reconnect consumers when a provider's publish directory changes. Handle adding or removing the root importer.
- Speed up dependency graph traversal and orphan pruning while preserving canonical package order and required and optional reachability. Reject non-boolean optional metadata when comparing snapshots.
- Attribute aliased snapshot references to the correct workspaces during inspection and report unrelated invalid references during contextual merge even when duplicate snapshot recovery is needed.
- Speed up lockfile parsing, verification, and YAML rendering while preserving unchanged source spelling and multiline values. Preserve scalar types in ordinary lockfiles, explicit YAML 1.1 documents, canonical output, and duplicate snapshot recovery, including documents with carriage-return line endings.
- Handle spaced and chained override selectors without splitting semantic version comparators. Accept recorded catalog overrides that supply the manifest specifier and reject workspace-relative link targets that cannot be represented.
- Fetch registry metadata with up to eight concurrent workers and avoid redundant progress messages for packages already fetched.
- Discover explicitly included hidden workspace members beneath recursive exclusions, handle directory symlinks that replace tracked files, and reject non-regular manifests during convergence.
- Speed up workspace validation, convergence, and revision repair by avoiding unnecessary directory traversal, reading and parsing manifests in parallel, and batching committed manifest reads through Git with bounded memory use. Git-backed commands now require Git 2.38 or later, matching the existing merge-driver requirement.

## 0.5.5 (2026-12-05)

### Fixes

- Reject unsupported tags in YAML documents with a version directive during contextual merge, including when snapshot keys repeat.
- Verify an out-of-range package-extension pin against the published dependency declaration before using it during convergence. Respect a published range that takes precedence over a link extension. Honor overlapping and removed overrides, and compare relative workspace links by their targets. Check the selected target of a dependency supplied as a peer. Retain a locked release when its published or overridden npm alias tag stays the same, and verify new selections against the registry.
- Converge local workspace overrides whose linked dependency has no snapshot record, including peer dependencies, and reject a link to the wrong workspace target.
- Pass Git merge-driver paths as positional arguments so workspaces in directories starting with a hyphen merge correctly.
- Remove an inherited peer binding when an override replaces its last consumer, while preserving bindings still required by another dependency.
- Speed up orphan checks on workspaces with many linked projects by visiting each importer once.
- Repair duplicate snapshots in rootless workspaces with project-scoped peer bindings.
- Read pnpm environment and project documents separated by a root anchor or a byte order mark before a YAML directive. Preserve comments on unchanged anchored environments during merges, keep document end markers outside reused fields, and repair anchored flow mappings in place.
- Preserve numeric workspace paths when merging lockfiles with duplicate snapshots and reject repeated importer keys.

## 0.5.4 (2026-12-04)

### Fixes

- Convergence preserves ordinary child pins when a retained package gains or loses a peer. Switching from a registry peer to an aliased local directory requires matching locked evidence. Local providers shadow inherited peers, and retained wrappers continue to expose unbound optional peers. Shared snapshots accept equivalent references and derive optionality from the final graph. When configuration is omitted, linked-peer identities use the encoding supported by the input locks.
- Rebind peers supplied by renamed file dependencies during contextual merges, including directories with `@` in their paths.
- Reduce temporary allocations when `inspect` traverses workspace dependencies.
- Exclude leftover build files when packing the npm wrapper and native binaries.
- Reject conflicting registry routes for the same scope before fetching package metadata, regardless of declaration order.
- Keep the original importer pin when peer resolution returns to its starting provider context during a contextual merge.

## 0.5.3 (2026-12-02)

### Fixes

- Guide agents through pnpm lockfile tasks with the project-local `locksmith` CLI and publish the matching command examples on crates.io and npm.

## 0.5.2 (2026-12-02)

### Features

- Accept `str::parse` for `DocumentKind` and `MergeTarget` in the Rust API.

### Fixes

- Read lockfiles whose YAML document start markers share a line with the environment or project mapping.
- Report malformed package metadata at its own key when validating a lockfile that also contains a package with the same base locator.
- Speed up `repair` in workspaces where many projects inherit peer dependencies from the root.
- Return the same exit status for text and JSON output from `locksmith validate --workspace` when the lockfile settings disagree with the workspace.
- Read and repair lockfiles with an explicit `%YAML 1.2` version directive, including two-document locks. Lockfiles that declare document-local tag handles with `%TAG` remain unsupported.

## 0.5.1 (2026-12-02)

### Features

- Run supported pnpmfile hooks in an embedded JavaScript runtime when the CLI reads a workspace or Git revision, including TypeScript helpers with erasable types when Node.js on PATH provides `module.stripTypeScriptTypes`.
- Add `--context FILE` to `repair` (and `RepairInput::apply_effective` / Node `effectiveManifests`) to supply effective manifests after pnpmfile hooks, with an explicit rootless mode for workspaces without a root manifest. Node callers can also mark registry manifests processed by the target workspace with `effectiveRegistryManifests`.
- Add a global `--workspace-root <DIR>` flag so `validate --workspace`, `repair`, and `converge` support cross-directory workspace layouts (such as Rush subspaces without a sibling root `package.json`) while keeping parent-directory traversal bounded to the declared root.

### Fixes

- Keep Git merge conflicts in `driver run` when an active pnpmfile could account for a dependency declaration not supported by any source lockfile.
- Preserve an explicitly recorded registry tarball URL when merging peer instances of the same release with matching integrity.
- Check the pnpmfile checksum recorded in each source lock before reusing its package graph in a contextual merge or repair. Carry the verified checksum into the merged lock.
- Preserve locked versions for unchanged `npm:` alias declarations using release tags such as `latest` in `repair`.
- Repair missing peer snapshots offline when an existing instance witnesses the same artifact and the workspace determines the exact peer bindings.
- Reuse published package records across unrelated edits in Git-based `repair` and lockfile merges when the same local CommonJS hook derives dependency changes solely from each package manifest.
- Match catalog tarballs by their declared URL and package version during validation, repair, and merge. Accept normalized URLs and redirected HTTP(S) downloads with recorded integrity.

## 0.5.0 (2026-11-29)

### Breaking Changes

#### Add canonical lockfile formatting and orphan checks

Use `--canonical` to format or validate pnpm 9–12 lockfiles while preserving override order. Use `--no-orphans` to prune unreachable snapshots and packages in `converge` and `repair`, or report them in `validate`. Node.js callers can use the corresponding `canonical` and `noOrphans` options.

Rust callers must now pass `ValidateOptions` to `Lockfile::validate` and `Lockfile::validate_workspace`, and `FormatOptions` to `Lockfile::to_yaml`. Pass `Default::default()` to keep the previous defaults. Set `no_orphans: false` in `RepairContext` struct literals to preserve orphan handling. The Node.js `LockfileError` type no longer includes the `UNMET_PEERS` variant.

## 0.4.0 (2026-11-28)

### Breaking Changes

- Move the Git merge driver to `driver run` (existing clones must update `merge.locksmith.driver`), add `driver setup`, `completions`, `man`, `-o`/`--write`/`--diff`/`--check`, `validate --json`, and global `-C`/`--color`/`-q`/`-v` options with improved diagnostics.

## 0.3.11 (2026-11-28)

### Fixes

- Organize core modules into a layered DAG and add architecture diagrams.

## 0.3.10 (2026-11-28)

### Features

- Replace `converge_with_patches` and `converge_with_recorded_baselines` with `converge` and `ConvergeOptions::patches` or `ConvergeOptions::recorded_baselines`, respectively. Rename `PeerVersionMatching::ReleaseCompatible` to `Pnpm10`, add `#[non_exhaustive]`, `#[must_use]`, `Display`, and standard Rust traits, and declare the default export and `CLI_FAILED` error variant in `npm/index.d.ts`.

### Fixes

- Fix YAML scalar/float quoting, verifier non-finite float matching, peer diagnostics, reconcile/repair/CLI/npm edge cases, and optimize YAML emission and registry packument fetching.

## 0.3.9 (2026-11-27)

### Fixes

- Select compatible recorded settings in contextual merges and report a mismatch when no source reflects the final pnpm workspace.
- Allow `merge --context` to omit `patches` when the workspace has no configured patches.
- Reject pnpm 12 lockfiles whose recorded resolution settings or integrity target disagree with the workspace in `validate --workspace`.
- Read the pnpm 9 peer suffix limit from `.npmrc` and accept inline comments on `peers-suffix-max-length`.
- Check `pnpmfileChecksum` in Rust workspace validation when the caller supplies effective manifests.
- Accept comments after whitespace on YAML document markers in two-document pnpm lockfiles.

## 0.3.8 (2026-11-26)

### Fixes

- Keep the final workspace’s configuration dependencies and package-manager pin when merging or converging bootstrap locks. The Git driver, CLI, and Node API interpret the final settings with the pnpm version from the selected bootstrap graph when the manifest leaves a range or omits the version. Repair checks each parent using its recorded pnpm version when recovering missing records. Repair and workspace validation honor `devEngines.packageManager`, `packageManager`, and `pmOnFail`, including when a frozen install requires a bootstrap pin.
- Resolve linked workspace members and manifests against the selected Git revision, including relative targets containing `.` and `..`. On Git 2.38 and later, blobless clones with one promisor remote fetch the selected missing manifests in a single batch. Convergence checks working directory links against the installed lockfile. A conflict in a linked manifest keeps the lockfile unmerged, including when its target filename contains non-UTF-8 bytes.
- Ignore unrelated non-UTF-8 filenames when discovering Git workspace members and dependency conflicts.
- Read peer provider manifests inside the workspace even when their directories are not workspace members.
- Report invalid lockfile setting types and compare quoted booleans under the selected pnpm version.
- Resolve the installed npm README’s links to type declarations and repository documentation.
- Validate the patch hash selected for each locked package version.
- Use the same default pnpm version policy for the Node `inspect` and `inspectPeers` APIs.
- Converge minor and patch pnpm upgrades using the final resolver configuration.
- Batch independent missing workspace and transitive dependency versions during contextual merges with registry access. Reuse a compatible dependency or alias before requesting an auto-installed peer.
- Preserve unreachable package extension records during `repair`.

## 0.3.7 (2026-11-25)

### Fixes

- Speed up `inspect` on large workspaces with links to directories outside the recorded graph.
- Check the effective `projectScopedOptionalPeers` header in `validate --workspace` for pnpm versions that record it.
- Preserve edits and removals of Git-ignored workspace members in `converge`, including their effective dependency specifiers, unchanged peer pins, dependency metadata, publish directories, and `devEngines`.
- Honor version-specific `ignoredOptionalDependencies` rules in `converge`, `repair`, and contextual merges, including negated patterns and sorted lockfile headers.
- Preserve override precedence when one branch reorders rules and the other inserts rules. Report incompatible orderings during three-way merges.
- Update snapshot optionality when merging branches adds or removes a required dependency path.
- Apply optional dependency exclusion patterns when reconstructing snapshots from package extensions or registry metadata. Required extension dependencies remain available after an override is removed.
- Ignore legacy `package.json#pnpm` settings in pnpm 11 and 12 workspaces, including when the bootstrap lock supplies the version or the caller supplies one unchanged configuration to `converge`.

## 0.3.6 (2026-11-25)

### Features

- Detect outdated workspace members and dependency declarations with `locksmith validate --workspace` without installing dependencies.

### Fixes

- Use the pnpm version recorded in the lockfile to load workspace configuration for `repair` when `packageManager` is absent.
- Use the root-only workspace default when `pnpm-workspace.yaml` omits `packages`, including when the pnpm version is unknown. An explicitly declared or recorded pnpm version before 10.5 retains its recursive default for an empty workspace configuration.

## 0.3.5 (2026-11-24)

### Features

- Match npm partial upper bounds such as `<=27`, which include every 27.x release. Rust APIs that take or return a pnpm version now use `nodejs_semver::Version` v7.
- Check a pnpm lockfile for structural errors such as duplicate keys and missing snapshots with `locksmith validate` without installing dependencies.

### Fixes

- Match pnpm's peer declarations for newly added releases. Omit self-peers with pnpm 9.15.1 and later, retain unparseable peer ranges, and record metadata-only optional peers as `*`, including when an ignored optional dependency has the same name.
- Honor `ignore-pnpmfile` and exclude ignored hooks from workspace change and conflict checks.
- Read legacy `resolutions` alongside pnpm overrides in pnpm 9 and 10 workspaces.
- Preserve pnpm's version-specific dependency group for local overrides of dependencies declared as both development dependencies and peers.
- Accept omitted or range-valued catalog entries for linked workspace packages.
- Recognize pnpm 12 hook checksums sorted by path.
- Accept boolean deprecation metadata from registries when selecting published versions.
- Resolve conflicting duplicate snapshots in a committed lockfile with `repair` when a three-way merge of its parents identifies an existing copy to keep.

## 0.3.4 (2026-11-22)

### Features

- Inspect peer bindings, their workspace paths, and packages installed in multiple versions or instances with `locksmith inspect` and the Rust and Node.js APIs.
- Expose lockfile merging, convergence, repair, and inspection to Node.js and distribute the locksmith CLI through the `es-locksmith` npm package.

### Fixes

- Follow workspace links from package snapshots when tracing dependency closures.
- Validate peer ranges and project exceptions against locked provider versions, including prereleases and local packages, and reject malformed peer declarations.

## 0.3.3 (2026-11-21)

### Fixes

- Accept catalog dependencies linked to matching local workspace packages.
- Reject repairs and convergence when the lockfile records incompatible workspace injection, peer suffix length, or missing peer types settings.
- Preserve hook-derived dependencies by refusing ambiguous importer repairs and selecting pnpm’s active default hook.
- Read BOM-prefixed JSON, JSON5, and YAML package manifests in pnpm’s search order.
- Fetch missing workspace manifests in batches when reading a partial Git clone.
- Keep pnpm workspace members matched by normalized paths and brace patterns.

## 0.3.2 (2026-11-21)

### Fixes

- Reject an invalid baseline in `converge` even when dependency declarations are unchanged.
- Allow `converge` when a workspace member changes its own `packageManager` declaration.
- Drop publication times for versions that are no longer direct dependencies after `converge`.
- Accept valid lockfiles in `repair` when pnpm rules are empty or `ignoredOptionalDependencies` is reordered.
- Omit empty `overrides` and `patchedDependencies` maps from `merge --context` output.
- Preserve pnpm 9 and 10 publication times for direct dependencies retained by `merge --context`.

## 0.3.1 (2026-11-20)

### Fixes

- Show `--help` output when `locksmith` runs without arguments.
- Speed up `converge` in large workspaces by recovering peer bindings on demand and limiting Git's search for untracked workspace manifests.

## 0.3.0 (2026-11-20)

### Breaking Changes

- Require `pnpm_version` in Rust `WorkspaceConfig` literals that specify every field (`None` if the version is unknown).

### Features

- Honor each pnpm version’s precedence for overlapping `overrides` in `converge` so upgrades retain compatible baseline versions and peer bindings.

### Fixes

- Keep a patched package’s locked dependency versions when `converge` updates its patch hash during a pnpm upgrade.
- Prefer peer bindings from the branch using the final `packageManager` version when `merge` combines lockfiles from different pnpm versions.

## 0.2.1 (2026-11-20)

### Fixes

#### Publish the Rust library as `es-locksmith`

Add an MIT license and publish the library on crates.io. Rust code imports it as `locksmith`.

## 0.2.0 (2026-11-20)

### Breaking Changes

#### Replace automatic `main` and `master` fallback with configurable mainline selection

The Git merge driver uses `origin/HEAD` by default. Set `locksmith.mainline` to use a different Git ref. On repositories without either setting, equally suitable lockfile candidates now keep `ours`. If your repository previously relied on a local `main` or `master` branch being detected automatically, set `locksmith.mainline` to that branch explicitly.
