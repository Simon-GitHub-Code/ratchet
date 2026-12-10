#!/usr/bin/env python3
from __future__ import annotations

import argparse
import ast
import re
import subprocess
import sys
import xml.etree.ElementTree as ET
from dataclasses import dataclass, field
from pathlib import Path

import gatelib
import suppressions

FULL = 100.0
CONDITION = re.compile(r"\((\d+)/(\d+)\)")
QUESTION = "coverage, absolute and ratcheted"
EXCLUDED_FROM_SCAN = (".xml", ".toml", ".md", ".json", ".lock", ".d.ts")
RUST_EXECUTABLE = re.compile(r"\bfn\s+[A-Za-z_]|#\[derive\(")
C_TOKEN = re.compile(
    r'"(?:\\.|[^"\\])*"|\'(?:\\.|[^\'\\])*\'|`(?:\\.|[^`\\])*`|/\*.*?\*/|//[^\n]*',
    re.DOTALL,
)
GO_PACKAGE = re.compile(r"^\s*package\s+[A-Za-z_]\w*\s*;?\s*$")
TS_JS_SUFFIXES = (".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs")
TS_CONT_END = ("=", "|", "&", "?", ":", ",", "=>", "<")
TS_CONT_START = ("|", "&", "?", ":", "=>", "extends")
TS_TYPE_DECL = re.compile(
    r"^(?:(?:export\s+(?:default\s+)?)?(?:interface|type|declare)\b|import\s+type\b)"
)


@dataclass
class Group:
    key: str
    paths: list[str]
    absolute: bool
    line: float | None
    branch: float | None


@dataclass
class Tally:
    lines: int = 0
    lines_hit: int = 0
    branches: int = 0
    branches_hit: int = 0
    files: list[str] = field(default_factory=list)
    _line_hits: dict[str, bool] = field(default_factory=dict, repr=False, compare=False)
    _branch_hits: dict[str, dict[str, bool]] = field(
        default_factory=dict, repr=False, compare=False
    )
    _branch_counts: dict[str, tuple[int, int]] = field(
        default_factory=dict, repr=False, compare=False
    )

    @property
    def measured(self) -> bool:
        return bool(self.files) or self.lines > 0 or self.branches > 0

    def rate(self, kind: str) -> float:
        total, hit = (
            (self.lines, self.lines_hit) if kind == "line" else (self.branches, self.branches_hit)
        )
        return FULL if total == 0 else round(hit / total * 100, 1)

    def record_line(self, number: str, *, hit: bool) -> None:
        self._line_hits[number] = self._line_hits.get(number, False) or hit

    def record_branch(self, line: str, branch_id: str, *, hit: bool) -> None:
        by_line = self._branch_hits.setdefault(line, {})
        by_line[branch_id] = by_line.get(branch_id, False) or hit

    def record_branch_counts(self, line: str, hit: int, total: int) -> None:
        prev_hit, prev_total = self._branch_counts.get(line, (0, 0))
        self._branch_counts[line] = (max(prev_hit, hit), max(prev_total, total))

    def sync(self) -> None:
        self.lines = len(self._line_hits)
        self.lines_hit = sum(self._line_hits.values())
        branches = 0
        branches_hit = 0
        for line in set(self._branch_hits) | set(self._branch_counts):
            named = self._branch_hits.get(line)
            n_hit, n_total = (sum(named.values()), len(named)) if named is not None else (0, 0)
            c_hit, c_total = self._branch_counts.get(line, (0, 0))
            branches_hit += max(n_hit, c_hit)
            branches += max(n_total, c_total)
        self.branches = branches
        self.branches_hit = branches_hit


def groups(thresholds: dict[str, object]) -> list[Group]:
    found = []
    for language, tables in thresholds.items():
        if language == "ceilings" or not isinstance(tables, dict):
            continue
        for name, table in gatelib.table(tables, "coverage").items():
            if not isinstance(table, dict):
                continue
            paths = table.get("paths")
            found.append(
                Group(
                    key=f"{language}.coverage.{name}",
                    paths=[p for p in paths if isinstance(p, str)]
                    if isinstance(paths, list)
                    else [],
                    absolute=table.get("absolute") is True,
                    line=_number(table.get("line")),
                    branch=_number(table.get("branch")),
                )
            )
    return found


class UnreadableError(ValueError): ...


def _number(value: object) -> float | None:
    return float(value) if isinstance(value, (int, float)) and not isinstance(value, bool) else None


def measured(report: Path, root: Path, tallies: dict[str, Tally] | None = None) -> dict[str, Tally]:
    tallies = {} if tallies is None else tallies
    if report.read_bytes().lstrip().startswith(b"<"):
        cobertura(report, root, tallies)
    elif not lcov(report.read_text(encoding="utf-8", errors="replace"), root, tallies):
        message = f"{report}: neither a Cobertura report nor an LCOV tracefile naming a source file"
        raise UnreadableError(message)
    return tallies


def cobertura(report: Path, root: Path, tallies: dict[str, Tally]) -> None:
    tree = ET.parse(report)  # noqa: S314 # -- see the import
    sources = [s.text.strip() for s in tree.iter("source") if s.text and s.text.strip()]
    seen: set[str] = set()
    for cls in tree.iter("class"):
        path = relative(cls.get("filename", ""), sources, root)
        tally = tallies.setdefault(path, Tally())
        tally.files = [path]
        seen.add(path)
        for index, line in enumerate(cls.findall("lines/line")):
            number = line.get("number") or f"#{index}"
            tally.record_line(number, hit=int(line.get("hits", "0")) > 0)
            if match := CONDITION.search(line.get("condition-coverage", "")):
                tally.record_branch_counts(number, int(match.group(1)), int(match.group(2)))
    for path in seen:
        tallies[path].sync()


def lcov(text: str, root: Path, tallies: dict[str, Tally]) -> int:
    seen: set[str] = set()
    current: Tally | None = None
    for record in text.splitlines():
        kind, _, value = record.strip().partition(":")
        if kind == "SF":
            path = relative(value, [], root)
            current = tallies.setdefault(path, Tally())
            current.files = [path]
            seen.add(path)
        elif current is None:
            continue
        elif kind == "DA":
            line, hits = value.split(",")[:2]
            current.record_line(line, hit=int(hits) > 0)
        elif kind == "BRDA":
            where, _, taken = value.rpartition(",")
            current.record_branch(where.partition(",")[0], where, hit=taken not in {"-", "0"})
    for path in seen:
        tallies[path].sync()
    return len(seen)


def relative(filename: str, sources: list[str], root: Path) -> str:
    fallback = None
    for source in [*sources, ""]:
        candidate = Path(source) / filename if source else Path(filename)
        if candidate.is_absolute():
            try:
                path = candidate.resolve().relative_to(root.resolve()).as_posix()
            except ValueError:
                continue
            if (root / path).is_file():
                return path
            fallback = fallback or path
        elif (root / candidate).is_file():
            return candidate.as_posix()
    return fallback or filename


def tally_groups(found: list[Group], files: dict[str, Tally]) -> tuple[dict[str, Tally], list[str]]:
    totals = {group.key: Tally() for group in found}
    orphans = []
    for path, tally in sorted(files.items()):
        group = next((g for g in found if gatelib.matches(path, g.paths)), None)
        if group is None:
            orphans.append(path)
            continue
        total = totals[group.key]
        total.lines += tally.lines
        total.lines_hit += tally.lines_hit
        total.branches += tally.branches
        total.branches_hit += tally.branches_hit
        total.files.append(path)
    return totals, orphans


def exclusion_patterns(root: Path) -> list[str] | None:
    base = gatelib.base_commit(root)
    for text in (
        gatelib.show(root, base, str(gatelib.BINDING)) if base else None,
        gatelib.read_text(root / gatelib.BINDING),
    ):
        spec = suppressions.parse(text)
        if spec is not None and QUESTION in spec.silenced:
            names = spec.silenced[QUESTION]
            return [kind.pattern for kind in spec.kinds if kind.name in names]
    return None


def exclusions(root: Path, files: list[str], patterns: list[str]) -> list[str]:
    scanned = [path for path in files if not path.endswith(EXCLUDED_FROM_SCAN)]
    if not scanned or not patterns:
        return []
    wanted = [arg for pattern in patterns for arg in ("-e", pattern)]
    found = subprocess.run(
        ["git", "grep", "--no-index", "-I", "-n", "-E", *wanted, "--", *scanned],
        capture_output=True,
        text=True,
        check=False,
        cwd=root,
    )
    hits = [line.split(":", 2)[:2] for line in found.stdout.splitlines()]
    return [f"{path}:{number}: a coverage exclusion on an absolute path" for path, number in hits]


def judge(group: Group, tally: Tally, root: Path, *, patterns: list[str] | None) -> list[str]:
    if not tally.measured:
        return []
    problems = []
    for kind, recorded in (("line", group.line), ("branch", group.branch)):
        rate = tally.rate(kind)
        if group.absolute:
            if rate < FULL:
                problems.append(
                    f"{group.key}: {kind} coverage {rate}% on an absolute path, needs 100%"
                )
        elif recorded is None:
            problems.append(f"{group.key}: no {kind} threshold recorded; `--write` records {rate}%")
        elif rate < recorded:
            problems.append(f"{group.key}: {kind} coverage {rate}% below the ratchet {recorded}%")
    if group.absolute and patterns is not None:
        problems += exclusions(root, tally.files, patterns)
    return problems


def raised(text: str, group: Group, tally: Tally) -> str:
    block = re.compile(rf"(?m)^{re.escape(f'[{group.key}]')}\n(?P<body>(?:(?!\[)[^\n]*\n)*)")
    if not tally.measured:
        return text
    for kind, recorded in (("line", group.line), ("branch", group.branch)):
        rate = tally.rate(kind)
        found = block.search(text)
        if found is None or group.absolute or (recorded is not None and rate <= recorded):
            continue
        body = found.group("body")
        key_line = re.compile(rf"(?m)^{kind} = [^\n]*$")
        if key_line.search(body):
            body = key_line.sub(f"{kind} = {rate}", body, count=1)
        else:
            core = body.rstrip("\n")
            body = core + ("\n" if core else "") + f"{kind} = {rate}\n" + body[len(core) + 1 :]
        text = text[: found.start("body")] + body + text[found.end("body") :]
    return text


def write(root: Path, found: list[Group], totals: dict[str, Tally]) -> None:
    path = root / gatelib.THRESHOLDS
    text = path.read_text(encoding="utf-8")
    for group in found:
        text = raised(text, group, totals[group.key])
    path.write_text(text, encoding="utf-8")


@dataclass(frozen=True)
class Scope:
    only: list[str] | None = None
    ignore: list[str] | None = None


def _is_type_checking(test: ast.expr) -> bool:
    return (isinstance(test, ast.Name) and test.id == "TYPE_CHECKING") or (
        isinstance(test, ast.Attribute) and test.attr == "TYPE_CHECKING"
    )


def _py_body_executable(body: list[ast.stmt]) -> bool:
    for stmt in body:
        if isinstance(stmt, (ast.Import, ast.ImportFrom, ast.Pass)):
            continue
        if (
            isinstance(stmt, ast.Expr)
            and isinstance(stmt.value, ast.Constant)
            and isinstance(stmt.value.value, str)
        ):
            continue
        if isinstance(stmt, ast.If) and _is_type_checking(stmt.test):
            if _py_body_executable(stmt.orelse):
                return True
            continue
        return True
    return False


def _py_has_executable(text: str) -> bool:
    try:
        tree = ast.parse(text)
    except SyntaxError:
        return True
    return _py_body_executable(tree.body)


def _strip_c_comments(text: str, *, erase_strings: bool = False) -> str:
    return C_TOKEN.sub(
        lambda m: " " if m.group(0).startswith("/") else ('""' if erase_strings else m.group(0)),
        text,
    )


def _go_has_executable(text: str) -> bool:
    stripped = _strip_c_comments(text)
    return any(line.strip() and not GO_PACKAGE.match(line) for line in stripped.splitlines())


def _collapse_brackets(text: str) -> str:
    out: list[str] = []
    depth = 0
    for ch in text:
        if ch in "{([":
            if depth == 0:
                out.append(ch)
            depth += 1
        elif ch in "})]":
            depth = max(0, depth - 1)
            if depth == 0:
                out.append(ch)
        elif depth == 0:
            out.append(ch)
    return "".join(out)


def _ts_statements(text: str) -> list[str]:
    flat = _collapse_brackets(_strip_c_comments(text, erase_strings=True))
    statements: list[str] = []
    for raw_line in flat.splitlines():
        for part in raw_line.split(";"):
            piece = part.strip()
            if not piece:
                continue
            if statements and (
                statements[-1].endswith(TS_CONT_END) or piece.startswith(TS_CONT_START)
            ):
                statements[-1] = f"{statements[-1]} {piece}"
            else:
                statements.append(piece)
    return statements


def _ts_has_executable(text: str) -> bool:
    return any(not TS_TYPE_DECL.match(stmt) for stmt in _ts_statements(text))


def _has_executable_code(path: str, text: str) -> bool:
    if path.endswith(".rs"):
        return bool(RUST_EXECUTABLE.search(text))
    if path.endswith(".py"):
        return _py_has_executable(text)
    if path.endswith(".go"):
        return _go_has_executable(text)
    if path.endswith(TS_JS_SUFFIXES):
        return _ts_has_executable(text)
    return True


def unrecorded(
    root: Path,
    found: list[Group],
    files: dict[str, Tally],
    *,
    scope: Scope | None = None,
) -> list[str]:
    only = scope.only if scope else None
    ignore = scope.ignore if scope else None
    candidates = [
        path
        for path in gatelib.seen(root)
        if not path.endswith(EXCLUDED_FROM_SCAN)
        and (only is None or gatelib.matches(path, only))
        and not (ignore and gatelib.matches(path, ignore))
        and (text := gatelib.read_text(root / path)) is not None
        and text.strip()
        and _has_executable_code(path, text)
    ]
    faults = []
    for group in found:
        if not group.absolute:
            continue
        matched = [path for path in candidates if gatelib.matches(path, group.paths)]
        if only is None and not matched and not any(gatelib.matches(p, group.paths) for p in files):
            faults.append(f"{group.key} matches no tracked file on disk (stale absolute path)")
            continue
        for path in matched:
            tally = files.get(path)
            if tally is None or tally.lines == 0:
                faults.append(
                    f"{path} in {group.key} has no recorded executable lines in the coverage report"
                )
    return faults


def _load_files(
    root: Path, reports: list[Path], only: list[str] | None
) -> tuple[dict[str, Tally], list[str]]:
    files: dict[str, Tally] = {}
    try:
        for report in reports:
            measured(report, root, files)
    except UnreadableError as unreadable:
        return {}, [str(unreadable)]
    if only:
        files = {path: tally for path, tally in files.items() if gatelib.matches(path, only)}
        if not files:
            return {}, [f"--only matched no measured file ({', '.join(only)})"]
    return files, []


def problems(
    root: Path,
    reports: list[Path],
    *,
    write_back: bool = False,
    check_unrecorded: bool = False,
    scope: Scope | None = None,
) -> list[str]:
    only = scope.only if scope else None
    if only and write_back:
        return ["--only cannot be used with --write"]
    missing = [
        f"{r}: missing; run the suite with a Cobertura or LCOV report first"
        for r in reports
        if not r.is_file()
    ]
    if missing:
        return missing
    found = groups(gatelib.thresholds(root))
    if not found:
        return [f"{gatelib.THRESHOLDS}: no [<language>.coverage.<group>] table with paths"]
    files, load_errors = _load_files(root, reports, only)
    if load_errors:
        return load_errors
    totals, orphans = tally_groups(found, files)
    if write_back:
        write(root, found, totals)
        found = groups(gatelib.thresholds(root))
    faults = [f"{path}: measured but in no coverage group" for path in orphans]
    patterns = exclusion_patterns(root)
    if patterns is None and any(group.absolute for group in found):
        print(
            "coverage: no exclusion is searched for on absolute paths: the binding's Suppressions"
            f" section says no kinds silence '{QUESTION}' (ADR 0050)"
        )
    for group in found:
        tally = totals[group.key]
        if tally.measured:
            print(f"{group.key}: {tally.rate('line')}% lines, {tally.rate('branch')}% branches")
        else:
            print(f"{group.key}: not measured; no file in the report falls in it")
        faults += judge(group, tally, root, patterns=patterns)
    if check_unrecorded:
        faults += unrecorded(root, found, files, scope=scope)
    return faults


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", default=".")
    parser.add_argument("--report", action="append", default=None, help="repeatable")
    parser.add_argument("--write", action="store_true")
    parser.add_argument("--check-unrecorded", action="store_true")
    parser.add_argument(
        "--only",
        action="append",
        default=None,
        help="repeatable glob restricting measured files (for narrowed bites)",
    )
    parser.add_argument(
        "--ignore",
        action="append",
        default=None,
        help="repeatable glob excluded from --check-unrecorded (e.g. test files)",
    )
    options = parser.parse_args(argv[1:])
    root = Path(options.root).resolve()
    reports = [Path(r) for r in options.report or ["coverage.xml"]]
    reports = [r if r.is_absolute() else root / r for r in reports]
    return gatelib.report(
        "coverage",
        problems(
            root,
            reports,
            write_back=options.write,
            check_unrecorded=options.check_unrecorded,
            scope=Scope(only=options.only, ignore=options.ignore),
        ),
    )


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
