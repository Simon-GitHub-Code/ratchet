#!/usr/bin/env python3
from __future__ import annotations

import argparse
import fcntl
import json
import os
import re
import sys
from collections import Counter
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import TYPE_CHECKING

import architecture
import gatelib
import markdown_text

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "hooks"))
from ratchet_guards import globs

if TYPE_CHECKING:
    from collections.abc import Iterable, Mapping, Sequence

EVENT = "drift"
EVENTS_LOG = "events.tsv"
EVENTS_HEADER = "date\tevent\tsign\tstatus"
LEGACY_EVENTS_HEADER = "date\tevent\tsign\tanswer"
EVENTS_HEADERS = frozenset({EVENTS_HEADER, LEGACY_EVENTS_HEADER})
EVENTS_COLUMNS = 4
DECLINED = "declined"

DEFAULT_WINDOW = 15
MIN_COMMITS = 5
MAX_COMMIT_FILES = 30
COCHANGE_RATIO = 0.40
MIN_COCHANGE = 4
HOTSPOT_RATIO = 0.35
MIN_HOTSPOT = 5
CROWDING_RATIO = 0.20
MIN_CROWDED = 5
CROWDING_BAND = 0.85
MIN_FILE_LIMIT = 100
MAX_FILE_LIMIT = 5000
MAX_REPORTED = 2

COMMIT_MARKER = "RATCHET_DRIFT_COMMIT"
TEST_PATHS_SECTION = "## Test paths"
LIMITS_SECTION = "## Limits"
FILE_LIMIT_PATTERNS = (
    re.compile(
        r"\b(\d{3,4})\s+(?:non-blank\s+|source\s+|physical\s+)?lines?\s+per\s+(?:product\s+)?(?:file|module)\b",
        re.IGNORECASE,
    ),
    re.compile(
        r"\b(?:file|module)\s+(?:length|size|cap|limit)[^.\n]{0,40}?(\d{3,4})\s*(?:-|\s)?(?:non-blank\s+|source\s+|physical\s+)?lines?\b",
        re.IGNORECASE,
    ),
    re.compile(
        r"\b(\d{3,4})\s*-\s*line\s+(?:runaway\s+)?(?:limit|cap|guard|file|module)\b",
        re.IGNORECASE,
    ),
)
FALLBACK_SKIP_PREFIXES = (
    "docs/",
    ".github/",
    "quality/",
    "guards/",
    ".ratchet/",
    ".scratch/",
    "tests/",
    "test/",
)
FALLBACK_SKIP_NAMES = frozenset({"justfile", "makefile", "license", "readme.md"})


@dataclass(frozen=True)
class CoChange:
    first: str
    second: str
    count: int
    total: int


@dataclass(frozen=True)
class Hotspot:
    path: str
    count: int
    total: int


@dataclass(frozen=True)
class Crowding:
    crowded: int
    total: int
    ceiling: int


@dataclass(frozen=True)
class Report:
    commits: int
    cochanges: tuple[CoChange, ...]
    hotspots: tuple[Hotspot, ...]
    crowding: Crowding | None

    def signals(self) -> dict[str, int]:
        out: dict[str, int] = {}
        for pair in self.cochanges[:MAX_REPORTED]:
            out[f"cochange:{pair.first}<->{pair.second}"] = pair.count
        for spot in self.hotspots[:MAX_REPORTED]:
            out[f"hotspot:{spot.path}"] = spot.count
        if self.crowding is not None:
            out["crowding"] = self.crowding.crowded
        return out


def part_globs(binding: str) -> tuple[str, ...]:
    table = markdown_text.table(binding, architecture.SECTION)
    if table is None or table.header != architecture.COLUMNS:
        return ()
    found: list[str] = []
    for _, path_cell, _ in table.rows:
        found.extend(markdown_text.ticked(path_cell))
    return tuple(found)


def excluded_globs(binding: str) -> tuple[str, ...]:
    body = markdown_text.section(binding, TEST_PATHS_SECTION)
    bullets = markdown_text.bullets(body)
    found: list[str] = []
    for key in ("Tests", "Generated"):
        value = bullets.get(key, "")
        if value and not value.startswith(("none:", "<")):
            found.extend(markdown_text.ticked(value))
    return tuple(found)


def file_length_limit(binding: str) -> int | None:
    body = markdown_text.section(binding, LIMITS_SECTION)
    for pattern in FILE_LIMIT_PATTERNS:
        match = pattern.search(body)
        if match is not None:
            value = int(match.group(1))
            if MIN_FILE_LIMIT <= value <= MAX_FILE_LIMIT:
                return value
    return None


def is_product_path(
    path: str,
    *,
    parts: Sequence[str],
    excluded: Sequence[str],
) -> bool:
    lower = path.lower()
    if lower.endswith((".md", ".lock", "lock.json", "lock.yaml")):
        return False
    if any(globs.matches(path, pat) for pat in excluded):
        return False
    if parts:
        return any(globs.matches(path, pat) for pat in parts)
    name = Path(path).name.lower()
    if name in FALLBACK_SKIP_NAMES or lower.startswith(FALLBACK_SKIP_PREFIXES):
        return False
    return "test" not in name and "spec" not in name


def parse_git_commits(log_output: str) -> list[list[str]]:
    commits: list[list[str]] = []
    current: list[str] | None = None
    for raw in log_output.splitlines():
        line = raw.strip()
        if line == COMMIT_MARKER:
            if current is not None:
                commits.append(current)
            current = []
        elif line and current is not None:
            current.append(line)
    if current is not None:
        commits.append(current)
    return commits


def analyze_commits(
    commits: Sequence[Sequence[str]],
    *,
    window: int = DEFAULT_WINDOW,
) -> tuple[int, list[CoChange], list[Hotspot]]:
    scoped: list[list[str]] = []
    for files in commits:
        unique = sorted(set(files))
        if 1 <= len(unique) <= MAX_COMMIT_FILES:
            scoped.append(unique)
            if len(scoped) >= window:
                break
    total = len(scoped)
    if total < MIN_COMMITS:
        return total, [], []
    churn: Counter[str] = Counter()
    pairs: Counter[tuple[str, str]] = Counter()
    for unique in scoped:
        for item in unique:
            churn[item] += 1
        for i, first in enumerate(unique):
            for second in unique[i + 1 :]:
                pairs[(first, second)] += 1
    hotspots = [
        Hotspot(path, count, total)
        for path, count in churn.items()
        if count >= MIN_HOTSPOT and count / total >= HOTSPOT_RATIO
    ]
    hotspots.sort(key=lambda h: (-h.count, h.path))
    cochanges = [
        CoChange(first, second, count, total)
        for (first, second), count in pairs.items()
        if count >= MIN_COCHANGE and count / total >= COCHANGE_RATIO
    ]
    cochanges.sort(key=lambda c: (-c.count, c.first, c.second))
    return total, cochanges, hotspots


def analyze_crowding(line_counts: Mapping[str, int], ceiling: int | None) -> Crowding | None:
    if ceiling is None or len(line_counts) < MIN_CROWDED:
        return None
    floor = int(ceiling * CROWDING_BAND)
    crowded = sum(1 for count in line_counts.values() if count >= floor)
    if crowded >= MIN_CROWDED and crowded / len(line_counts) >= CROWDING_RATIO:
        return Crowding(crowded, len(line_counts), ceiling)
    return None


def measure(root: Path, *, window: int = DEFAULT_WINDOW) -> Report:
    binding = gatelib.read_text(root / gatelib.BINDING) or ""
    parts = part_globs(binding)
    excluded = excluded_globs(binding)
    limit = file_length_limit(binding)
    raw_log = (
        gatelib.git(
            root,
            "log",
            "--first-parent",
            f"-n{window * 4}",
            f"--format=format:{COMMIT_MARKER}",
            "--name-only",
        )
        or ""
    )
    filtered = [
        [p for p in files if is_product_path(p, parts=parts, excluded=excluded)]
        for files in parse_git_commits(raw_log)
    ]
    total, cochanges, hotspots = analyze_commits(filtered, window=window)
    crowding: Crowding | None = None
    if limit is not None:
        counts: dict[str, int] = {}
        for rel in gatelib.tracked_paths(root):
            if not is_product_path(rel, parts=parts, excluded=excluded):
                continue
            text = gatelib.read_text(root / rel)
            if text is not None:
                counts[rel] = len(text.splitlines())
        crowding = analyze_crowding(counts, limit)
    return Report(total, tuple(cochanges), tuple(hotspots), crowding)


def read_events(root: Path) -> list[list[str]]:
    lines = (gatelib.read_text(root / gatelib.STATE / EVENTS_LOG) or "").splitlines()
    if not lines:
        return []
    body = lines[1:] if lines[0] in EVENTS_HEADERS else lines
    return [cells for row in body if len(cells := row.split("\t")) == EVENTS_COLUMNS]


def append_events(root: Path, rows: Iterable[str]) -> None:
    log = gatelib.state_dir(root) / EVENTS_LOG
    with log.open("a+", encoding="utf-8") as handle:
        fcntl.flock(handle, fcntl.LOCK_EX)
        try:
            handle.seek(0, os.SEEK_END)
            if handle.tell() == 0:
                handle.write(EVENTS_HEADER + "\n")
            for row in rows:
                handle.write(row + "\n")
            handle.flush()
        finally:
            fcntl.flock(handle, fcntl.LOCK_UN)


def declined_scores(root: Path) -> dict[str, int]:
    scores: dict[str, int] = {}
    for cells in read_events(root):
        if cells[1] != EVENT:
            continue
        key, sep, raw = cells[2].rpartition("=")
        if sep and raw.isdigit():
            val = int(raw)
            if val > scores.get(key, -1):
                scores[key] = val
    return scores


def fresh_signals(report: Report, declined: Mapping[str, int]) -> dict[str, int]:
    return {
        key: score
        for key, score in report.signals().items()
        if key not in declined or score > declined[key]
    }


def format_proposal(report: Report, fresh: Mapping[str, int]) -> str | None:
    if not fresh:
        return None
    snippets: list[str] = []
    for pair in report.cochanges[:MAX_REPORTED]:
        key = f"cochange:{pair.first}<->{pair.second}"
        if key in fresh:
            snippets.append(
                f"co-change `{pair.first}` <-> `{pair.second}` ({pair.count}/{pair.total} PRs)"
            )
    for spot in report.hotspots[:MAX_REPORTED]:
        key = f"hotspot:{spot.path}"
        if key in fresh:
            snippets.append(f"hotspot `{spot.path}` ({spot.count}/{spot.total} PRs)")
    if report.crowding is not None and "crowding" in fresh:
        c = report.crowding
        snippets.append(
            f"file-cap crowding ({c.crowded}/{c.total} files near {c.ceiling}-line limit)"
        )
    return (
        f"structural-drift tripwire over the last {report.commits} product changes: "
        f"{'; '.join(snippets)}. Consider `/ratchet:architecture` or a structural refactoring"
        " pass (run `route.py --decline drift` to snooze until metrics worsen)"
    )


def proposals(root: Path, *, window: int = DEFAULT_WINDOW) -> list[str]:
    report = measure(root, window=window)
    line = format_proposal(report, fresh_signals(report, declined_scores(root)))
    return [line] if line else []


def decline(root: Path, *, today: str, window: int = DEFAULT_WINDOW) -> int:
    report = measure(root, window=window)
    fresh = fresh_signals(report, declined_scores(root))
    if not fresh:
        print("route: no structural-drift tripwire is active, so there is nothing to decline")
        return 2
    append_events(
        root,
        (f"{today}\t{EVENT}\t{key}={score}\t{DECLINED}" for key, score in sorted(fresh.items())),
    )
    print("route: `drift` is snoozed until a new signal appears or an existing one worsens")
    return 0


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(prog="drift.py")
    parser.add_argument("--root", type=Path, default=Path())
    parser.add_argument("--window", type=int, default=DEFAULT_WINDOW)
    parser.add_argument("--json", action="store_true", dest="as_json")
    options = parser.parse_args(argv[1:])
    root = options.root.resolve()
    report = measure(root, window=options.window)
    fresh = fresh_signals(report, declined_scores(root))
    line = format_proposal(report, fresh)
    if options.as_json:
        payload = {
            "commits": report.commits,
            "cochanges": [asdict(item) for item in report.cochanges],
            "hotspots": [asdict(item) for item in report.hotspots],
            "crowding": asdict(report.crowding) if report.crowding is not None else None,
            "proposal": line,
        }
        print(json.dumps(payload, indent=2))
    elif line:
        print(line)
    else:
        print(f"drift: clean ({report.commits} product changes inspected)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
