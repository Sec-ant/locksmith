set default-list

# Enable commit message checks for this clone and its linked worktrees.
setup:
    #!/usr/bin/env bash
    set -euo pipefail
    prek_version=0.5.11
    tools_dir="$(git rev-parse --path-format=absolute --git-common-dir)/locksmith-tools/prek-$prek_version"
    if [[ ! -x "$tools_dir/prek" ]]; then
        curl -fsSL "https://github.com/j178/prek/releases/download/v$prek_version/prek-installer.sh" | PREK_UNMANAGED_INSTALL="$tools_dir" sh
    fi
    "$tools_dir/prek" install --install-hooks --allow-missing-config

# Format the Rust workspace.
fmt:
    cargo fmt --all

# Check Rust formatting without modifying files.
fmt-check:
    cargo fmt --all --check

# Lint all Rust targets and features, treating warnings as errors.
lint:
    cargo clippy --workspace --all-targets --all-features --locked -- -D warnings

# Verify rustdoc builds without warnings.
doc-check:
    RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked

# Build the library and CLI.
build:
    cargo build --workspace --locked

# Install the locksmith CLI from this checkout.
install:
    cargo install --locked --path crates/locksmith-cli

# Time the public CLI workloads locally with hyperfine.
bench:
    #!/bin/sh
    set -eu
    cargo build --locked --release -p locksmith-cli
    export PATH="$PWD/target/release:$PATH"
    LOCKSMITH_BENCH_DIR=$(mktemp -d)
    export LOCKSMITH_BENCH_DIR
    trap 'rm -r "$LOCKSMITH_BENCH_DIR"' EXIT
    sh benchmarks/prepare.sh "$LOCKSMITH_BENCH_DIR"
    for command in merge merge-context validate-workspace converge repair inspect inspect-external-1000 inspect-external-4000; do
        hyperfine --shell=none --warmup 2 --runs 11 "benchmarks/cli $command"
    done
    for command in registry-64 registry-512; do
        benchmarks/cli "$command" --hyperfine
    done

# Describe a user-facing change and select its release level.
change:
    knope change

# Check how pending changesets will appear in the changelog.
check-changesets:
    sh scripts/check-changesets.sh

# Apply pending changesets to the workspace versions and changelog.
prepare-release:
    knope prepare-release

[private]
_test-doc:
    cargo test --workspace --exclude locksmith-node --doc --locked

# Run the Rust tests and documentation examples.
test: _test-doc
    cargo test --workspace --all-targets --locked

# Check production dependencies and the Rust/Node source contracts.
check-sources:
    cargo run --locked --quiet -p source-checks

[private]
_check-workspace: check-changesets fmt-check check-sources lint doc-check

# Run the changeset and Rust checks on the current toolchain.
check: _check-workspace test

# Exercise public regression controls and require coverage on changed Rust lines.
[positional-arguments]
test-quality base="origin/main": _check-workspace _test-doc
    #!/bin/sh
    set -eu
    mkdir -p target/test-quality
    python3 tools/test-quality/test_coverage.py
    cargo llvm-cov --workspace --all-targets --locked --lcov --output-path target/test-quality/coverage.lcov
    python3 tools/test-quality/check_coverage.py "$1" target/test-quality/coverage.lcov
    python3 tools/test-quality/check_mutations.py

# Exercise canonical YAML with real pnpm seeds and save failing inputs for replay.
[positional-arguments]
fuzz seconds="300":
    #!/bin/sh
    set -eu
    cargo metadata --locked --format-version 1 >/dev/null
    mkdir -p fuzz/corpus/yaml_roundtrip
    cargo +nightly fuzz run --features fuzzing yaml_roundtrip fuzz/corpus/yaml_roundtrip fuzz/seeds crates/locksmith/tests/fixtures/concurrent-additions -- -max_total_time="$1" -max_len=8192

# Run integration tests with an exact pnpm release, or a supplied PNPM_BIN.
[positional-arguments]
test-pnpm version="10.34.9":
    #!/bin/sh
    set -eu
    if [ -z "${PNPM_BIN:-}" ]; then
        PNPM_BIN=$(npm exec --yes --package="pnpm@$1" -- sh -c 'command -v pnpm')
    fi
    export PNPM_BIN
    cargo test --test pnpm --test registry --locked -- --ignored --nocapture --test-threads=1

# Validate the skill with the pinned, clone-local agnix.
lint-skill:
    #!/bin/sh
    set -eu
    tools_dir="$(git rev-parse --path-format=absolute --git-common-dir)/locksmith-tools"
    cargo install --root "$tools_dir" --locked agnix-cli --version '=0.62.1'
    "$tools_dir/bin/agnix" skills/locksmith

[private]
_skill-eval-deps:
    cd evals/locksmith-skill && corepack pnpm install --frozen-lockfile

# Sign in with the same Codex CLI used for the evaluation.
eval-skill-login: _skill-eval-deps
    evals/locksmith-skill/node_modules/.bin/codex login

# Measure skill selection with the local Codex login.
[positional-arguments]
eval-skill *args: _skill-eval-deps
    sh evals/locksmith-skill/run.sh "$@"

# Open results from local Promptfoo runs.
[positional-arguments]
eval-skill-view *args: _skill-eval-deps
    evals/locksmith-skill/node_modules/.bin/promptfoo view "$@"
