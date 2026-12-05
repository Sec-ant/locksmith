"""Require changed, instrumented core and CLI lines to execute in Rust tests."""
import argparse
import os
from pathlib import Path
import re
import subprocess

SOURCES = ["crates/locksmith/src", "crates/locksmith-cli/src"]
HUNK = re.compile(rb"^@@ -[0-9,]+ \+(\d+)(?:,(\d+))? @@", re.MULTILINE)


def git(*args):
    return subprocess.check_output(["git", *args])


def paths(output):
    return [Path(os.fsdecode(name)) for name in output.split(b"\0") if name]


def changed_lines(base):
    ancestor = git("merge-base", base, "HEAD").decode().strip()
    tracked = iter(git("diff", "--find-renames", "--name-status", "--diff-filter=AMRT",
                       "-z", ancestor, "--", *SOURCES).rstrip(b"\0").split(b"\0"))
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
        diff = git("diff", "--no-ext-diff", "--no-color", "--find-renames", "-U0",
                   ancestor, "--", *paths_for_diff)
        lines = set()
        for start, count in HUNK.findall(diff):
            lines.update(range(int(start), int(start) + int(count or b"1")))
        if lines:
            yield path, lines
    untracked = paths(git("ls-files", "--others", "--exclude-standard", "-z", "--", *SOURCES))
    for path in untracked:
        if path.suffix == ".rs":
            yield path, set(range(1, len(path.read_bytes().splitlines()) + 1))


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
        missing.extend(f"{path}:{n}" for n in sorted(measured) if records[n] == 0)
    print(f"Changed executable Rust lines covered: {total - len(missing)}/{total}")
    if missing:
        raise SystemExit("\n".join(missing))


if __name__ == "__main__":
    main()
