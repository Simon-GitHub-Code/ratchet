#!/usr/bin/env python3
from __future__ import annotations

import argparse
import json
import math
import re
import statistics
import sys
from pathlib import Path
from typing import TYPE_CHECKING

import gatelib

if TYPE_CHECKING:
    from collections.abc import Mapping, Sequence

RANGE_SPEC = re.compile(r"^(?P<path>.+?):(?P<start>\d+)-(?P<end>\d+)$")
WHOLE_FILE_LINES = 1_000_000
WEIGHT_KEY_FIELDS = ("item", "path", "target", "key")
WEIGHT_VALUE_FIELDS = ("weight", "seconds", "mutants", "cost")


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


def _positive_finite(value: object) -> float | None:
    if isinstance(value, (int, float)) and not isinstance(value, bool) and 0 < value < math.inf:
        return float(value)
    return None


def parse_weight_spec(raw: str) -> tuple[str, float]:
    target, sep, cost_raw = raw.rpartition("=")
    target = target.strip()
    if not sep or not target:
        message = f"invalid weight '{raw}': expected TARGET=COST"
        raise argparse.ArgumentTypeError(message)
    try:
        cost = float(cost_raw.strip())
    except ValueError as error:
        message = f"invalid weight '{raw}': cost must be a positive finite number"
        raise argparse.ArgumentTypeError(message) from error
    if not math.isfinite(cost) or cost <= 0:
        message = f"invalid weight '{raw}': cost must be a positive finite number"
        raise argparse.ArgumentTypeError(message)
    return target, cost


def _extract_record_weight(record: Mapping[str, object]) -> tuple[str, float] | None:
    target = next(
        (
            val
            for field in WEIGHT_KEY_FIELDS
            if isinstance(val := record.get(field), str) and val.strip()
        ),
        None,
    )
    cost = next(
        (
            num
            for field in WEIGHT_VALUE_FIELDS
            if (num := _positive_finite(record.get(field))) is not None
        ),
        None,
    )
    return (target.strip(), cost) if target is not None and cost is not None else None


def load_weights(path: Path) -> dict[str, float]:
    text = path.read_text(encoding="utf-8").strip()
    if not text:
        return {}
    try:
        parsed = json.loads(text)
    except ValueError:
        parsed = None
    if isinstance(parsed, dict):
        return {
            str(key).strip(): num
            for key, val in parsed.items()
            if str(key).strip() and (num := _positive_finite(val)) is not None
        }
    samples: dict[str, list[float]] = {}
    for raw_line in text.splitlines():
        line = raw_line.strip()
        if not line:
            continue
        try:
            row = json.loads(line)
        except ValueError:
            continue
        if isinstance(row, dict) and (extracted := _extract_record_weight(row)) is not None:
            samples.setdefault(extracted[0], []).append(extracted[1])
    return {key: statistics.median(values) for key, values in samples.items()}


def item_cost(item: str, weights: Mapping[str, float], *, root: Path | None = None) -> float:
    if (direct := weights.get(item)) is not None and direct > 0:
        return direct
    match = RANGE_SPEC.match(item)
    path = match["path"] if match else item
    if (by_path := weights.get(path)) is not None and by_path > 0:
        return by_path
    if match:
        return float(int(match["end"]) - int(match["start"]) + 1)
    if root is not None and (candidate := root / path).is_file():
        return float(
            max(1, len(candidate.read_text(encoding="utf-8", errors="replace").splitlines()))
        )
    return 1.0


def shard_weighted(
    items: Sequence[str],
    index: int,
    total: int,
    *,
    weights: Mapping[str, float] | None = None,
    root: Path | None = None,
) -> list[str]:
    lookup = weights or {}
    scored = [(pos, item, item_cost(item, lookup, root=root)) for pos, item in enumerate(items)]
    scored.sort(key=lambda entry: (-entry[2], entry[0]))
    loads = [0.0] * total
    bins: list[list[tuple[int, str]]] = [[] for _ in range(total)]
    for pos, item, cost in scored:
        target = min(range(total), key=lambda idx: (loads[idx], len(bins[idx]), idx))
        bins[target].append((pos, item))
        loads[target] += cost
    return [item for _, item in sorted(bins[index - 1])]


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
    parser.add_argument("--weights", type=Path)
    parser.add_argument("--weight", action="append", default=[], type=parse_weight_spec)
    parser.add_argument("--balance", action="store_true")
    parser.add_argument("--root", type=Path, default=Path())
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
    if options.weights is not None or options.weight or options.balance:
        weights = load_weights(options.weights) if options.weights is not None else {}
        weights.update(options.weight)
        sliced = shard_weighted(
            planned, *options.shard, weights=weights, root=options.root.resolve()
        )
    else:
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
