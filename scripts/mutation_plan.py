#!/usr/bin/env python3
from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path
from typing import TYPE_CHECKING

import gatelib

if TYPE_CHECKING:
    from collections.abc import Sequence

RANGE_SPEC = re.compile(r"^(?P<path>.+?):(?P<start>\d+)-(?P<end>\d+)$")
WHOLE_FILE_LINES = 1_000_000


def parse_shard(spec: str) -> tuple[int, int]:
    left, sep, right = spec.partition("/")
    if not (sep and left.isascii() and left.isdigit() and right.isascii() and right.isdigit()):
        message = f"invalid shard '{spec}': expected K/N with 1 <= K <= N"
        raise argparse.ArgumentTypeError(message)
    index, total = int(left), int(right)
    if index < 1 or index > total:
        message = f"invalid shard '{spec}': expected 1 <= K <= N"
        raise argparse.ArgumentTypeError(message)
    return index, total


def _merge_spans(path: str, spans: Sequence[tuple[int, int]]) -> list[str]:
    ordered = sorted(spans)
    merged: list[str] = []
    cur_lo, cur_hi = ordered[0]
    for lo, hi in ordered[1:]:
        if lo <= cur_hi + 1:
            cur_hi = max(cur_hi, hi)
        else:
            merged.append(f"{path}:{cur_lo}-{cur_hi}")
            cur_lo, cur_hi = lo, hi
    merged.append(f"{path}:{cur_lo}-{cur_hi}")
    return merged


def normalize_items(
    raw: Sequence[str], *, includes: Sequence[str] = (), excludes: Sequence[str] = ()
) -> list[str]:
    whole: set[str] = set()
    ranges: dict[str, list[tuple[int, int]]] = {}
    for entry in raw:
        item = entry.strip()
        if not item:
            continue
        match = RANGE_SPEC.match(item)
        path = match["path"] if match else item
        if includes and not gatelib.matches(path, list(includes)):
            continue
        if excludes and gatelib.matches(path, list(excludes)):
            continue
        if match:
            start, end = int(match["start"]), int(match["end"])
            ranges.setdefault(path, []).append((min(start, end), max(start, end)))
        else:
            whole.add(path)
    merged: list[str] = []
    for path in sorted(whole | ranges.keys()):
        if path in whole:
            merged.append(path)
        else:
            merged.extend(_merge_spans(path, ranges[path]))
    return merged


def shard_round_robin(items: Sequence[str], index: int, total: int) -> list[str]:
    return [item for pos, item in enumerate(items) if (pos % total) + 1 == index]


def render_diff(items: Sequence[str]) -> str:
    by_file: dict[str, list[tuple[int, int]]] = {}
    for item in items:
        match = RANGE_SPEC.match(item)
        if match:
            by_file.setdefault(match["path"], []).append((int(match["start"]), int(match["end"])))
        else:
            by_file.setdefault(item, []).append((1, WHOLE_FILE_LINES))
    chunks: list[str] = []
    for path, spans in by_file.items():
        chunks.append(f"--- a/{path}\n+++ b/{path}\n")
        for lo, hi in spans:
            count = hi - lo + 1
            chunks.append(f"@@ -{lo},0 +{lo},{count} @@\n")
            chunks.append("+\n" if count == WHOLE_FILE_LINES else "+\n" * count)
    return "".join(chunks)


def main(argv: Sequence[str]) -> int:
    parser = argparse.ArgumentParser(prog="mutation_plan.py")
    parser.add_argument("--input", type=Path)
    parser.add_argument("--glob", action="append", default=[], dest="includes")
    parser.add_argument("--exclude", action="append", default=[], dest="excludes")
    parser.add_argument("--shard", type=parse_shard, default=(1, 1))
    parser.add_argument("--format", choices=("lines", "csv", "diff"), default="lines")
    parser.add_argument("items", nargs="*")
    options = parser.parse_args(argv[1:])
    if options.items:
        raw = list(options.items)
    elif options.input is not None:
        raw = options.input.read_text(encoding="utf-8").splitlines()
    else:
        raw = sys.stdin.read().splitlines()
    planned = normalize_items(raw, includes=options.includes, excludes=options.excludes)
    sliced = shard_round_robin(planned, *options.shard)
    if not sliced:
        return 0
    if options.format == "csv":
        sys.stdout.write(",".join(sliced) + "\n")
    elif options.format == "diff":
        sys.stdout.write(render_diff(sliced))
    else:
        sys.stdout.write("\n".join(sliced) + "\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
