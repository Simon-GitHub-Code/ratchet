#!/usr/bin/env python3
"""Read a JUnit XML shared report and verify a named slice of tests ran and passed."""

from __future__ import annotations

import argparse
import sys
from dataclasses import dataclass
from pathlib import Path
from xml.parsers import expat


@dataclass(frozen=True)
class SliceResult:
    matched: int
    passed: int
    failures: tuple[str, ...]
    skipped: int


def testcase_label(attrs: dict[str, str]) -> str:
    parts = [
        part
        for part in (attrs.get("file", ""), attrs.get("classname", ""), attrs.get("name", ""))
        if part
    ]
    return " :: ".join(parts)


def matches_any(attrs: dict[str, str], patterns: tuple[str, ...]) -> bool:
    fields = (attrs.get("file", ""), attrs.get("classname", ""), attrs.get("name", ""))
    return any(pattern in field for pattern in patterns for field in fields if field)


class _Collector:
    def __init__(self, patterns: tuple[str, ...], *, allow_skipped: bool) -> None:
        self.patterns = patterns
        self.allow_skipped = allow_skipped
        self.matched = 0
        self.passed = 0
        self.skipped = 0
        self.failures: list[str] = []
        self.label: str | None = None
        self.outcome: str | None = None
        self.message = ""

    def start(self, name: str, attrs: dict[str, str]) -> None:
        if name == "testcase":
            if not self.patterns or matches_any(attrs, self.patterns):
                self.matched += 1
                self.label = testcase_label(attrs)
                self.outcome = "pass"
                self.message = ""
        elif self.label is not None and name in ("failure", "error"):
            self.outcome = "fail"
            self.message = attrs.get("message", "").strip()
        elif self.label is not None and name == "skipped" and self.outcome == "pass":
            self.outcome = "skipped"

    def end(self, name: str) -> None:
        if name != "testcase" or self.label is None:
            return
        if self.outcome == "fail":
            self.failures.append(f"{self.label}: {self.message}" if self.message else self.label)
        elif self.outcome == "skipped":
            self.skipped += 1
            if not self.allow_skipped:
                self.failures.append(f"{self.label}: skipped")
        else:
            self.passed += 1
        self.label = None
        self.outcome = None
        self.message = ""


def evaluate_report(
    report: Path,
    patterns: tuple[str, ...],
    *,
    allow_skipped: bool = False,
) -> SliceResult:
    collector = _Collector(patterns, allow_skipped=allow_skipped)
    parser = expat.ParserCreate()
    parser.StartElementHandler = collector.start
    parser.EndElementHandler = collector.end
    with report.open("rb") as handle:
        parser.ParseFile(handle)
    return SliceResult(
        collector.matched,
        collector.passed,
        tuple(collector.failures),
        collector.skipped,
    )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="junit_slice.py", description=__doc__)
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--match", action="append", default=[], dest="matches")
    parser.add_argument("--allow-skipped", action="store_true")
    options = parser.parse_args(argv)
    if not options.report.is_file():
        print(f"junit-slice: red: missing report {options.report}", file=sys.stderr)
        return 1
    try:
        result = evaluate_report(
            options.report,
            tuple(options.matches),
            allow_skipped=options.allow_skipped,
        )
    except expat.ExpatError as err:
        print(f"junit-slice: red: invalid XML in {options.report}: {err}", file=sys.stderr)
        return 1
    if result.matched == 0:
        joined = ", ".join(options.matches) if options.matches else "*"
        print(f"junit-slice: red: 0 tests matched ({joined}) in {options.report}", file=sys.stderr)
        return 1
    if result.failures:
        for line in result.failures[:40]:
            print(f"junit-slice: FAIL {line}", file=sys.stderr)
        print(
            f"junit-slice: red: {len(result.failures)} failure(s) across {result.matched} test(s)",
            file=sys.stderr,
        )
        return 1
    print(f"junit-slice: green: {result.passed} test(s) passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
