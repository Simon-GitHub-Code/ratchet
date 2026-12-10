#!/usr/bin/env python3
from __future__ import annotations

import argparse
import re
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING

import application_types
import architecture
import expect_outputs
import gatelib
import markdown_text
import owed

if TYPE_CHECKING:
    from collections.abc import Iterable

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "hooks"))
from ratchet_guards import dependencies

ADOPTION = "chore(method): adopt"
SAFEGUARD = "chore(method): safeguard"
LATER_ROW = re.compile(r"^\|\s*([^|]+?)\s*\|\s*`?later:", re.MULTILINE | re.IGNORECASE)
GATE_ROW = re.compile(r"^\|\s*([^|]+?)\s*\|\s*([^|]+?)\s*\|", re.MULTILINE)
CEILINGS_TABLE = "[ceilings.change]"
RECORDS = [
    "**/*.md",
    "**/*.markdown",
    "docs/features/**/verdict.json",
    str(owed.LEDGER),
    "quality/snapshots/**",
    ".mise/locks/**",
]
SECTION = "## Test paths"
LABEL = "Tests"
GENERATED_LABEL = "Generated"
BROAD_EXCLUDES = frozenset({"*", "**", "**/*", "."})
BULLET = re.compile(r"^- ([^:\n]+):[ \t]*(.*?)[ \t]*$")
TICKED = re.compile(r"`([^`\n]+)`")
NONE_PREFIX = "none:"
MIN_REASON = 10
KEYS = (
    "product_files",
    "product_lines",
    "test_lines",
    "product_files_hard",
    "product_lines_hard",
    "decision_points",
    "architecture_parts",
)
LEGACY = {"product_files": "files", "product_lines": "lines"}
HARD_PAIRS = (
    ("product_files", "product_files_hard"),
    ("product_lines", "product_lines_hard"),
)
NO_ROW = (
    "change-size: the binding has no filled `## Test paths` section, so every changed line counts"
    " as product; write the globs of this repository's test files there, or `none: <reason>`"
)
_STRIP = re.compile(
    r'"(?:\\.|[^"\\])*"'
    r"|'(?:\\.|[^'\\])*'"
    r"|`(?:\\.|[^`\\])*`"
    r"|/\*.*?\*/"
    r"|//.*$"
    r"|#.*$"
)
_DECISION = re.compile(
    r"\b(?:else\s+if|if|elif|for|while|match|case|catch|except)\b|&&|\|\||\?\?|\?"
)


@dataclass(frozen=True)
class Size:
    product_files: int = 0
    product_lines: int = 0
    test_files: int = 0
    test_lines: int = 0
    product_deleted: int = 0
    decision_points_added: int = 0
    decision_points_removed: int = 0
    parts_touched: int = 0

    @property
    def net_product_lines(self) -> int:
        return self.product_lines - self.product_deleted

    @property
    def decision_points_delta(self) -> int:
        return self.decision_points_added - self.decision_points_removed


@dataclass(frozen=True)
class Ceilings:
    product_files: int | None = None
    product_lines: int | None = None
    test_lines: int | None = None
    product_files_hard: int | None = None
    product_lines_hard: int | None = None
    decision_points: int | None = None
    architecture_parts: int | None = None

    def recorded(self) -> bool:
        found = (
            self.product_files,
            self.product_lines,
            self.test_lines,
            self.product_files_hard,
            self.product_lines_hard,
            self.decision_points,
            self.architecture_parts,
        )
        return any(value is not None for value in found)


def decision_points(line: str) -> int:
    return len(_DECISION.findall(_STRIP.sub(" ", line)))


def is_deployed(binding: str | None) -> bool:
    return bool(binding and "deployed" in application_types.life_events(binding))


def is_net_negative_refactor(size: Size) -> bool:
    return (
        size.product_files > 0 and size.net_product_lines <= 0 and size.decision_points_delta <= 0
    )


def not_counted(
    path: str,
    contract: dependencies.Contract | None = None,
    excluded: list[str] | None = None,
) -> bool:
    return (
        gatelib.matches(path, RECORDS)
        or (contract is not None and contract.is_lockfile(path))
        or gatelib.matches(path, excluded or [])
    )


def _section_lines(binding: str | None) -> list[str] | None:
    lines = (binding or "").split("\n")
    start = next(
        (i for i, line in enumerate(lines) if markdown_text.strip_comment(line) == SECTION),
        None,
    )
    if start is None:
        return None
    body: list[str] = []
    for line in lines[start + 1 :]:
        if line.startswith("## "):
            break
        body.append(line)
    return body


def _bullet(body: list[str], label: str) -> str | None:
    for line in body:
        if (match := BULLET.match(line)) and match.group(1).strip() == label:
            return match.group(2)
    return None


def _bad_glob(pattern: str) -> bool:
    return (
        not pattern
        or pattern.startswith("/")
        or ".." in pattern.split("/")
        or pattern in BROAD_EXCLUDES
    )


def test_paths(binding: str | None) -> tuple[list[str] | None, list[str]]:
    body = _section_lines(binding)
    if body is None:
        return None, [f"has no '{SECTION}' section"]
    value = _bullet(body, LABEL) or ""
    plain = value.strip("` ")
    if not value or value.startswith("<"):
        return None, [f"'- {LABEL}:' is still the template's: name globs, or `none: <reason>`"]
    if plain.lower().startswith(NONE_PREFIX):
        if len(plain[len(NONE_PREFIX) :].strip()) < MIN_REASON:
            return None, [f"'- {LABEL}: none:' needs the reason this stack has no tests"]
        return [], []
    found = [item.strip() for item in TICKED.findall(value) if item.strip()]
    if not found:
        return None, [f"'- {LABEL}:' names its globs in backticks, or says `none: <reason>`"]
    return found, []


def generated_paths(binding: str | None) -> tuple[list[str], list[str]]:
    body = _section_lines(binding)
    value = None if body is None else _bullet(body, GENERATED_LABEL)
    if value is None or value.startswith("<"):
        return [], []
    plain = value.strip("` ")
    if plain.lower().startswith(NONE_PREFIX):
        if len(plain[len(NONE_PREFIX) :].strip()) < MIN_REASON:
            return [], [f"'- {GENERATED_LABEL}: none:' needs the reason why none are generated"]
        return [], []
    found = [item.strip() for item in TICKED.findall(value) if item.strip()]
    if not found:
        return [], [
            f"'- {GENERATED_LABEL}:' names its globs in backticks, or says `none: <reason>`"
        ]
    if bad := [item for item in found if _bad_glob(item)]:
        return [], [
            f"'- {GENERATED_LABEL}:' refuses the pattern `{bad[0]}`: write a narrower relative glob"
        ]
    return found, []


def recorded_output_globs(binding: str | None) -> list[str]:
    if not binding:
        return []
    return [
        glob
        for rule in expect_outputs.parse(binding)
        if rule.pattern is None
        for glob in rule.paths
    ]


def test_globs(root: Path, base: str) -> list[str] | None:
    return test_paths(gatelib.show(root, base, str(gatelib.BINDING)))[0]


def touched_parts(binding: str | None, product_paths: Iterable[str]) -> list[str]:
    paths = tuple(product_paths)
    if not paths:
        return []
    return [
        name
        for name, globs in architecture.part_paths(binding)
        if any(gatelib.matches(path, list(globs)) for path in paths)
    ]


def _changes(
    root: Path, base: str, head: str | None = None
) -> list[tuple[str, str, str, str | None]]:
    args = ["diff", "--numstat", "--find-renames", "-z", base]
    if head is not None:
        args.append(head)
    out = gatelib.git(root, *args) or ""
    fields = iter(out.split("\0")[:-1])
    found = []
    for entry in fields:
        added, deleted, path = entry.split("\t", 2)
        old = None
        if not path:
            old, path = next(fields), next(fields)
        found.append((added, deleted, path, old))
    return found


def _diff_decision_points(
    root: Path,
    base: str,
    head: str | None,
    *,
    counted_product: set[str],
) -> tuple[int, int]:
    if not counted_product:
        return 0, 0
    args = [
        "-c",
        "core.quotepath=false",
        "diff",
        "-U0",
        "--find-renames",
        "--no-color",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        base,
    ]
    if head is not None:
        args.append(head)
    out = gatelib.git(root, *args) or ""
    added = removed = 0
    old_path: str | None = None
    new_path: str | None = None
    active = False
    for line in out.splitlines():
        if line.startswith("diff --git "):
            old_path, new_path, active = None, None, False
        elif line.startswith("@@ "):
            target = new_path if new_path is not None else old_path
            active = target in counted_product
        elif active and line.startswith("+"):
            added += decision_points(line[1:])
        elif active and line.startswith("-"):
            removed += decision_points(line[1:])
        elif not active and line.startswith("--- a/"):
            old_path = line.removeprefix("--- a/")
        elif not active and line.startswith("+++ b/"):
            new_path = line.removeprefix("+++ b/")
    return added, removed


def measure(root: Path, base: str, head: str | None = None) -> Size:
    binding = gatelib.show(root, base, str(gatelib.BINDING))
    tests = test_paths(binding)[0] or []
    excluded = [*generated_paths(binding)[0], *recorded_output_globs(binding)]
    product_files = product_lines = product_deleted = 0
    test_files = test_lines = 0
    dp_added = 0
    tracked_product: set[str] = set()
    all_product: set[str] = set()
    contract = dependencies.parse(binding)

    def skipped(path: str) -> bool:
        return not_counted(path, contract, excluded)

    for added, deleted, path, old in _changes(root, base, head):
        if skipped(path) and (old is None or skipped(old)):
            continue
        added_lines = int(added) if added != "-" else 0
        deleted_lines = int(deleted) if deleted != "-" else 0
        if gatelib.matches(path, tests):
            test_files += 1
            test_lines += added_lines
        else:
            product_files += 1
            product_lines += added_lines
            product_deleted += deleted_lines
            tracked_product.add(path)
            all_product.add(path)
    if head is None:
        untracked = (
            gatelib.git(root, "ls-files", "--others", "--exclude-standard", "-z", ":/") or ""
        )
        for path in (p for p in untracked.split("\0") if p and not skipped(p)):
            text = gatelib.read_text(root / path)
            lines = text.splitlines() if text is not None else []
            if gatelib.matches(path, tests):
                test_files += 1
                test_lines += len(lines)
            else:
                product_files += 1
                product_lines += len(lines)
                dp_added += sum(decision_points(line) for line in lines)
                all_product.add(path)
    diff_added, diff_removed = _diff_decision_points(
        root, base, head, counted_product=tracked_product
    )
    return Size(
        product_files=product_files,
        product_lines=product_lines,
        test_files=test_files,
        test_lines=test_lines,
        product_deleted=product_deleted,
        decision_points_added=dp_added + diff_added,
        decision_points_removed=diff_removed,
        parts_touched=len(touched_parts(binding, all_product)),
    )


def _limit(value: object) -> int | None:
    return value if isinstance(value, int) and not isinstance(value, bool) and value >= 0 else None


def _entry(table: dict[str, object], key: str) -> int | None:
    return _limit(table[key]) if key in table else _limit(table.get(LEGACY.get(key, "")))


def ceilings_from(data: dict[str, object]) -> Ceilings:
    table = gatelib.table(data, "ceilings", "change")
    return Ceilings(*(_entry(table, key) for key in KEYS))


def ceilings(root: Path) -> Ceilings:
    return ceilings_from(gatelib.thresholds(root))


def malformed(root: Path) -> list[str]:
    table = gatelib.table(gatelib.thresholds(root), "ceilings", "change")
    problems = [
        f"ceilings.change.{name}: {table[name]!r} is not a non-negative integer"
        for name in (*KEYS, *LEGACY.values())
        if name in table and _limit(table[name]) is None
    ]
    for soft_key, hard_key in HARD_PAIRS:
        soft = _entry(table, soft_key)
        hard = _entry(table, hard_key)
        if soft is not None and hard is not None and hard < soft:
            problems.append(
                f"ceilings.change.{hard_key}: {hard} is below ceilings.change.{soft_key} ({soft})"
            )
    problems.extend(generated_paths(gatelib.read_text(root / gatelib.BINDING))[1])
    return problems


def over_autonomous(size: Size, limits: Ceilings, *, deployed: bool = True) -> list[str]:
    if not deployed or is_net_negative_refactor(size):
        return []
    measured = (
        ("decision points", "added", size.decision_points_added, limits.decision_points),
        ("architecture parts", "touched", size.parts_touched, limits.architecture_parts),
        ("product files", "changed", size.product_files, limits.product_files),
        ("product lines", "added", size.product_lines, limits.product_lines),
    )
    return [
        f"{name}: {value} {unit}, over autonomous ceiling {ceiling}"
        for name, unit, value, ceiling in measured
        if ceiling is not None and value > ceiling
    ]


def is_adoption(root: Path, base: str, head: str | None = None) -> bool:
    found = gatelib.subjects(root, base, head or "HEAD")
    return bool(found) and all(s.startswith(ADOPTION) for s in found)


def bound_questions(text: str) -> set[str]:
    return {
        m.group(1).strip()
        for m in GATE_ROW.finditer(text)
        if (tool := m.group(2).strip(" `").lower()) and not tool.startswith(("later:", "none"))
    }


def is_safeguard(root: Path, base: str, head: str | None = None) -> bool:
    found = gatelib.subjects(root, base, head or "HEAD")
    if not found or not all(s.startswith(SAFEGUARD) for s in found):
        return False
    before = gatelib.show(root, base, str(gatelib.BINDING)) or ""
    now = (
        gatelib.read_text(root / gatelib.BINDING)
        if head is None
        else gatelib.show(root, head, str(gatelib.BINDING))
    ) or ""
    later_at_base = {m.group(1).strip() for m in LATER_ROW.finditer(before)}
    return bool(later_at_base & bound_questions(now))


def merged_on_default(root: Path) -> bool:
    head = gatelib.git(root, "rev-parse", "--abbrev-ref", "HEAD")
    default = gatelib.default_branches(root)[0].removeprefix("origin/")
    clean = not gatelib.git(root, "status", "--porcelain")
    merge = gatelib.git(root, "rev-parse", "--verify", "--quiet", "HEAD^2") is not None
    return head == default and clean and merge


def exemption(root: Path, base: str) -> str | None:
    if merged_on_default(root):
        return "HEAD merges a change the owner already judged; size reported only"
    if is_adoption(root, base):
        return "the adoption commit is exempt; carry the size in the PR's Criticism"
    if is_safeguard(root, base):
        return "the safeguard binding is exempt; carry the size in the PR's Criticism"
    return None


def with_ceilings(
    text: str,
    ceilings: tuple[int | None, int | None, int | None] = (None, None, None),
    *,
    hard: tuple[int | None, int | None] = (None, None),
    decision_points: int | None = None,
    architecture_parts: int | None = None,
) -> str:
    files, lines, tests = ceilings
    files_hard, lines_hard = hard
    pairs = (
        ("decision_points", decision_points),
        ("architecture_parts", architecture_parts),
        ("product_files", files),
        ("product_files_hard", files_hard),
        ("product_lines", lines),
        ("product_lines_hard", lines_hard),
        ("test_lines", tests),
    )
    rows = [CEILINGS_TABLE, *(f"{key} = {value}" for key, value in pairs if value is not None)]
    body = "\n".join(rows) + "\n"
    pattern = re.compile(r"^\[ceilings\.change\]\n(?:[^\[\n][^\n]*\n|\n)*", re.MULTILINE)
    if pattern.search(text):
        return pattern.sub(body + "\n", text).rstrip("\n") + "\n"
    return (text.rstrip("\n") + "\n\n" + body) if text.strip() else body


def record(
    root: Path,
    ceilings: tuple[int | None, int | None, int | None] = (None, None, None),
    *,
    hard: tuple[int | None, int | None] = (None, None),
    decision_points: int | None = None,
    architecture_parts: int | None = None,
) -> int:
    files, lines, tests = ceilings
    files_hard, lines_hard = hard
    path = root / gatelib.THRESHOLDS
    path.parent.mkdir(parents=True, exist_ok=True)
    current = path.read_text(encoding="utf-8") if path.is_file() else ""
    path.write_text(
        with_ceilings(
            current,
            ceilings,
            hard=hard,
            decision_points=decision_points,
            architecture_parts=architecture_parts,
        ),
        encoding="utf-8",
    )
    items: list[str] = []
    if decision_points is not None:
        items.append(f"{decision_points} decision points")
    if architecture_parts is not None:
        items.append(f"{architecture_parts} architecture parts")
    if files is not None:
        items.append(
            f"{files} product files" + (f" (hard {files_hard})" if files_hard is not None else "")
        )
    if lines is not None:
        items.append(
            f"{lines} product lines" + (f" (hard {lines_hard})" if lines_hard is not None else "")
        )
    if tests is not None:
        items.append(f"{tests} test lines")
    print(f"change-size: ceilings recorded, {', '.join(items)}")
    return 0


def _describe_metric(value: int, label: str, ceiling: int | None) -> str:
    cap = "no ceiling" if ceiling is None else f"ceiling {ceiling}"
    return f"{value} {label} ({cap})"


def describe(size: Size, limits: Ceilings) -> str:
    files_cap = "" if limits.product_files is None else f" (ceiling {limits.product_files})"
    lines_cap = "" if limits.product_lines is None else f", ceiling {limits.product_lines}"
    parts = [
        _describe_metric(
            size.decision_points_added,
            f"decision points added (delta {size.decision_points_delta:+d})",
            limits.decision_points,
        ),
        _describe_metric(
            size.parts_touched,
            "architecture parts touched",
            limits.architecture_parts,
        ),
        f"{size.product_files} product files{files_cap}",
        f"{size.product_lines} product lines added ({size.net_product_lines:+d} net{lines_cap})",
        f"{size.test_lines} test lines added",
    ]
    return "change-size: " + ", ".join(parts)


def _set_ceilings(parser: argparse.ArgumentParser, root: Path, options: argparse.Namespace) -> int:
    given = (options.product_files, options.product_lines, options.test_lines)
    hard = (options.product_files_hard, options.product_lines_hard)
    primary = (options.decision_points, options.architecture_parts)
    if all(value is None for value in (*primary, *given)):
        parser.error(
            "--set needs at least one ceiling (e.g. --decision-points N --architecture-parts N)"
        )
    if (hard[0] is not None and (given[0] is None or hard[0] < given[0])) or (
        hard[1] is not None and (given[1] is None or hard[1] < given[1])
    ):
        parser.error("hard ceilings cannot be below autonomous ceilings")
    return record(
        root,
        given,
        hard=hard,
        decision_points=options.decision_points,
        architecture_parts=options.architecture_parts,
    )


def _judge(root: Path, base: str, *, size: Size, limits: Ceilings, deployed: bool) -> int:
    if reason := exemption(root, base):
        print(f"change-size: {reason}")
        return 0
    if not deployed:
        print("change-size: pre-deployed (no life:deployed in binding); size reported only")
        return 0
    if is_net_negative_refactor(size):
        print(
            f"change-size: net-negative refactor (net {size.net_product_lines:+d} product lines,"
            f" {size.decision_points_delta:+d} decision points); exempt"
        )
        return 0
    for warning in over_autonomous(size, limits, deployed=True):
        print(
            f"change-size: warning: {warning}; passes green, escalates to merge: owner (ADR 0124)"
        )
    return gatelib.report("change-size", [], base)


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", default=".")
    parser.add_argument("--base")
    parser.add_argument("--set", action="store_true")
    parser.add_argument("--decision-points", type=int)
    parser.add_argument("--architecture-parts", type=int)
    parser.add_argument("--product-files", type=int)
    parser.add_argument("--product-files-hard", type=int)
    parser.add_argument("--product-lines", type=int)
    parser.add_argument("--product-lines-hard", type=int)
    parser.add_argument("--test-lines", type=int)
    parser.add_argument("--enforce-pre-deployed", action="store_true")
    options = parser.parse_args(argv[1:])
    root = Path(options.root).resolve()
    if options.set:
        return _set_ceilings(parser, root, options)
    if problems := malformed(root):
        return gatelib.report("change-size", problems)
    base = gatelib.base_commit(root, options.base)
    if base is None:
        print("change-size: no base commit yet")
        return 0
    binding = gatelib.show(root, base, str(gatelib.BINDING))
    size = measure(root, base)
    limits = ceilings(root)
    print(describe(size, limits))
    if test_paths(binding)[0] is None:
        print(NO_ROW)
    if not limits.recorded():
        print(
            "change-size: no ceiling recorded; `--set --decision-points N"
            " --architecture-parts N` records them"
        )
        return 0
    deployed = options.enforce_pre_deployed or is_deployed(binding)
    return _judge(root, base, size=size, limits=limits, deployed=deployed)


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
