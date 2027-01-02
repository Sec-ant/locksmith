# How locksmith works

This document explains the problem locksmith solves, how pnpm lockfile formats 9.0 and 13.0 represent the same dependency graph, and how `merge`, `converge`, and `repair` change that graph. It assumes you have used pnpm but have not read `pnpm-lock.yaml` closely. Installation and command usage are in the [README](../README.md); `pnpmfile` hook rules and pnpm version edge cases are in [Hooks and compatibility](hooks-and-compatibility.md).

## Architecture overview

[![locksmith system architecture and data flow](diagrams/locksmith-architecture.svg)](diagrams/locksmith-architecture.svg)

[SVG](diagrams/locksmith-architecture.svg) | [High-resolution PNG](diagrams/locksmith-architecture.png) | [Module layers and dependencies](#code-map)

## 1. Why a lockfile is not a text file

Git merges `pnpm-lock.yaml` as YAML text. A three-way text merge can introduce syntax errors or change the dependency graph:

- **Duplicate snapshots.** Both branches add the same snapshot key with different contents. YAML requires unique mapping keys, so pnpm rejects the merged file.
- **Stale importer declarations.** A manifest changes, but the importer still points to the old version.
- **Missing records.** The text merge drops a package or snapshot that another record still references.
- **Wrong peer bindings.** A snapshot key encodes its peer providers. Text can keep a snapshot whose key and body no longer match the consumers that selected it.

The usual workaround is to run `pnpm install` after the conflict and let pnpm regenerate the lockfile. The result is valid, but pnpm re-resolves the whole graph from the manifests:

- Unrelated versions can move because their ranges allow newer releases.
- Peer bindings can change when a provider is re-resolved.
- The command needs registry metadata unless everything is cached.
- Large workspaces pay the full resolution cost.

Lockfile diffs are rarely reviewed, so these changes enter the branch silently.

locksmith takes a third path. It reads the lockfile as a graph, uses the final manifests and workspace settings as constraints, and keeps every record those constraints still accept. It queries the registry only when the lockfiles do not contain enough evidence. The rest of this document describes that model and the three operations built on it.

## 2. The data model

A v9 lockfile is a graph in three layers. Importers point into snapshots, snapshots point to other snapshots through their dependency edges, and `packages` holds the metadata shared by snapshots. pnpm 11 and later also write a separate environment document for package-manager dependencies; the project document below is the main input for locksmith.

[![pnpm v9.0 lockfile three-layer dependency graph](diagrams/lockfile-graph.svg)](diagrams/lockfile-graph.svg)

[SVG](diagrams/lockfile-graph.svg) | [High-resolution PNG](diagrams/lockfile-graph.png)

### Importers

`importers` has one entry per workspace project. The root project uses the key `"."`. Each dependency entry has two fields:

- `specifier`: the range written in `package.json` (for example `^1.0.0` or `catalog:default`).
- `version`: the locked reference that pnpm selected (for example `1.0.0` or `1.0.0(a@3.0.0)(b@2.0.0)`).

### Packages

`packages` holds release metadata, keyed by `name@version` (or by a locator for git, file, and tarball dependencies):

- `resolution` and `integrity`: the artifact identity.
- `engines`, `os`, `cpu`, `libc`, `bin`, and similar install metadata.
- `peerDependencies` and `peerDependenciesMeta`: what the release expects its consumer to provide.

A release has one `packages` record no matter how many times it is installed.

### Snapshots

`snapshots` holds instances. The key is `name@version`, followed by one parenthesized entry per peer provider:

```
lib@1.0.0(a@3.0.0)(b@2.0.0)
```

The body records the instance's edges: `dependencies`, `optionalDependencies`, and sometimes `transitivePeerDependencies`. The same release can have several snapshots when different consumers provide different peers. This is why `lib@1.0.0` can appear as `lib@1.0.0(a@2.0.0)(b@1.0.0)` in one project and `lib@1.0.0(a@3.0.0)(b@2.0.0)` in another. The `packages` record is shared; the `snapshots` records are not.

The peer suffix is part of the identity, not decoration. Two snapshots with the same release but different providers have different dependency edges and can resolve different child versions. Merging them as if they were the same record loses information.

### Workspace rules

Several top-level fields change which pins (locked versions) are valid:

- `settings`: `autoInstallPeers`, `dedupePeers`, and related resolution switches.
- `catalogs`: named version ranges referenced by `catalog:` specifiers.
- `overrides`: replacement rules keyed by dependency name, parent, and range. Their order matters when several rules match.
- `patchedDependencies`: patch files applied to specific releases.
- `packageExtensionsChecksum`, `pnpmfileChecksum`, `ignoredOptionalDependencies`: checksums and settings that must match the workspace configuration.

Package extensions and workspace settings live in the workspace configuration; the lockfile stores their effects or checksums.

### Semantic types and evidence boundaries

Keep raw YAML as the lossless serialization/editing form. At the model boundary, interpret
a declaration with its runner policy and the applicable recorded evidence. Downstream
operations should consume the typed result rather than normalize the original string again.

- **Runner policy:** `RunnerSemantics` centralizes version boundaries independently of
  explicit workspace settings; it borrows the actual selected version.
- **Workspace selection:** `PinSearch` determines which candidates a declaration
  can use. An explicit injection needs an importer witness. An ordinary request
  may fall back to transitive or registry candidates. Legacy link-only evidence
  is computed once per importer in each source document.
- **Catalog identity:** `CatalogSpecifier` carries the authored spelling, effective
  registry interpretation and runner together. Importer evidence settles ambiguous
  shorthand only for unknown runners; conflicting evidence needs an explicit policy.
  Validation, repair, merge and convergence share the interpretation.
- **Publication role:** a recorded ordinary declaration carries its actual origin
  (authored versus promoted peer). Authored selector provenance and recorded
  storage group are separate: native transitive prod/optional duplicates use
  the production selector with optional storage after applying rules to each
  authored group; importer declaration precedence is independent.
  `KnownDependencyRole` distinguishes established
  absence from present roles; absence of a decision still means evidence is unavailable,
  not that an edge should be deleted.

- **Graph identity:** `PackageKey` identifies a metadata record; `SnapshotKey` identifies
  the complete installed instance, including peer and patch suffixes. Only an instance
  projects to its release metadata key. Importer and snapshot references are parsed from
  their distinct record shapes, and named versus full-key lookup has one implementation.
  The peer/release indexes, reachable sets and selected pins use these distinct types.
  Local links do not carry a snapshot key.
- **Graph phases:** `RawGraph` borrows the lossless document. `ScopedGraph` binds a
  verified reachable closure to that document; repair can preserve unrelated stale records.
  `RepairableGraph` additionally records the explicit deferred snapshot bodies, and
  `CheckedGraph` attests the complete graph under a borrowed configuration. A deferred
  graph can be reused as complete only after its deferred set is empty. Convergence uses
  the checked baseline through projection and fallback; extension repair consumes its
  exact scoped proof. Borrowed proofs cannot outlive a mutation of their document or policy.

Prefer typed, borrowed projections when a raw record has several possible interpretations.
None of these views replaces the serialized YAML or copies the dependency graph. Repair
must accept partial and inconsistent inputs; a fully checked graph is a separate stage.
A merge carries its effective catalog interpretations through pin selection and registry
requests instead of reconstructing them from the serialized raw header.

The compiler can enforce these distinctions once the types exist. Native pnpm comparisons
remain the oracle for release-specific grammar and semantics; a shared cross-operation
contract belongs in the ordinary test suite rather than separate copies for each operation.

### A minimal example

```yaml
lockfileVersion: '9.0'

importers:
  .:
    dependencies:
      a:
        specifier: '*'
        version: 3.0.0
      b:
        specifier: 2.0.0
        version: 2.0.0
      lib:
        specifier: 1.0.0
        version: 1.0.0(a@3.0.0)(b@2.0.0)

packages:
  a@3.0.0:
    resolution: {integrity: sha512-a}
  b@2.0.0:
    resolution: {integrity: sha512-b}
  lib@1.0.0:
    resolution: {integrity: sha512-lib}
    peerDependencies:
      a: '*'
      b: '*'

snapshots:
  a@3.0.0: {}
  b@2.0.0: {}
  lib@1.0.0(a@3.0.0)(b@2.0.0):
    dependencies:
      a: 3.0.0
      b: 2.0.0
```

The root project selects `a@3.0.0`, `b@2.0.0`, and one instance of `lib@1.0.0`. The `lib` release declares `a` and `b` as peers; the snapshot records that this instance receives `a@3.0.0` and `b@2.0.0`. Another project could use the same `lib@1.0.0` release with `a@2.0.0` and get a second snapshot.

Reachability matters. Only importers are entry points. A package or snapshot that no importer can reach is dead weight, and a missing record on a reachable path makes the lockfile invalid. Merge prunes records that no importer reaches. By default, scoped convergence preserves unrelated orphans from the baseline and repair leaves unreachable records in place; passing `--no-orphans` (`no_orphans: true`) prunes all unreachable `snapshots` and `packages` from both project and environment documents. When a checked installed graph is used instead of the mixed graph, compatible baseline orphan closures are restored without changing the resolved identity of retained references. Live candidate records are permanent. The restoration step selects a deterministic maximal compatible set of complete closures: existing candidate roots first, then baseline-only roots in lexical order. Only accepted closures contribute reference conflicts; a rejected tentative root does not veto independent orphans. The standalone validator checks references in every record and rejects unreachable records when `--no-orphans` is set.

A local directory and a registry release can supply different artifacts with the same package name and version. For example, an importer can declare `compat` as a file alias for `@org/real`, while a plugin asks for `@org/real` as a peer. When the alias changes, contextual merge and convergence use the locked binding for that same plugin artifact in the selected provider scope. Merge first checks the importer’s own declaration across the input locks in preference order. If only other dependency names in that importer provide evidence, their compatible snapshots must agree. An updated deprecation notice preserves the artifact identity of an otherwise identical, integrity-checked package. A plugin already bound to the directory can follow the directory change. If the plugin previously used a registry release and the inputs do not establish its new binding, the operation returns `ResolutionRequired`.

## 3. merge

`merge` combines a common ancestor with two branch locks. It has two modes: a contextual merge driven by the final workspace declarations, and a three-way comparison when no declarations are available. The Git driver uses the contextual mode.

### Inputs

- Three lockfiles: `base`, `ours`, `theirs`.
- The final manifests for every workspace project, including `"."`.
- The effective workspace configuration for base, ours, theirs, and the final merged state.
- Patch contents for the configured patch paths.
- Optional registry metadata.

The library receives all of these in memory. The CLI collects them from files, Git, and the workspace.

### Selecting against the final workspace

The contextual merge treats the final manifests as the source of truth:

1. For each importer dependency, collect the locked candidates from the three inputs whose versions satisfy the final manifest range.
2. Prefer candidates from sources whose resolution settings match the final configuration, ordered by the target branch. Other sources supply individually compatible records when the preferred sources lack a suitable candidate. Each dependency is selected separately, so one result can contain pins from both branches.
3. Follow each selected record through its dependencies. A candidate is eligible only if its peer context can be satisfied by the consumer's selected dependencies.
4. Assemble the reachable graph: copy the selected snapshots and packages, rebind peers to the selected providers, apply overrides and patches, and apply package extensions.
5. Validate the result. A missing version or release declaration produces `ResolutionRequired` with a `RegistryRequest`; the caller can supply metadata and retry.

One selected root can itself provide a peer to another. Merge propagates changes until the root references agree with the bindings they supply. Only the settled pass contributes generated snapshots to the result. A root whose provider returns to its starting context keeps its starting pin, including its selected patch.

When several locked candidates are equally suitable, the target branch breaks the tie. The Git driver uses the ref configured in `locksmith.mainline`. The ref must resolve to a commit. With that setting unset, the driver uses the branch pointed to by `origin/HEAD` and its local counterpart. A mainline tip takes precedence over a commit on mainline history. Other ties keep `ours`, including when no mainline is available.

If a selection fails later — a peer cannot be satisfied, or a required record is missing — locksmith does not restart from scratch. It traces the failed record back to the importer edges that selected it, flips the preference for those edges and their affected consumers, and retries with the same inputs. The retry is bounded by the number of edges involved in the failure.

With `autoDedupe` enabled, compatible transitive versions introduced by different branches can share a release when every affected parent accepts it. A locked edge or a published parent declaration provides that evidence. Without it, the instances remain separate.

Contextual merge and convergence also reuse peer instances from the preferred branch or baseline. For example, a new SDK may bring a second version of an automatically installed peer even though its consumers accept the installed version. When several versions are available, the live baseline instances of the same consumer can identify a shared choice, including when two peers changed together. Locksmith follows those consumers back to their workspace roots and updates their snapshot keys and incoming references together. An explicit provider in another workspace can keep its own version. The two paths can share an existing consumer only when its concrete bindings and required dependencies remain compatible.

When checking a replacement subtree, Locksmith follows the corresponding dependency groups and aliases to detect newly unmet peers. An optional peer may be absent. An installed peer must satisfy the consumer's range under the configured pnpm rules or preserve a mismatch already present on that path. A local tarball can supply its recorded version. For a directory, Locksmith uses the manifest at the path the consumer loads. A workspace member and its publish directory can contain different versions. A project and a consumer that already load the same local package must keep sharing that instance, even when another directory declares the same name and version.

### Without context

Without final declarations, `merge` performs a path-wise three-way comparison. Equal changes and one-sided changes are accepted. `packages` and `snapshots` records are atomic; snapshot dependencies merge by edge; independent peer-context changes compose into checked instances using versions already present in the inputs. A disagreement on a reachable record produces a conflict, and no merged lockfile is returned. This mode works outside Git, but it cannot decide between two valid pins.

### The Git driver

Git calls the driver with `%O %A %B %P`: the base lock, ours, theirs, and the lockfile path. The driver collects manifests, configuration and patches from Git's preview of the merged tree. It runs `git merge-file -p` without modifying the three inputs.

A clean text merge can keep a one-sided pin even if the mainline lockfile still has the old version. To accept it, the driver checks the merged lockfile against the workspace and peer policy and requires an unchanged package-manager bootstrap graph. Each package and snapshot must come intact from a branch whose resolution settings and applicable overrides agree with the merged workspace. For example, a new override on one branch can invalidate a transitive pin added on the other.

For a direct dependency that uses or passes through peers, one branch must contain both its selected snapshot and the same visible peer providers. If one branch adds a plugin and the other upgrades its host, an alias can keep the old host reachable. In that case the driver resolves the plugin against the merged workspace even when Git merged the text cleanly.

The driver also checks the `optional` flag on each reachable snapshot. A package is optional only if every path from the workspace to it crosses an optional dependency. A new required path on either branch can therefore change how pnpm installs an entire subtree.

When Git reports a conflict, the driver cannot verify the text result, or the workspace uses a `pnpmfile`, the driver runs the contextual merge on the original inputs. On success it atomically replaces `OURS` with the chosen YAML.

During a rebase, the driver uses the replayed commit's original parent as the base and the current rebased `HEAD` as ours. It checks that Git's lockfiles match those revisions before using the merged workspace.

When semantic resolution fails, the driver writes Git's text merge of the three inputs to the lockfile and returns `1`. If the driver cannot produce or write the result, it returns `2`. Git keeps the lock unmerged, so the developer can resolve the conflict or review the dependency named in the diagnostic. This matters when the text merges cleanly but the graph does not: the diagnostic still blocks the merge until someone confirms the result.

### Duplicate snapshots in raw YAML

A text merge can leave the same snapshot key twice. When the input is raw YAML, locksmith can recover from this without preferring the first or last occurrence. It parses the duplicate values as alternatives, tries each combination, and accepts the result only when every combination produces the same validated graph, including override precedence. The search is capped at 16 combinations. Beyond that, the input produces `ResolutionRequired` instead of unbounded work. Recovery applies the same per-document YAML directives and tag rules as ordinary parsing.

### Merge context

For `merge --context FILE`, supply JSON like the following. The root workspace project uses the key `"."`. A monorepo also includes each final workspace manifest under its path.

```json
{
  "target": "theirs",
  "manifests": { ".": { "dependencies": { "a": "*", "b": "2.0.0", "lib": "1.0.0" } } },
  "configurations": [{}, {}, {}],
  "configuration": {},
  "patches": {}
}
```

`configurations` contains the base, ours, and theirs settings in order. For a pnpm upgrade, include the root `packageManager` string from each revision in its settings entry. Entries without it use the final root manifest's version. Among compatible graphs, locksmith prefers one produced by the final pnpm version. `configuration` holds the merged settings. `patches` maps each configured patch path to its file contents. You can omit `patches` when the workspace has no configured patches. The Git driver collects these inputs automatically. If a required project file is conflicted, it names the file and leaves the lock unmerged.

### Worked example

The app depends on `lib@1.0.0`, which gets its peers `a` and `b` from the app. Base has `a@1.0.0` and `b@1.0.0`. Ours moves `a` to `2.0.0`. Theirs moves `a` to `3.0.0` and `b` to `2.0.0`. The merged manifest allows any version of `a` and requires `b@2.0.0`. Both branches have a valid `a`, so the target (`theirs`) breaks the tie. Only theirs has the requested `b`.

The result is one `lib@1.0.0(a@3.0.0)(b@2.0.0)` snapshot. The app's importer entry points to that snapshot, and the snapshot records `a: 3.0.0` and `b: 2.0.0`. A branch preference applies to each dependency individually; that is what allows the result to take `a` from theirs and `b` from theirs in this case, or from different branches when the constraints require it.

### Failure modes

- **Conflict**: a reachable record disagrees and no final declaration can settle it. No lockfile is returned.
- **ResolutionRequired**: a version, release declaration, or peer combination is missing. The request names what the caller should supply.
- **Unmet peer requirement**: the final peer policy rejects the result. The CLI reports the issues; `strictPeerDependencies` turns them into an error. Rust callers can use `inspect_peers` to get the same issues.

## 4. converge

`converge` starts from an installed candidate and removes the changes the edit did not require. It is the operation behind "edit one dependency, keep the rest of the lockfile".

For a cross-major pnpm upgrade, declare the exact pnpm version in each root manifest. Convergence checks the installed candidate against the final workspace and patch contents, prefers compatible baseline pins and peer bindings, and takes the bootstrap graph from the new pnpm version. Rust callers supply all final manifests, both versioned configurations, and the patch contents through `converge` with `ConvergeOptions`.

### Inputs

- The baseline lockfile and the installed candidate.
- Before/after manifests for every changed importer.
- The baseline and final workspace configuration when catalogs, overrides, or package extensions changed.
- Optional registry metadata for missing published ranges.

### Algorithm

1. For each importer dependency, keep the baseline pin when the new manifest range still accepts it. If the range no longer accepts it, take the installed candidate's pin.
2. New dependencies take the installed candidate's pin and bring their required closure.
3. Removed dependencies drop their now-unreachable records.
4. Rebind peers per consumer. A change in provider can give the consumer a new snapshot identity. All incoming references must identify the instance that the consumer actually uses.
   - An installed instance of the same artifact can witness a peer binding. Convergence keeps the retained ordinary graph. A refreshed pin for a peer-free registry child can therefore coexist with the new binding. Reusing an entire snapshot in a merge still requires matching ordinary child targets.
   - A locally supplied peer shadows the enclosing provider. An unbound optional peer remains in the transitive declarations of every retained ancestor that exposes it. Shared subgraphs reuse a projection when their descendants observe the same inherited bindings.
   - A snapshot dependency whose name appears in peer metadata can be an ordinary local fallback rather than an external binding. Opaque peer suffixes therefore use verified binding candidates, bounded by the peer-evidence search budget; only the exact recorded identity establishes participation, and the patch identity remains fixed.
   - With no explicit workspace configuration, a mixed identity involving a linked peer must agree with the encoding evidenced by the input instances. If the evidence permits different output keys, convergence reports `ResolutionRequired`. The lockfile format version alone does not distinguish these encodings.
   - Unrelated consumers keep their baseline bindings. If a cycle or shared instance requires incompatible bindings, convergence keeps the installed peer assignments on those paths and can still restore unrelated child pins.
5. For workspace rule edits, identify the projects affected by each catalog, override, or package-extension change. Keep the installed edges where the new rule requires them and restore the rest. For an unchanged parent release with matching patch and peers, a locked instance is evidence for its child pins; for an upgraded parent, published dependency ranges can justify reusing an earlier child after integrity and override checks.
6. Compare the proposed graph with the installation along matching importer paths. Keep transitive version updates when the declarations, resolution settings and direct pins are unchanged. An explicit `--keep-installed` request also protects transitive updates below that dependency during mixed edits. Preserve newly satisfied required peers and avoid splitting releases consolidated by `autoDedupe`. Check sharing and provider scope when restoring installed subtrees.
   - Each direct update must be justified for its importer, dependency group, alias and pair of releases. A shared descendant alone cannot authorize another direct update.
   - Count a consolidation only when all live readers of the displaced release participate. If one reader keeps it, reconsider any other consolidation that depended on this one. Unreachable records do not count as readers.
   - A repaired required peer can change the identity of the enclosing instance. Keep independently selected ordinary children where the same parent artifact and its provider bindings allow them.
7. Prune records made unreachable by the edit. Preserve pre-existing orphans outside its scope and check the resulting dependency graph. After the final direct pins are known, project publication times onto those releases.

### Selection and reporting

For example, changing `host` from `0.9.0` to `^1.0.0` rules out the old release. If workspaces already use `wrapper → plugin → peer host` with both 1.0 and 1.1, either context might satisfy the new declaration. Keeping a specific installed target can be intentional. Use `--keep-installed app:host` to make that target a constraint, including when the declared range is unchanged.

The default `installed` strategy retains the installed choice where the baseline cannot be reused. The opt-in `stable` strategy compares assignments for changed registry ranges in the converged project. It uses reachable, witnessed instances, including the consumer roots that must follow the provider. It does not generate new releases. Alternatives have to satisfy the provider requirements together. Shared new instances couple the costs of otherwise independent choices.

Candidates are compared by newly unmet peer requirements, the number of unedited workspaces affected, changed dependency targets, then added reachable snapshots. For a tie, prefer stable releases, higher compatible versions, then canonical instance identifiers in deterministic root order. Each group permits up to 4,096 attempts to extend a partial assignment. Incomplete evidence or an exhausted budget leaves the checked selection in place and is visible in the report. A failure to establish a safe graph still fails convergence.

A stable choice assumes an equivalent set of witnesses, declarations, runner settings, hooks and registry evidence. A second run on one installation can be idempotent while a different installation supplies different evidence. Replaying an unrelated add and removal with the project's pinned pnpm tests another property: whether a subsequent install will keep the selected graph. Frozen installation alone cannot establish this.

`--report FILE` writes schema version 1. Both `installed` and `converged` count changes relative to the original baseline. `groups` describe changes under an initiating edge or rule, with a representative path where available. Paths use arrays so package names containing slashes stay intact. The deltas distinguish changed catalog entries and changes in the artifact behind an existing reachable release key. Additional workspaces can reach changed records through runtime workspace links. Reachability alone does not establish breakage.

When two old plugin instances switch to the same new instance, both decisions about their peer can have the same destination path. Follow `parentDecision` as a zero-based index into the same group's `decisions` to find the parent edge. Its `baseline`, `installed` and `converged` targets identify the owner in each graph. A root decision has a null parent. Peer rebindings count distinct comparisons of provider edges between owner instances. Several workspaces can share one such comparison.

Decisions distinguish a constraint (`required`), recovery of a baseline value (`restored`), a selection among alternatives or an explicit preference (`choice`), and incomplete evidence (`unresolved`). These can describe different aspects of the same edit. For example, leaving 0.9 is required while choosing 1.1 is discretionary. On failure the CLI can write an `error` diagnostic instead of a selected graph. A successful report can accompany a `--check` mismatch.

### Comparison with pnpm

`pnpm install --lockfile-only` resolves the graph from the manifests. Ranges are re-evaluated, so unrelated records can move. `converge` uses the baseline as evidence for retaining earlier versions and bindings. Its optimization is limited to the assignments it can establish from its inputs.

Instance-specific evidence matters for group-qualified overrides on patched packages. An unpatched registry manifest cannot prove a declaration removed by a patch. For merge, repair and convergence, publication evidence is applicable to a patched artifact only when the exact recorded patch hash is verified from the available patch bytes and the diff establishes that the manifest was unchanged. Otherwise an authored-role change requires native resolution rather than reconstructing the role from an unpatched cached publication.

### Worked example

Baseline: `foo@1.0.0` depends on `leaf@1.0.0`; the app also depends on `bar@1.0.0`. The edit moves `foo` to `2.0.0`. The installed candidate has `foo@2.0.0` → `leaf@2.0.0` and `bar@1.1.0`.

`converge` keeps the requested `foo@2.0.0`. Without evidence about its new child range, it also keeps the installed `leaf@2.0.0`. A verified published range admitting `leaf@1.0.0` can instead justify restoring the earlier child. It restores `bar` to `1.0.0` because `^1.0.0` still accepts the baseline pin, and prunes `bar@1.1.0`. The app's dependency graph changes only where the edit demands it.

### Failure modes

- **Unresolved requirement**: the installed candidate lacks a record the edit requires, and no registry metadata is available.
- **Configuration mismatch**: the baseline and installed locks were generated with different resolution settings, so their pins are not comparable.
- **Unmet peer requirement**: the final peer policy rejects the converged result.

## 5. repair

`repair` fixes a lockfile that Git already merged. It starts from the current lock and changes only what the workspace evidence requires.

### Inputs

- The lockfile text.
- The manifests, workspace configuration, and patches at the same commit.
- Parent lockfiles and their configurations when a record is missing.
- Optional registry metadata.

### Algorithm

1. Parse the lock. Identical duplicate snapshot records are accepted; different contents under the same key need a decision.
2. Check configuration consistency: `settings`, `overrides`, `patchedDependencies`, `packageExtensionsChecksum`, `pnpmfileChecksum`, and `ignoredOptionalDependencies`. If the lock was generated with different rules, repair refuses; the effects extend beyond a broken record.
3. Reconcile importer declarations with the manifests: update stale version references, remove dependencies no longer declared, and add new declarations from the available evidence.
4. Compute the reachable closure from the importers. For each missing snapshot or package record, look for evidence in this order:
   - An agreeing parent lock. All parents that contain the record must agree, and their configurations must be compatible.
   - Registry metadata. A published release can supply its package record or a peer-only snapshot.
   - A contextual resolution of the current lock against the parents. This fallback uses at most two parents and handles records whose exact peer or patch identity only appears in a combination of inputs.
5. Reapply package extensions and peer bindings, then repeat until the graph is stable.
6. Keep unrelated, unreachable records in the source. If the workspace closure needs no repair, return the original bytes.

A reference such as `lib@file:lib` can be a complete snapshot key. Before
choosing a new pin, repair checks the recorded file against a temporary view
that can borrow missing package and snapshot records from any number of
agreeing parents. Repeating a parent adds no evidence. If a contextual merge
is needed, repair checks the selected pin against the catalog in its source
graph. Both paths carry the selected key into the reachable walk. Only that
walk installs records, checking the package before its snapshots and peer
bindings.

In v13, deleting a package can shorten the keys of its consumers. Deleting
one variant can also redirect a short reference to the only variant left.
Repair checks the selected provider chain against each explicit `with`.
If the chain is missing, the selector keeps consumers distinct until
their complete bindings can be verified. The graph walk consults parent
evidence only for retained references, including ones first reached
through a restored package. It compares normalized directory identities
throughout.

A parent must identify the same release and match the selector or the
visible providers. When versions tie, a sibling's full instance identity
can distinguish nested bindings. Ordinary pins settle before peers that
inherit them from an ancestor. Different parents can supply different
instances. If they disagree about the same reference, repair reports the
conflict. It rebuilds consumer keys from the restored bindings before
writing the lock.

### Comparison with pnpm

`pnpm install` rewrites the lockfile from the manifests. `repair` preserves every valid pin and only adds or removes the records needed to make the graph consistent. It also preserves the source text, which is why a healthy input comes back unchanged.

### Failure modes

- **Configuration mismatch**: the lockfile and the workspace disagree on settings, overrides, patches, or extension checksums.
- **Unresolved record**: no parent, registry entry, or contextual resolution can supply a missing record.
- **Disagreeing parents**: the available parents contain different contents for the same missing key.

## 6. Tradeoffs and boundaries

### Separate commands

Each writing operation has a different preference model and input shape: `merge` prefers the target branch across three lockfiles, `converge` prefers the baseline across two lockfiles plus manifest changes, and `repair` prefers the current lockfile using workspace evidence. Read-only checks stay separate as `validate` and `inspect`. Combining them behind mode flags would obscure these differences.

### No I/O in the library

The library performs no filesystem, network, Git, or package-manager operations. The CLI reads project files, Git objects, and registry metadata, then passes the data in memory. This keeps the library embeddable and the operations testable without a repository.

### Offline by default

Registry access is opt-in with `--allow-network`. The lockfiles usually contain enough evidence to merge, converge, or repair without contacting a registry. When metadata is missing, the library returns a `RegistryRequest` instead of guessing, and the CLI can retry with the fetched metadata.

### Per-edge selection instead of whole-graph resolution

locksmith selects individual records and follows their edges. This preserves unrelated pins, but it depends on evidence: a record that is not in any input and has no registry metadata cannot be invented. The alternative — resolving the whole graph — is what pnpm already does, and it is the source of the unrelated changes this tool avoids.

### Parent commits in repair

A merge commit can drop records that both parents still contain. Repair uses the commit's parents as evidence, but only when they agree and their configurations match. The direct parent search can use any number of agreeing parents; the contextual fallback uses at most two. A merge with more parents needs a more specific request.

### The 16-combination budget

Duplicate snapshot recovery is a search over interpretations. The budget bounds both work and memory. When it is exceeded, the input produces `ResolutionRequired` so the caller can choose a side or provide more evidence. An unbounded search would make a pathological input hang.

### Determinism and validation

An unchanged document keeps its original bytes. For v9, locksmith can also reuse unchanged records inside an edited document. A v13 edit renders the full document because adding a package instance can change how other references must identify their providers. `--canonical` enforces the layout of each document's declared format. Override order is preserved because it affects precedence.

### Supported formats

locksmith checks each document's `lockfileVersion` independently. A v9 environment document and a v13 project can share one file. Both use the importer, package and snapshot model above in the Rust and Node APIs.

In [pnpm's v13 format](https://github.com/pnpm/pnpm/tree/v12.29.0/pnpm/crates/lockfile/src/next_format), `projects` holds workspace declarations. Each package stores shared edges once and lists any differences between installed instances in its `snapshots` array. A short reference such as `"plugin": "1.0.0"` can select a different instance in each project, depending on its peer providers. An explicit `with` map identifies the instance when the surrounding dependencies are insufficient. A `below` binding describes a peer used by a descendant.

On input, locksmith resolves these references to peer-qualified snapshot keys. On output, it checks which instance each short reference would select, writes selectors where needed, then reads the rendered document back and compares the graph and override order. An ambiguous edit that changes a binding fails verification. Directory packages with recorded declarations also participate in `validate --workspace`, even when a range edit would still accept the locked version.

Before expanding `with`, the writer tries to distinguish every instance of a package by the versions of peers bound in every instance. If those tuples collide, a single peer can identify the instances when each repeated version points to a distinct provider already distinguished in an earlier round. This follows [pnpm's compact selector strategy](https://github.com/pnpm/pnpm/pull/19397). A path that deploy could collapse with another path cannot establish uniqueness. The writer keeps the original varying bindings when neither check succeeds, including an empty selector for a missing optional peer. Each expanded selector remains limited to 32 levels and 4,096 bindings.

Run `pnpm install` to migrate between formats or install packages from the edited lockfile. During a format migration, callers of `converge` supply both workspace configurations and all final manifests so the installed format and its resolution settings stay together.

### Runner semantics and version boundaries

The [runner semantics model](../crates/locksmith/src/model/config/runner.rs) translates a selected pnpm release into independent policies (range grammar, peer override behavior, workspace settings sources, glob matching, lock settings and checksum conventions). Both the CLI and core consult this model. A version boundary belongs here; an operation implements a behavior using a named policy rather than comparing release numbers. Explicit API settings such as `override_tie_break` remain caller-controlled. The model derives policies from the current version, so it does not introduce a second mutable source of truth.

When two releases can produce different graphs, compare the relevant source and destination policies before reusing source evidence. A change in one policy should affect only the graph contracts it governs. Add a boundary test on each side of the release and, when possible, a native installation or frozen-lockfile witness.

Compatibility includes the documented v9 and v13 lockfile conventions and supported workspace rule families. The CLI rejects unresolved configuration includes; Rust and Node callers supply effective configuration with includes already resolved. Dependency-group overrides are interpreted against the authored dependency group on pnpm 12.17 and later. Override selection requires an explicit role argument at every call site; pin-only resolution cannot silently discard a role. Where only a post-resolution edge is available, reconstruction requires the original declaration or an applicable installed witness. The native differential tests exercise both static importer declarations and transitions through published manifests and extension roles, including changes that remove an installed peer. The 11.28.13/12.22 strict-subset ranking selects the first undominated Cartesian parent/target range constraint (after dependency-group specificity on native pnpm), using coalesced release and prerelease intervals. The native 12.22 range grammar is strict for workspace and override selection, distinct from loose registry resolution. For pnpm 12.22 through 12.27, the subset ranker uses the earlier bounds for ordered major wildcards in applicable unions. pnpm 12.28 aligns those ranking bounds with strict applicability. Wildcard-name overrides and convergence override selectors still produce an explicit unsupported-input diagnostic where they require interpretation; old syntax and graph evidence remain usable. The experimental v13 format is a separate compatibility surface.

For pnpm 9–11 releases that use JavaScript array sorting for overlapping overrides, locksmith follows the Node runtime pinned in this repository. The same pnpm release can select a different pin on another Node major when multiple ranges overlap. Use non-overlapping selectors when the lock must agree across runtimes.

### Failure contract

On success, `merge`, `converge`, and `repair` write YAML to stdout by default. All three accept `-o`/`--output`. The `converge` and `repair` commands also accept `-w`/`--write`, `--diff`, and `--check`. `inspect` writes a text or JSON report (`--json` / `--format json`), including when it finds unmet peers. `validate` is silent on success in text mode, supports `--json` / `--format json`, and returns `1` for an invalid lock or workspace mismatch. For the other standalone commands, `1` indicates a conflict, unresolved selection, unmet peer requirement, or a `--check` mismatch. Errors that prevent a command from completing use `2`. Diagnostics and TTY progress updates go to stderr (controlled via `-q`/`--quiet`, `-v`/`--verbose`, `--color`, `NO_COLOR`, and `FORCE_COLOR`). Git invokes `driver run` through the configuration printed by `driver setup`. After a semantic failure, the driver returns `1` once it writes Git’s text merge to the lockfile. An invalid lockfile path or a failure to run Git or write the output returns `2`.

### Code map

A Git driver and a developer running `locksmith merge --context` supply inputs differently. Both call the CLI resolution adapter and use the same Rust merge workflow. A Node application can supply the same three lockfiles and workspace settings in memory. The core accepts documents, manifests and registry evidence as values. The adapters own Git access, disk reads, hook execution and fetching additional evidence.

![Module dependencies in the Rust library, CLI and Node addon](diagrams/module-layers.svg)

Arrows point from a consumer to its dependency. The diagram omits edges implied by a longer path and shows dependencies within each production crate. Private files inside a layer can call one another. Both adapters also call the public Rust API. Run `just check-sources` for the explicit source-path and Cargo dependencies, including cross-crate destinations and the optional benchmark timers. It also compiles the lower core layers in isolation wherever a higher layer adds inherent methods to their types. This checks inferred receiver calls against the methods available below the boundary. The independent Node build script configures N-API linking. The CLI reads bootstrap versions through the document layer. Its `lockfiles.rs` owns filesystem reads and atomic writes, and `ui.rs` handles terminal output. Inside the Git adapter, `cat_file.rs` owns the batch protocol and child-process lifetime.

The architecture check requires named imports and re-exports at each production crate root. A private root import is visible to descendant modules, so the checker needs its name to trace a use such as `crate::Helper` to the defining layer. Nested modules may use glob imports.

| Functional requirement (FR) | Design parameter (DP) | Example of the contract |
| --- | --- | --- |
| 1. Interpret pnpm graph records and workspace rules | [Domain model](../crates/locksmith/src/model/) | Follow a workspace link, normalize an override or report an invalid edge. |
| 2. Read and write pnpm YAML without losing reusable source blocks | [YAML codec](../crates/locksmith/src/yaml/) | Preserve comments on an untouched entry and verify a rewritten block against its value. |
| 3. Give callers an immutable document handle with on-demand validation | [Lockfile and merge inputs](../crates/locksmith/src/lockfile/) | Parse once, select the environment or project document and render the result. |
| 4. Interpret and reconcile peer bindings | [Peer engine](../crates/locksmith/src/peer/) | Determine which locked provider satisfies a peer range. |
| 5. Resolve compatible records from locked or supplied evidence | [Shared resolution engine](../crates/locksmith/src/resolve/) | Select importer pins and rebuild affected instances for merge, convergence or repair. |
| 6. Apply a requested operation to the graph | [Public workflows](../crates/locksmith/src/ops/) | Merge branches, minimize install drift, repair missing records or inspect reachability. |
| 7. Run those operations in a host application | [CLI](../crates/locksmith-cli/src/) and [Node addon](../crates/locksmith-node/src/) | Translate command arguments or JavaScript values into inputs, then return an exit status or settle a promise. |

The design matrix records which design parameters an FR relies on, including prerequisites. A change to the YAML representation can affect the document handle and the workflows that use it. Peer range evaluation can be exercised directly on model values. Benchmark instrumentation and re-export facades have no independent user requirement.

| FR ＼ DP | 1 Model | 2 YAML | 3 Document | 4 Peers | 5 Resolution | 6 Workflows | 7 Adapters |
| --- | :-: | :-: | :-: | :-: | :-: | :-: | :-: |
| 1 Graph and rules | × | | | | | | |
| 2 YAML fidelity | × | × | | | | | |
| 3 Document access | × | × | × | | | | |
| 4 Peer semantics | × | | | × | | | |
| 5 Record selection | × | × | × | × | × | | |
| 6 Graph operations | × | × | × | × | × | × | |
| 7 Host integration | × | × | × | × | × | × | × |

`model/merge_context.rs` holds the inputs shared by resolution and workflows. The lockfile module joins the data model to the YAML codec. Within `ops/merge/`, `workspace_selection.rs` chooses the bootstrap graph and `alternatives.rs` compares interpretations of duplicate snapshots. Rebuilding and selecting records belongs to `resolve/`. The [Rust facade](../crates/locksmith/src/lib.rs) exports these capabilities under the public API names.

Ownership queries and provider-selection policy are distinct. The graph model determines
which importer has a path to a requested installed snapshot. This query follows concrete
snapshot edges (not local workspace links), and shares the same named/full-reference
resolution as ordinary traversal. For sparse disputes in overlapping workspaces, a
reverse edge index avoids visiting common dependency closures once per importer. Small
or disjoint graphs keep forward traversal instead; both strategies have the same
ownership semantics. The resolution engine uses that query for immutable source graphs
and for the staged graph after edits, then decides which provider witness is admissible.

Inspection consumes the checked project graph rather than rechecking reference shapes
when constructing its reachability index. Its inventory borrows release identities and
version spellings from the document, parsing versions and allocating report records only
for reported multiplicity or peer recommendations.

Ordinary YAML reads and duplicate-snapshot recovery share document boundaries, parsing budgets, and directive and tag rules. Recovery passes duplicate keys through to its visitor to collect alternatives and rejects YAML merge keys. The graph model keeps per-importer traversal separate from whole-workspace orphan detection. Every importer is already a root for the latter, so local links cannot add another root. Inside the resolution engine, `rebuild/importer_scopes.rs` prepares importer scopes. Convergence applies rule-driven edge changes in `projection/rule_edges.rs`.

### Public repository replay

For a network-backed release check, run `node scripts/replay-public.mjs <locksmith-binary> <pnpm-runners>`. The runner directory holds native binaries at `<version>/pnpm` for the exact versions declared in the script. It uses disposable shallow checkouts at the pinned commits, checks frozen lockfile-only install byte stability and convergence idempotence, and never writes to an existing checkout. The nightly public replay runs on main; ordinary PR CI uses the smaller deterministic contracts and native fixture matrix.
