"""Integration checks for the changed-line gate, including unstaged and new files."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

GATE = Path(__file__).with_name("check_coverage.py").resolve()


def fixture_environment():
    local_git = subprocess.check_output(["git", "rev-parse", "--local-env-vars"], text=True).splitlines()
    environment = {name: value for name, value in os.environ.items() if name not in local_git}
    environment.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
    return environment


class ChangedLineCoverage(unittest.TestCase):
    def test_a_covered_neighbor_cannot_hide_an_uncovered_change(self):
        with tempfile.TemporaryDirectory() as directory:
            repo = Path(directory)
            environment = fixture_environment()

            def git(*args):
                subprocess.run(["git", *args], cwd=repo, env=environment, check=True)

            core = repo / "crates/locksmith/src/lib.rs"
            cli = repo / "crates/locksmith-cli/src/main.rs"
            for path in (core, cli):
                path.parent.mkdir(parents=True)
                path.write_text("fn original() {}\n")
            cli.write_text("fn original() {}\nfn unchanged() {}\nfn old_tail() {}\n")
            old_name = core.with_name("previous.rs")
            old_name.write_text("fn a() {}\nfn b() {}\nfn c() {}\nfn d() {}\n")
            git("init", "-q", "--template=")
            git("config", "core.excludesFile", os.devnull)
            git("config", "diff.interHunkContext", "5")
            git("add", "crates")
            git("-c", "user.name=Fixture", "-c", "user.email=test@example.com",
                "-c", "commit.gpgsign=false", "-c", "core.hooksPath=" + os.devnull,
                "commit", "-qm", "baseline")
            moved = core.with_name("moved.rs")
            git("mv", old_name, moved)
            moved.write_text(moved.read_text().replace("fn b()", "fn edited_b()"))
            new = core.with_name("added.rs")
            new.write_text("fn new() {}\n")
            core.write_text("fn original() {}\nfn edited() {}\n")
            git("add", core)
            cli.write_text("fn changed() {}\nfn unchanged() {}\nfn new_tail() {}\n")
            report = repo / "coverage.lcov"

            def run(core_hits, new_hits):
                report.write_text(f"SF:{core}\nDA:1,5\nDA:2,{core_hits}\nend_of_record\n"
                                  f"SF:{cli}\nDA:1,1\nDA:2,0\nDA:3,1\nend_of_record\n"
                                  f"SF:{moved}\nDA:1,0\nDA:2,1\nDA:3,0\nDA:4,0\nend_of_record\n"
                                  f"SF:{new}\nDA:1,{new_hits}\nend_of_record\n")
                return subprocess.run([sys.executable, GATE, "HEAD", report], cwd=repo,
                                      env=environment, capture_output=True, text=True)

            failed = run(0, 0)
            self.assertNotEqual(failed.returncode, 0)
            self.assertIn("crates/locksmith/src/lib.rs:2", failed.stderr)
            self.assertIn("crates/locksmith/src/added.rs:1", failed.stderr)
            passed = run(1, 1)
            self.assertEqual(passed.returncode, 0, passed.stderr)
            self.assertIn("5/5", passed.stdout)

            # The same edited rename must give the same result before staging.
            git("reset", "-q", "HEAD", "--", old_name, moved)
            index = repo / ".git/index"
            staged = index.read_bytes()
            unstaged = run(1, 1)
            self.assertEqual(unstaged.returncode, 0, unstaged.stderr)
            self.assertEqual(unstaged.stdout, passed.stdout)
            self.assertEqual(index.read_bytes(), staged)

    def test_fixture_preserves_the_callers_checkout_and_index(self):
        with tempfile.TemporaryDirectory() as directory:
            caller = Path(directory) / "caller"
            caller.mkdir()
            environment = fixture_environment()

            def git(*args):
                return subprocess.check_output(["git", *args], cwd=caller, env=environment)

            git("init", "-q", "--template=")
            marker = caller / "crates" / "sentinel.rs"
            marker.parent.mkdir()
            marker.write_text("committed")
            git("add", "--force", "--", "crates")
            git("-c", "user.name=Fixture", "-c", "user.email=test@example.com",
                "commit", "-qm", "outer baseline")
            marker.write_text("staged")
            git("add", marker)
            marker.write_text("unstaged")

            excludes = Path(directory) / "ignore"
            excludes.write_text("*.rs\n")
            config = Path(directory) / "gitconfig"
            git("config", "--file", config, "core.excludesFile", excludes)
            git_dir = caller / ".git"
            index = git_dir / "index"
            child_env = {**environment, "GIT_DIR": str(git_dir), "GIT_WORK_TREE": str(caller),
                         "GIT_INDEX_FILE": str(index), "GIT_CONFIG_GLOBAL": str(config)}
            head = git("rev-parse", "HEAD")
            staged, contents = index.read_bytes(), marker.read_bytes()
            settings = (git_dir / "config").read_bytes()
            test = "ChangedLineCoverage.test_a_covered_neighbor_cannot_hide_an_uncovered_change"
            result = subprocess.run([sys.executable, Path(__file__).resolve(), test], cwd=caller,
                                    env=child_env, capture_output=True, text=True)
            self.assertEqual(git("rev-parse", "HEAD"), head)
            self.assertEqual(index.read_bytes(), staged)
            self.assertEqual(marker.read_bytes(), contents)
            self.assertEqual((git_dir / "config").read_bytes(), settings)
            self.assertEqual(result.returncode, 0, result.stderr)


if __name__ == "__main__":
    unittest.main()
