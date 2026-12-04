#!/usr/bin/env python3
from __future__ import annotations

import argparse
import re
import sys
from collections import Counter
from pathlib import Path

import flags
import gatelib

ADRS = "docs/adr"
RETIRES = re.compile(r"^\W*Retires:\s*(?P<subject>\S.*?\S|\S)\s*$")


def removed_flags(root: Path, base: str) -> list[str]:
    before_text = gatelib.show(root, base, flags.REGISTRY)
    if before_text is None:
        return []
    after_path = root / flags.REGISTRY
    after_text = gatelib.read_text(after_path)
    if after_text is None:
        return []
    before_flags, before_err = flags.parse(before_text)
    after_flags, after_err = flags.parse(after_text)
    if before_err or after_err:
        return []
    before_keys = {flags.name(entry) for entry in before_flags}
    after_keys = {flags.name(entry) for entry in after_flags}
    return sorted(before_keys - after_keys)


def retirement_adrs(root: Path, base: str) -> list[tuple[str, str]]:
    found: list[tuple[str, str]] = []
    for adr in sorted((root / ADRS).glob("*.md")):
        relative = adr.relative_to(root).as_posix()
        held = Counter((gatelib.show(root, base, relative) or "").splitlines())
        for line in (gatelib.read_text(adr) or "").splitlines():
            if held[line] > 0:
                held[line] -= 1
                continue
            if match := RETIRES.match(line):
                found.append((relative, match["subject"]))
    return found


def retirement_authority(root: Path, base: str) -> tuple[str, str] | None:
    if retired := removed_flags(root, base):
        return ("retired flag", f"{flags.REGISTRY} removes {', '.join(retired)}")
    if adrs := retirement_adrs(root, base):
        path, subject = adrs[0]
        return ("retirement ADR", f"{path} (Retires: {subject})")
    return None


def judge(root: Path, *, head: int, base_count: int, base: str | None) -> tuple[int, str]:
    if head < 0 or base_count < 0:
        return 2, f"test-counts: invalid counts (head={head}, base={base_count})"
    if head >= base_count:
        return 0, f"test-counts: green: {head} >= {base_count}"
    resolved = gatelib.base_commit(root, base)
    if resolved is not None and (authority := retirement_authority(root, resolved)) is not None:
        kind, detail = authority
        msg = (
            f"test-counts: green (re-baselined: {head} < {base_count}, authorized by {kind}"
            f" in {detail}; merge: owner)"
        )
        return 0, msg
    msg = (
        f"test-counts: red: collected test count fell from {base_count} to {head}"
        f" (remove a retired flag in {flags.REGISTRY} or add a 'Retires: <subject>' line"
        f" in an ADR under {ADRS}/ to re-baseline for owner review)"
    )
    return 1, msg


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(prog="test_counts.py")
    parser.add_argument("--root", default=".")
    parser.add_argument("--base")
    parser.add_argument("--head", type=int, required=True)
    parser.add_argument("--base-count", type=int, required=True)
    options = parser.parse_args(argv[1:])
    code, line = judge(
        Path(options.root).resolve(),
        head=options.head,
        base_count=options.base_count,
        base=options.base,
    )
    print(line)
    return code


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
