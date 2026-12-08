# Contributing to locksmith

## Commit messages

Run `just setup` once per clone to install the pinned copy of prek and check messages during `git commit`. Linked worktrees share the hook. If Git uses a global or system `core.hooksPath`, prek reports the conflict and shows the available installation options.

Use Conventional Commits for commits and PR titles, for example `fix(merge): preserve peer bindings` or `ci: lint commit messages`. The PR title is the default subject when squash-merging. [Conventional Commits specification](https://www.conventionalcommits.org/en/v1.0.0/)

## Changesets

Run `just change` once per user-facing change. A PR that fixes two independent problems gets two files in `.changeset/`.

Write one short summary on a single line. Start with a verb and describe what changes for someone using the CLI or Rust API. Use backticks for commands, flags, and identifiers. For more examples, see [Common Changelog](https://common-changelog.org).

```markdown
---
default: patch
---

Preserve pnpm 9 and 10 publication times for direct dependencies retained by `merge --context`.
```

Knope adds the bullet. A one-line summary can keep the `#` from `just change`. When users need migration steps, use `# Short title`, leave a blank line, and put the steps below it. Knope renders that entry as a subsection.

Run `just check-changesets` to check the format and `knope --dry-run prepare-release` to preview the changelog.

## Prepare a release

With Knope installed, run `just change` to record each user-facing change and its version bump in `.changeset/`, then commit that file with the change. Once the changeset reaches `main`, Knope Bot opens or updates a release PR with the next version, `Cargo.lock`, and `CHANGELOG.md`.

Review and merge the release PR to publish. GitHub Actions builds the macOS and Linux binaries, publishes the GitHub release with its artifacts, updates the Homebrew formula, and publishes `es-locksmith` to crates.io and npm.

## Node packages

Use the Node.js 24 version in `.node-version` for development and builds. The published package supports Node.js 22 and later. With npm, Git, and Rust installed, run `npm --prefix npm run build` to build the addon and CLI and pack them under `target/npm/`. Run `npm --prefix npm test` to install the tarballs by name from a temporary registry and test the installed package.

GNU/Linux builds also require cargo-zigbuild, Zig and GNU binutils. The pack step targets glibc 2.28 and checks the symbol requirements of both binaries. Prereleases of all npm packages use the `next` dist-tag.

Run `just test-pnpm` for the native pnpm integration tests. Pass an exact release, such as `just test-pnpm 9.15.9`, to test another version. Set `PNPM_BIN` to test an existing executable.

## Change a tested behavior

Put a core rule's observable outcomes together in its public integration test. For example, when
a dependency drops a peer, check the parent's selected snapshot both when the last consumer
disappears and when a sibling still needs the peer. For release selection, specify the expected
pin, graph edge, exact metadata request, or rejection for each applicable source of evidence.
Derive these expectations from the manifest and the published package. CLI tests exercise exit
status, diagnostics and the resulting files. The installed Node tests exercise the exported API.

Install Z3 and run `just check` while editing. It runs `just verify`, which checks the
Rust behavior, Git commands, symbolic proofs and bounded contracts against the public API.
After committing, run `just test-quality` on stable before pushing.
Install its tools once:

```sh
rustup component add llvm-tools-preview
cargo install --locked cargo-llvm-cov --version '=0.9.1'
cargo install --locked patchcov --version '=0.4.1'
```

The gate runs the workspace checks, Rust tests and doctests. Every changed, instrumented line in
the core library and CLI must execute. The report is written to `target/test-quality/coverage.lcov`.
The comparison uses the merge base of `origin/main` and `HEAD` in a clean checkout. Pass another
ref with `just test-quality <base>`. CI supplies the PR base or the previous main commit.
Exercise platform-specific behavior on its host. Native pnpm and installed Node consumers have
their own CI jobs.

For a regression, run the same public test against the faulty and fixed implementations. Record
the failing assertion and the passing result in the PR. Include the neighboring case that must
keep working. To look for weak assertions when core or CLI logic changes, install
`cargo install --locked cargo-mutants --version '=27.1.0'` and run `just mutants` on the committed
diff. Inspect surviving mutations against the public contract. When consolidating tests, keep
each distinct outcome and the native runs that exercise version-specific behavior.

Enumerate small sets of cases, such as the 16 YAML layouts tested by `repair`. Use property tests
for larger input spaces and commit the minimized example or proptest regression seed. Ordinary
Rust tests replay the fixed YAML seeds and pnpm fixtures on every PR. The fuzz workflow samples
new inputs for 15 seconds on changes to its harness, build configuration or dependencies, and for
15 minutes on weekly and manual runs. To run locally, install nightly and
`cargo +stable install --locked cargo-fuzz --version '=0.13.1'`, then run `just fuzz 300`.
CI saves failures as artifacts. Minimize an input with
`cargo +nightly fuzz tmin --features fuzzing yaml_roundtrip <artifact>` and add a regression
that checks the expected behavior.

## Test the agent skill locally

Run `just lint-skill` to check the skill with agnix. For a trigger evaluation, use the development Node.js version. The recipes use Corepack and the lockfile in `evals/locksmith-skill/` to install Promptfoo, the Codex SDK, and the matching Codex CLI. If you need to sign in to Codex on this machine, run `just eval-skill-login` once.

```sh
just eval-skill --filter-pattern control-explicit-skill
just eval-skill --filter-pattern pos-rebase
just eval-skill
just eval-skill-view
```

The control checks that Promptfoo records an explicit skill read. The 20 routing cases measure precision, recall, and specificity from successful provider responses. The fixtures have local Git baselines. The pnpm lockfile conflict cases and the corresponding npm lockfile and package.json cases use checkouts with an actual merge or rebase in progress. The explicit control is excluded from those metrics. A rate with a zero denominator is reported as zero. Check the error count before comparing runs.

## Benchmarks

Pull requests that change the Rust crates, benchmark code or fixtures, or benchmark configuration time `merge`, `converge`, `repair`, and `inspect` on a 314-project workspace derived from the convergence fixture. The fixture repeats one site's dependency graph 300 times and exercises merging with final workspace manifests plus validating workspace settings. Separate loopback registry workloads resolve 64 and 512 missing dependency versions, and two inspection workloads cover 1,000 and 4,000 projects linked to an external directory.

The base and PR builds alternate on the same GitHub runner. The benchmark job summary reports median times and flags consistent slowdowns above measured noise. [CodSpeed](https://app.codspeed.io/Sec-ant/locksmith) tracks simulated CPU work and memory for the file-based workloads. To run benchmarks locally, install hyperfine and run `just bench`.
