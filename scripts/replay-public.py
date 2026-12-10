#!/usr/bin/env python3
"""Pinned public regressions, using a built locksmith and native pnpm binaries.

Run in a disposable worktree directory; this script makes no changes to
the locksmith checkout or any pre-existing repository.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile

CONVERGE = (
    ("TanStack/router", "75fe8bb8a62f0096ac933e1ed99523f780a0fadb",
     "54dfe7ff714de9ee434491d1a38d4b7625a1a5d6", "12.18.0"),
    ("directus/directus", "40d36178812c5835fbe23b2c65a582bed19e9526",
     "bab483f4bb28cab48905ed3c7a7be9949902949d", "12.4.1"),
    ("vueuse/vueuse", "3ab241e68aa768328403d98719b87c1f32f16763",
     "bd187a7ff0a793df754e9dc56c206298493ce81a", "12.16.1"),
)
NEXT = ("vercel/next.js", "1546eac68f797b059c51cb3f5cef80d9289a40d0", "12.23.0")
DIFY = ("langgenius/dify", "0f9fe1572b6cf4640128793d97523cdf62b26d6c", "12.25.1")


def command(*args, cwd, env, allowed=(0,)):
    result = subprocess.run(args, cwd=cwd, env=env, capture_output=True, check=False, timeout=360)
    if result.returncode not in allowed:
        raise RuntimeError(f"{args}: {result.returncode}\n{result.stderr.decode(errors='replace')}\n"
                           f"{result.stdout.decode(errors='replace')}")
    return result.stdout


def checkout(root, repo, sha, env, parent=None):
    path = root / repo.replace("/", "-")
    path.mkdir()
    command("git", "init", "-q", cwd=path, env=env)
    command("git", "remote", "add", "origin", f"https://github.com/{repo}.git", cwd=path, env=env)
    command("git", "fetch", "--depth=1", "--filter=blob:none", "origin", sha,
            *([parent] if parent else []), cwd=path, env=env)
    command("git", "checkout", "--detach", sha, cwd=path, env=env)
    return path


def run(root, locksmith, runners, env):
    def pnpm(version, path, *args, allowed=(0,)):
        exe = runners / version / "pnpm"
        assert command(exe, "--version", cwd=path, env=env).decode().strip() == version
        return command(exe, *args, cwd=path, env=env, allowed=allowed)

    def frozen(version, path):
        lock = path / "pnpm-lock.yaml"
        before = hashlib.sha256(lock.read_bytes()).digest()
        pnpm(version, path, "install", "--lockfile-only", "--frozen-lockfile",
             "--ignore-scripts", "--config.manage-package-manager-versions=false")
        assert hashlib.sha256(lock.read_bytes()).digest() == before, f"pnpm changed {path.name}"

    for repo, sha, parent, version in CONVERGE:
        path = checkout(root, repo, sha, env, parent)
        lock = path / "pnpm-lock.yaml"
        for flags in ((), ("--no-orphans",)):
            original = lock.read_bytes()
            result = command(locksmith, "converge", parent, *flags, cwd=path, env=env)
            lock.write_bytes(result)
            command(locksmith, "validate", "--workspace", *flags, cwd=path, env=env)
            frozen(version, path)
            assert command(locksmith, "converge", parent, *flags, cwd=path, env=env) == result
            lock.write_bytes(original)
        print(f"{repo}: frozen, validated, idempotent", flush=True)

    repo, sha, version = NEXT
    path = checkout(root, repo, sha, env)
    native = pnpm(version, path, "peers", "check", "--json", allowed=(0, 1))
    report = json.loads(command(locksmith, "inspect", "--json", cwd=path, env=env))
    assert "babel-plugin-react-compiler" not in json.dumps(json.loads(native))
    assert not any(group["peer"] == "babel-plugin-react-compiler" and group["wanted"] == "*"
                   for group in report["peers"])
    print(f"{repo}: native peer wildcard agrees", flush=True)

    repo, sha, version = DIFY
    path = checkout(root, repo, sha, env)
    original = (path / "pnpm-lock.yaml").read_bytes()
    command(locksmith, "validate", "--workspace", cwd=path, env=env)
    assert command(locksmith, "repair", "HEAD", cwd=path, env=env) == original
    frozen(version, path)
    print(f"{repo}: optional override validated, repaired byte-stably", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("locksmith", type=Path)
    parser.add_argument("runners", type=Path, help="directory containing <version>/pnpm")
    parser.add_argument("--workspace", type=Path, default=Path(tempfile.gettempdir()))
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="locksmith-replay-", dir=args.workspace) as tmp:
        root = Path(tmp)
        env = dict(os.environ, CI="true")
        for variable in ("HOME", "XDG_RUNTIME_DIR", "XDG_CACHE_HOME", "XDG_STATE_HOME",
                         "XDG_CONFIG_HOME", "XDG_DATA_HOME"):
            folder = root / variable.lower()
            folder.mkdir(mode=0o700)
            env[variable] = str(folder)
        run(root, args.locksmith.resolve(), args.runners.resolve(), env)
