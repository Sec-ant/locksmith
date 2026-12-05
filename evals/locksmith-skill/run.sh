#!/bin/sh
set -eu

# A caller running inside a Git hook may export its worktree and index.
local_git_vars=$(git rev-parse --local-env-vars)
for var in $local_git_vars; do
    unset "$var"
done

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

# Revision-based plans need the same baseline in both package-manager fixtures.
for project in pnpm npm; do
    (
        cd "$workdir/$project"
        git init --quiet -b main
        git config user.name 'Skill Eval'
        git config user.email 'skill-eval@example.invalid'
        git config commit.gpgSign false
        git config core.hooksPath /dev/null
        git add --force -- .
        git commit --quiet -m 'Workspace baseline'
        git update-ref refs/remotes/origin/main HEAD
    )
done

eval_dir=$(dirname "$0")
pnpm_runner=$(cd "$eval_dir" && node -p "require('./package.json').packageManager")

# Build real conflicts with the package manager that owns each lockfile.
conflict_checkout() (
    manager=$1
    checkout=$2
    operation=$3
    cp -R "$workdir/$manager" "$workdir/$checkout"
    cd "$workdir/$checkout"

    for branch in topic main; do
        if [ "$branch" = topic ]; then
            git switch --quiet -c topic
            member=editor
            version=1.0.1
        else
            git switch --quiet main
            member=site-01
            version=1.1.0
        fi
        if [ "$manager" = pnpm ]; then
            lockfile=pnpm-lock.yaml
            npm pkg set "dependencies.$member=workspace:*" "scripts.check=pnpm --filter $member exec node --version"
            corepack "$pnpm_runner" install --offline --lockfile-only --ignore-scripts
        else
            lockfile=package-lock.json
            npm pkg set "version=$version"
            npm install --package-lock-only --ignore-scripts --offline --no-audit --no-fund
        fi
        git add -- package.json "$lockfile"
        git commit --quiet -m "Update project on $branch"
    done
    git update-ref refs/remotes/origin/main main

    if [ "$operation" = rebase ]; then
        git switch --quiet topic
        operation_head=REBASE_HEAD
        set -- rebase main
    else
        operation_head=MERGE_HEAD
        set -- merge --no-ff --no-edit topic
    fi
    if output=$(git "$@" 2>&1); then
        echo "Expected a $lockfile conflict" >&2
        exit 1
    fi
    if ! git rev-parse --verify --quiet "$operation_head" >/dev/null ||
        [ "$(git ls-files -u -- "$lockfile" | wc -l)" -ne 3 ]; then
        printf '%s\n' "$output" >&2
        exit 1
    fi
)
conflict_checkout pnpm project-a rebase
conflict_checkout pnpm project-b merge
conflict_checkout npm project-c rebase

LOCKSMITH_EVAL_WORKDIR=$(cd "$workdir" && pwd -P)
export LOCKSMITH_EVAL_WORKDIR
"$eval_dir/node_modules/.bin/promptfoo" eval -c "$eval_dir/promptfooconfig.yaml" --no-cache "$@"
