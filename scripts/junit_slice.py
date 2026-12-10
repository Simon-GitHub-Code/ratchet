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
    allowed_skipped: int = 0
    unexpected_skipped: tuple[str, ...] = ()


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


def matches_prefix(attrs: dict[str, str], prefixes: tuple[str, ...]) -> bool:
    fields = (attrs.get("file", ""), attrs.get("classname", ""), attrs.get("name", ""))
    return any(field.startswith(prefix) for prefix in prefixes for field in fields if field)


class _Collector:
    def __init__(
        self,
        patterns: tuple[str, ...],
        *,
        allow_skipped: bool,
        allow_skipped_prefixes: tuple[str, ...] = (),
        allow_skipped_reasons: tuple[str, ...] = (),
    ) -> None:
        self.patterns = patterns
        self.allow_skipped = allow_skipped
        self.allow_skipped_prefixes = allow_skipped_prefixes
        self.allow_skipped_reasons = allow_skipped_reasons
        self.matched = 0
        self.passed = 0
        self.skipped = 0
        self.allowed_skipped = 0
        self.failures: list[str] = []
        self.unexpected_skipped: list[str] = []
        self.label: str | None = None
        self.attrs: dict[str, str] = {}
        self.outcome: str | None = None
        self.message = ""
        self.in_skipped = False
        self.skip_text: list[str] = []

    def _skip_allowed(self, reason: str) -> bool:
        if self.allow_skipped:
            return True
        if self.allow_skipped_prefixes and matches_prefix(self.attrs, self.allow_skipped_prefixes):
            return True
        lowered = reason.lower()
        return any(token.lower() in lowered for token in self.allow_skipped_reasons)

    def start(self, name: str, attrs: dict[str, str]) -> None:
        if name == "testcase":
            if not self.patterns or matches_any(attrs, self.patterns):
                self.matched += 1
                self.label = testcase_label(attrs)
                self.attrs = dict(attrs)
                self.outcome = "pass"
                self.message = ""
                self.skip_text = []
        elif self.label is not None and name in ("failure", "error"):
            self.outcome = "fail"
            self.message = attrs.get("message", "").strip()
        elif self.label is not None and name == "skipped" and self.outcome == "pass":
            self.outcome = "skipped"
            self.message = attrs.get("message", "").strip() or attrs.get("type", "").strip()
            self.in_skipped = True

    def text(self, data: str) -> None:
        if self.in_skipped:
            self.skip_text.append(data)

    def end(self, name: str) -> None:
        if name == "skipped":
            self.in_skipped = False
            return
        if name != "testcase" or self.label is None:
            return
        if self.outcome == "fail":
            self.failures.append(f"{self.label}: {self.message}" if self.message else self.label)
        elif self.outcome == "skipped":
            self.skipped += 1
            reason = self.message or "".join(self.skip_text).strip()
            if self._skip_allowed(reason):
                self.allowed_skipped += 1
            else:
                detail = f"{self.label}: skipped ({reason})" if reason else f"{self.label}: skipped"
                self.unexpected_skipped.append(detail)
                self.failures.append(detail)
        else:
            self.passed += 1
        self.label = None
        self.attrs = {}
        self.outcome = None
        self.message = ""
        self.skip_text = []


def evaluate_report(
    report: Path,
    patterns: tuple[str, ...],
    *,
    allow_skipped: bool = False,
    allow_skipped_prefixes: tuple[str, ...] = (),
    allow_skipped_reasons: tuple[str, ...] = (),
) -> SliceResult:
    collector = _Collector(
        patterns,
        allow_skipped=allow_skipped,
        allow_skipped_prefixes=allow_skipped_prefixes,
        allow_skipped_reasons=allow_skipped_reasons,
    )
    parser = expat.ParserCreate()
    parser.StartElementHandler = collector.start
    parser.EndElementHandler = collector.end
    parser.CharacterDataHandler = collector.text
    with report.open("rb") as handle:
        parser.ParseFile(handle)
    return SliceResult(
        collector.matched,
        collector.passed,
        tuple(collector.failures),
        collector.skipped,
        collector.allowed_skipped,
        tuple(collector.unexpected_skipped),
    )


def check_skipped(
    report: Path,
    *,
    allow_prefixes: tuple[str, ...] = (),
    allow_reasons: tuple[str, ...] = (),
) -> SliceResult:
    return evaluate_report(
        report,
        (),
        allow_skipped=False,
        allow_skipped_prefixes=allow_prefixes,
        allow_skipped_reasons=allow_reasons,
    )


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="junit_slice.py", description=__doc__)
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--match", action="append", default=[], dest="matches")
    skip_mode = parser.add_mutually_exclusive_group()
    skip_mode.add_argument("--allow-skipped", action="store_true")
    skip_mode.add_argument("--no-skipped", action="store_true")
    parser.add_argument("--check-skipped", action="store_true")
    parser.add_argument(
        "--allow-skipped-prefix",
        action="append",
        default=[],
        dest="allow_skipped_prefixes",
    )
    parser.add_argument(
        "--allow-skipped-reason",
        action="append",
        default=[],
        dest="allow_skipped_reasons",
    )
    return parser


def _report_skipped_check(report: Path, result: SliceResult) -> int:
    if result.matched == 0:
        print(f"junit-slice: red: 0 tests in {report}", file=sys.stderr)
        return 1
    if result.unexpected_skipped:
        for line in result.unexpected_skipped[:40]:
            print(f"junit-slice: SKIPPED {line}", file=sys.stderr)
        print(
            f"junit-slice: red: {len(result.unexpected_skipped)} unexpected skipped test(s)"
            f" across {result.matched} test(s)",
            file=sys.stderr,
        )
        return 1
    suffix = f" ({result.allowed_skipped} allowed)" if result.allowed_skipped else ""
    print(
        f"junit-slice: green: 0 unexpected skipped test(s) across {result.matched} test(s){suffix}"
    )
    return 0


def _report_slice(report: Path, matches: list[str], result: SliceResult) -> int:
    if result.matched == 0:
        joined = ", ".join(matches) if matches else "*"
        print(f"junit-slice: red: 0 tests matched ({joined}) in {report}", file=sys.stderr)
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


def main(argv: list[str] | None = None) -> int:
    parser = _build_parser()
    options = parser.parse_args(argv)
    if options.check_skipped and options.allow_skipped:
        parser.error("--check-skipped cannot be combined with --allow-skipped")
    if not options.report.is_file():
        print(f"junit-slice: red: missing report {options.report}", file=sys.stderr)
        return 1
    allow_prefixes = tuple(options.allow_skipped_prefixes)
    allow_reasons = tuple(options.allow_skipped_reasons)
    try:
        if options.check_skipped:
            result = check_skipped(
                options.report,
                allow_prefixes=allow_prefixes,
                allow_reasons=allow_reasons,
            )
        else:
            result = evaluate_report(
                options.report,
                tuple(options.matches),
                allow_skipped=options.allow_skipped,
                allow_skipped_prefixes=allow_prefixes,
                allow_skipped_reasons=allow_reasons,
            )
    except expat.ExpatError as err:
        print(f"junit-slice: red: invalid XML in {options.report}: {err}", file=sys.stderr)
        return 1
    if options.check_skipped:
        return _report_skipped_check(options.report, result)
    return _report_slice(options.report, options.matches, result)


if __name__ == "__main__":
    raise SystemExit(main())
