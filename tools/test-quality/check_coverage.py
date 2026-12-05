"""Require changed, instrumented core and CLI lines to execute in Rust tests."""
import argparse
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

SOURCES = ["crates/locksmith/src", "crates/locksmith-cli/src"]
HUNK = re.compile(rb"^@@ -[0-9,]+ \+(\d+)(?:,(\d+))? @@", re.MULTILINE)


def git(*args, env=None):
    return subprocess.check_output(["git", "--literal-pathspecs", *args], env=env)


def paths(output):
    return [Path(os.fsdecode(name)) for name in output.split(b"\0") if name]


def changed_lines(base):
    ancestor = git("merge-base", base, "HEAD").decode().strip()
    untracked = [p for p in paths(git("ls-files", "--others", "--exclude-standard", "-z",
                                      "--", *SOURCES)) if p.suffix == ".rs"]
    if not untracked:
        yield from diff_lines(ancestor, None)
        return
    # Let Git match unstaged moves by registering new paths in a private index.
    with tempfile.TemporaryDirectory() as directory:
        index = Path(directory) / "index"
        raw_index_path = git("rev-parse", "--path-format=absolute", "--git-path", "index")
        current = Path(os.fsdecode(raw_index_path.rstrip(b"\n")))
        if current.exists():
            shutil.copyfile(current, index)
        env = {**os.environ, "GIT_INDEX_FILE": str(index)}
        git("add", "--intent-to-add", "--", *untracked, env=env)
        yield from diff_lines(ancestor, env)


def diff_lines(ancestor, env):
    tracked = iter(git("diff", "--find-renames", "--name-status", "--diff-filter=AMRT",
                       "-z", ancestor, "--", *SOURCES, env=env).rstrip(b"\0").split(b"\0"))
    for status in tracked:
        if not status:
            continue
        previous = Path(os.fsdecode(next(tracked)))
        paths_for_diff = [previous]
        if status.startswith(b"R"):
            paths_for_diff.append(Path(os.fsdecode(next(tracked))))
        path = paths_for_diff[-1]
        if path.suffix != ".rs":
            continue
        diff = git("diff", "--no-ext-diff", "--no-color", "--find-renames", "-U0", "--inter-hunk-context=0",
                   ancestor, "--", *paths_for_diff, env=env)
        lines = set()
        for start, count in HUNK.findall(diff):
            lines.update(range(int(start), int(start) + int(count or b"1")))
        if lines:
            yield path, lines


def read_hits(report):
    files = {}
    with report.open(encoding="utf-8") as data:
        for line in data:
            if line.startswith("SF:"):
                path = Path(line[3:].rstrip("\n")).resolve()
                hits = files.setdefault(path, {})
            elif line.startswith("DA:"):
                number, count, *_ = line[3:].split(",")
                n = int(number)
                hits[n] = hits.get(n, 0) + int(count)
    return files


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base")
    parser.add_argument("lcov", type=Path)
    args = parser.parse_args()
    hits = read_hits(args.lcov)
    for source in SOURCES:
        if not any(path.is_relative_to(Path(source).resolve()) for path in hits):
            raise SystemExit(f"Coverage report has no sources under {source}")
    total = 0
    missing = []
    for path, lines in changed_lines(args.base):
        records = hits.get(path.resolve())
        if records is None:
            print(f"{path}: no executable lines reported for this configuration")
            continue
        measured = lines.intersection(records)
        total += len(measured)
        missing.extend(f"{path.as_posix()}:{n}" for n in sorted(measured) if records[n] == 0)
    print(f"Changed executable Rust lines covered: {total - len(missing)}/{total}")
    if missing:
        raise SystemExit("\n".join(missing))


if __name__ == "__main__":
    main()
