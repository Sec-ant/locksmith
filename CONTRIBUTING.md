# Contributing to Locksmith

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
