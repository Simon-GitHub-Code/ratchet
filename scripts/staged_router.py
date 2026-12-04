#!/usr/bin/env python3
from __future__ import annotations

import argparse
import subprocess
import sys
from pathlib import Path
from typing import TYPE_CHECKING

import gatelib

if TYPE_CHECKING:
    from collections.abc import Sequence


def staged_files(root: Path) -> list[str]:
    raw = gatelib.git(root, "diff", "--cached", "--name-only", "--diff-filter=ACMR", "-z")
    if not raw:
        return []
    return sorted({path for path in raw.split("\0") if path})


def filter_paths(
    paths: Sequence[str], *, includes: Sequence[str], excludes: Sequence[str] = ()
) -> list[str]:
    out: list[str] = []
    for path in paths:
        if includes and not gatelib.matches(path, list(includes)):
            continue
        if excludes and gatelib.matches(path, list(excludes)):
            continue
        out.append(path)
    return out


def build_command(command: Sequence[str], matched: Sequence[str], *, append: bool) -> list[str]:
    expanded: list[str] = []
    substituted = False
    for word in command:
        if word == "{files}":
            expanded.extend(matched)
            substituted = True
        else:
            expanded.append(word)
    if append and not substituted:
        expanded.extend(matched)
    return expanded


def parse(argv: Sequence[str]) -> tuple[argparse.Namespace, list[str]]:
    args = list(argv[1:])
    if "--" in args:
        cut = args.index("--")
        head, command = args[:cut], args[cut + 1 :]
    else:
        head, command = args, []
    parser = argparse.ArgumentParser(prog="staged_router.py")
    parser.add_argument("--root", default=".")
    parser.add_argument("--glob", action="append", default=[], dest="includes")
    parser.add_argument("--exclude", action="append", default=[], dest="excludes")
    parser.add_argument("--files", nargs="*")
    parser.add_argument("--append", action="store_true")
    parser.add_argument("--check", action="store_true")
    parser.add_argument("-0", "--null", action="store_true", dest="nul")
    return parser.parse_args(head), command


def main(argv: Sequence[str]) -> int:
    options, command = parse(argv)
    root = Path(options.root).resolve()
    candidates = sorted(set(options.files)) if options.files is not None else staged_files(root)
    matched = filter_paths(candidates, includes=options.includes, excludes=options.excludes)
    if options.check:
        return 0 if matched else 1
    if command:
        if not matched:
            return 0
        argv_cmd = build_command(command, matched, append=options.append)
        return subprocess.run(argv_cmd, cwd=root, check=False).returncode
    if matched:
        sep = "\0" if options.nul else "\n"
        sys.stdout.write(sep.join(matched) + sep)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
