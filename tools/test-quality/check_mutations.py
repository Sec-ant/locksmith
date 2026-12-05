"""Check each public regression test against a buildable version of its fault."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[2]
MUTATIONS = [
    ("keep-retired-peer", "contextual_merge",
     "override_peer_rebinding::ordinary_overrides_remove_obsolete_transitive_provider_requirements"),
    ("drop-sibling-peer", "contextual_merge",
     "override_peer_rebinding::ordinary_overrides_keep_transitive_providers_used_by_a_sibling"),
    ("lose-document-boundary", "compatibility",
     "a_bom_separates_environment_comments_from_project_directives"),
    ("prefer-extension-over-publication", "convergence",
     "extension_rule_evidence::a_link_extension_respects_published_dependencies_and_explicit_overrides"),
    ("ignore-release-integrity", "convergence",
     "extension_rule_evidence::only_the_locked_release_can_supply_a_shadowing_declaration"),
]


def check_test(workspace, target, name, environment, *, mutated):
    command = ["cargo", "test", "--locked", "--manifest-path", str(workspace / "Cargo.toml"),
               "-p", "es-locksmith", "--test", target,
               "--", "--exact", name, "--color", "never"]
    result = subprocess.run(command, cwd=ROOT, env=environment, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, text=True)
    expected = "FAILED" if mutated else "ok"
    status = 101 if mutated else 0
    if result.returncode != status or f"test {name} ... {expected}" not in result.stdout.splitlines():
        raise SystemExit(f"{result.stdout}\nExpected {name} to report {expected} (exit {status}).")


def main():
    patches = Path(__file__).with_name("mutations")
    registered = {fault for fault, _, _ in MUTATIONS}
    present = {patch.stem for patch in patches.glob("*.patch")}
    if present != registered:
        raise SystemExit(f"Mutation files and registered tests disagree: {sorted(present ^ registered)}")
    with tempfile.TemporaryDirectory(prefix="locksmith-mutations-") as directory:
        workspace = Path(directory)
        local_git = subprocess.check_output(["git", "rev-parse", "--local-env-vars"], text=True).splitlines()
        environment = {name: value for name, value in os.environ.items() if name not in local_git}
        environment["CARGO_TARGET_DIR"] = str(workspace / "target")
        environment["GIT_CEILING_DIRECTORIES"] = str(workspace.parent.resolve())
        for tree in ("crates", "tools/source-checks", "fuzz/fuzz_targets"):
            shutil.copytree(ROOT / tree, workspace / tree)
        for file in ("Cargo.toml", "Cargo.lock", "README.md", "fuzz/Cargo.toml"):
            shutil.copy2(ROOT / file, workspace / file)
        for fault, target, name in MUTATIONS:
            patch = patches / f"{fault}.patch"
            apply = ["git", "apply", "--no-index", str(patch.resolve())]
            check_test(workspace, target, name, environment, mutated=False)
            subprocess.run(apply, cwd=workspace, env=environment, check=True)
            check_test(workspace, target, name, environment, mutated=True)
            subprocess.run([*apply, "--reverse"], cwd=workspace, env=environment, check=True)
            print(f"{fault}: {name} passed on the original and failed on the mutation", flush=True)


if __name__ == "__main__":
    main()
