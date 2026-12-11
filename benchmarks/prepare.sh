#!/bin/sh
# Prepare the inputs once, outside the measured command.
set -eu
bench=$(CDPATH='' cd -- "$(dirname "$0")" && pwd)
fixture="$bench/../examples/converge"
cd "$1"
mkdir repository
cd repository
cp -R "$fixture/before/." .
sh "$fixture/sites.sh"

# Replicate one unchanged site so peer drift and workspace discovery span 314 projects.
copies=300
i=1
while [ "$i" -le "$copies" ]; do
  site=$(printf 'site-01-%03d' "$i")
  mkdir "apps/$site"
  sed "s/\"site-01\"/\"$site\"/" apps/site-01/package.json > "apps/$site/package.json"
  i=$((i + 1))
done
expand_lock() {
  awk -v copies="$copies" 'BEGIN { RS = "" }
    NR > 1 { print "" }
    { print }
    $1 == "apps/site-01:" {
      for (i = 1; i <= copies; i++) {
        block = $0
        sub(/apps\/site-01:/, sprintf("apps/site-01-%03d:", i), block)
        print "\n" block
      }
    }' "$1"
}
expand_lock "$fixture/before/pnpm-lock.yaml" > pnpm-lock.yaml
git init -q
git config user.name Benchmark
git config user.email benchmark@example.org
git config commit.gpgsign false
git config core.hooksPath /dev/null
git add .
git commit -qm baseline
git worktree add -q --detach ../worktree HEAD

# Repair must recover a reachable snapshot from this commit's parent.
sed '/^  js-tokens@4\.0\.0: {}$/{ N; d; }' pnpm-lock.yaml > ../damaged.yaml
cp pnpm-lock.yaml ../base.yaml
mv ../damaged.yaml pnpm-lock.yaml
git commit -qam 'Remove the js-tokens snapshot'
git tag missing-snapshot

cd ../worktree
cp "$fixture/installed/apps/editor/package.json" apps/editor/package.json
expand_lock "$fixture/installed/pnpm-lock.yaml" > pnpm-lock.yaml
expand_lock "$fixture/converged/pnpm-lock.yaml" > ../ours.yaml

# Merge independent changes: the editor adds Immer and the workspace root adds React.
add_root_react() {
  awk '$0 == "  .: {}" {
    print "  .:\n    dependencies:\n      react:\n        specifier: 18.2.0\n        version: 18.2.0"
    next
  } { print }' "$1"
}
add_root_react ../base.yaml > ../theirs.yaml
add_root_react ../ours.yaml > ../merged.yaml

# The merge combines the installed editor manifest with the other branch's root dependency.
node --input-type=module - <<'NODE'
import {readFileSync, readdirSync, writeFileSync} from 'node:fs';
import {join} from 'node:path';
const readJson = path => JSON.parse(readFileSync(path, 'utf8'));
const manifests = Object.fromEntries(readdirSync('apps', {withFileTypes: true})
  .filter(entry => entry.isDirectory())
  .map(entry => {
    const path = join('apps', entry.name);
    return [path, readJson(join(path, 'package.json'))];
  }));
const root = readJson('package.json');
(root.dependencies ??= {}).react = '18.2.0';
manifests['.'] = root;
writeFileSync('../context.json', JSON.stringify({
  target: 'ours', manifests, configurations: [{}, {}, {}], configuration: {}, patches: {},
}));
NODE

# Give the installed graph a real peer mismatch across the replicated sites.
sed "s/immer: '>=9\.0[^']*'/immer: '^11.0.0'/" pnpm-lock.yaml > ../inspect.yaml

# External links exercise publish-directory lookup once per workspace member.
for size in 1000 4000; do
  awk -v size="$size" 'BEGIN {
    print "lockfileVersion: \0479.0\047\nimporters:"
    for (i = 1; i <= size; i++)
      printf "  apps/p%d: {dependencies: {tool: {specifier: link:../../shared/tool, version: link:../../shared/tool}}}\n", i
  }' > "../external-$size.yaml"
done

export LOCKSMITH_BENCH_DIR
LOCKSMITH_BENCH_DIR=$(cd .. && pwd)
export LOCKSMITH_OUTPUT="$LOCKSMITH_BENCH_DIR/actual.yaml"
node "$bench/graph-cases.mjs" "$LOCKSMITH_BENCH_DIR"
(cd "$LOCKSMITH_BENCH_DIR/migration"
  mv before repository
  cd repository
  git init -q
  git config user.name Benchmark
  git config user.email benchmark@example.org
  git config commit.gpgsign false
  git config core.hooksPath /dev/null
  git add .
  git commit -qm baseline
  cp -R ../after/. .
)
"$bench/cli" merge
cmp ../merged.yaml ../actual.yaml
"$bench/cli" merge-context
cmp ../merged.yaml ../actual.yaml
"$bench/cli" validate-workspace
"$bench/cli" converge
cmp ../ours.yaml ../actual.yaml
"$bench/cli" converge-migration-retries
(cd "$LOCKSMITH_BENCH_DIR/migration/repository"
  cp "$LOCKSMITH_OUTPUT" pnpm-lock.yaml
  "${LOCKSMITH_BIN:-locksmith}" validate --workspace --no-orphans
  "${LOCKSMITH_BIN:-locksmith}" converge HEAD > ../repeated.yaml
  cmp "$LOCKSMITH_OUTPUT" ../repeated.yaml
  cp ../after/pnpm-lock.yaml pnpm-lock.yaml
)
test "$(grep -Ec '^[[:space:]]+"version": "1\.1\.0"$' "$LOCKSMITH_OUTPUT")" -eq 8
test "$(grep -Ec '^  "(shared-[0-9]+|z-shared)@1\.0\.0":' "$LOCKSMITH_OUTPUT")" -eq 1400
"$bench/cli" repair
cmp ../base.yaml ../actual.yaml
"$bench/cli" inspect
for size in 1000 4000; do
  "$bench/cli" "inspect-external-$size"
done

# Shared concrete peer disputes exercise ownership beyond repeated clean merges.
for case in merge-peer-shared merge-peer-disjoint merge-peer-many merge-peer-closure; do
  "$bench/cli" "$case"
  "${LOCKSMITH_BIN:-locksmith}" validate "$LOCKSMITH_OUTPUT" --no-orphans
  expected=1
  [ "$case" != merge-peer-many ] || expected=128
  [ "$case" != merge-peer-closure ] || expected=192
  actual=$(grep -Ec '"partner(-[0-9]+)?": "1\.0\.0\(host@1\.0\.0\)"' "$LOCKSMITH_OUTPUT")
  test "$actual" -eq "$expected"
done
"$bench/cli" inspect-deep
node --input-type=module - "$LOCKSMITH_OUTPUT" <<'NODE'
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
const report = JSON.parse(readFileSync(process.argv[2], 'utf8'));
assert.equal(report.summary.workspaces, 513);
assert.equal(report.summary.packages, 4113);
assert.equal(report.summary.snapshots, 4128);
assert.equal(report.summary.reachableSnapshots, 4128);
assert.equal(report.peers.length, 15);
NODE
