#!/bin/sh
set -eu

workdir=$(mktemp -d)
trap 'rm -r -- "$workdir"' EXIT
for project in pnpm npm; do
    mkdir -p "$workdir/$project/.agents/skills"
    cp -R skills/locksmith "$workdir/$project/.agents/skills/"
done

fixture="$PWD/examples/converge"
cp -R "$fixture/before/." "$workdir/pnpm/"
(cd "$workdir/pnpm" && sh "$fixture/sites.sh")
echo '{"name":"npm-example","private":true}' > "$workdir/npm/package.json"
npm --prefix "$workdir/npm" install --package-lock-only --ignore-scripts --offline --no-audit --no-fund

LOCKSMITH_EVAL_WORKDIR=$(cd "$workdir" && pwd -P)
export LOCKSMITH_EVAL_WORKDIR
eval_dir=$(dirname "$0")
"$eval_dir/node_modules/.bin/promptfoo" eval -c "$eval_dir/promptfooconfig.yaml" --no-cache "$@"
