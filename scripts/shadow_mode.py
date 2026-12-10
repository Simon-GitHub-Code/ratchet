#!/usr/bin/env python3
from __future__ import annotations

import argparse
import json
import math
import re
import subprocess
import sys
import time
import tomllib
from collections import Counter
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING

import gatelib
import instant_floor
import ratchet_bin
import stack_packs

if TYPE_CHECKING:
    from collections.abc import Callable, Mapping, Sequence

SHADOW_BASELINE_REL = Path(".ratchet/shadow-baseline.toml")
SHADOW_LOG_REL = Path(".ratchet/shadow-log.jsonl")
SHADOW_ENFORCE_PR_REL = Path(".ratchet/enforce-pr.md")
THRESHOLDS_REL = Path("quality/thresholds.toml")
EVENTS_TSV_REL = Path(".ratchet/events.tsv")
SHADOW_MODE_OPT_IN = "shadow_mode"
DEFAULT_ENFORCE_BRANCH = "ratchet/enforce"
CYCLOMATIC_HEADROOM = 2
MIN_CYCLOMATIC_BASELINE = 10
TOP_GUARD_RULES_LIMIT = 10

IGNORED_DIRS = frozenset(
    {
        ".git",
        "target",
        ".venv",
        "venv",
        "node_modules",
        "__pycache__",
        ".ratchet",
        "guards",
        "quality",
        "dist",
        "build",
    }
)
SOURCE_EXTENSIONS = frozenset(
    {
        ".py",
        ".rs",
        ".ts",
        ".tsx",
        ".js",
        ".jsx",
        ".mjs",
        ".cjs",
        ".go",
        ".java",
        ".kt",
        ".rb",
        ".c",
        ".cc",
        ".cpp",
        ".h",
        ".hpp",
        ".cs",
        ".php",
        ".swift",
        ".zig",
        ".ex",
    }
)
SUPPRESSION_MARKERS = (
    "noqa",
    "type: ignore",
    "#[allow(",
    "lint-disable",
    "@ts-ignore",
    "@ts-expect-error",
    "nolint",
    "pragma: no cover",
    "suppresswarnings",
)
BRANCH_KEYWORDS = frozenset(
    {
        "if",
        "elif",
        "for",
        "while",
        "match",
        "switch",
        "case",
        "catch",
        "except",
        "when",
        "and",
        "or",
    }
)
TEST_PREFIXES = (
    "def test_",
    "async def test_",
    "#[test]",
    "#[tokio::test]",
    "func Test",
    "it(",
    "test(",
    "@Test",
)
FN_PREFIXES = (
    "fn ",
    "pub fn ",
    "async fn ",
    "def ",
    "async def ",
    "func ",
    "function ",
)
TOKEN_SPLIT = re.compile(r"[^A-Za-z0-9_]+")
XML_ATTR_RE = re.compile(r'([a-zA-Z0-9_-]+)="([^"]+)"')
MAX_PCT = 100.0
MIN_EVENT_COLS = 3


class ShadowError(ValueError):
    pass


@dataclass(frozen=True)
class ShadowBaseline:
    mode: str
    coverage_pct: float
    coverage_source: str
    max_cyclomatic: int
    suppressions: int
    legacy_prose_comments: int
    test_count: int
    source_files: int

    def to_toml(self) -> str:
        return (
            f"mode = {json.dumps(self.mode)}\n"
            f"coverage_pct = {float(self.coverage_pct)}\n"
            f"coverage_source = {json.dumps(self.coverage_source)}\n"
            f"max_cyclomatic = {self.max_cyclomatic}\n"
            f"suppressions = {self.suppressions}\n"
            f"legacy_prose_comments = {self.legacy_prose_comments}\n"
            f"test_count = {self.test_count}\n"
            f"source_files = {self.source_files}\n"
        )

    def to_dict(self) -> dict[str, object]:
        return {
            "mode": self.mode,
            "coverage_pct": round(self.coverage_pct, 1),
            "coverage_source": self.coverage_source,
            "max_cyclomatic": self.max_cyclomatic,
            "suppressions": self.suppressions,
            "legacy_prose_comments": self.legacy_prose_comments,
            "test_count": self.test_count,
            "source_files": self.source_files,
        }


@dataclass(frozen=True)
class ShadowAdoptOptions:
    pack_id: str | None = None
    apply: bool = False
    force: bool = False
    coverage: float | None = None
    max_cyclomatic: int | None = None
    test_count: int | None = None


@dataclass(frozen=True)
class ShadowAdoptResult:
    selected_pack: str | None
    fallback: str | None
    applied: bool
    gates: tuple[str, ...]
    baseline: ShadowBaseline
    toml: str
    baseline_toml: str
    thresholds_toml: str
    written_paths: tuple[Path, ...]

    def to_dict(self) -> dict[str, object]:
        return {
            "mode": "shadow",
            "selected_pack": self.selected_pack,
            "fallback": self.fallback,
            "applied": self.applied,
            "gates": list(self.gates),
            "baseline": self.baseline.to_dict(),
            "written_paths": [str(p) for p in self.written_paths],
            "toml": self.toml,
        }

    def format_text(self) -> str:
        source = self.selected_pack or self.fallback or "stack-neutral"
        action = "adopted shadow mode" if self.applied else "dry-run shadow mode"
        lines = [
            (
                f"{action} (pack={source}, coverage={float(self.baseline.coverage_pct)}%, "
                f"max_cyclomatic={self.baseline.max_cyclomatic}, "
                f"suppressions={self.baseline.suppressions}, "
                f"legacy_prose_comments={self.baseline.legacy_prose_comments}, "
                f"tests={self.baseline.test_count})"
            ),
            *(f"wrote {path}" for path in self.written_paths),
        ]
        return "\n".join(lines) + "\n"


@dataclass(frozen=True)
class ShadowViolation:
    category: str
    detail: str


@dataclass(frozen=True)
class ShadowEvalRecord:
    commit: str
    branch: str
    passed: bool
    violations: tuple[ShadowViolation, ...]
    guard_hits: tuple[str, ...]
    tier0_ms: int
    tier1_ms: int
    flaky_checks: tuple[str, ...]

    def to_json(self) -> str:
        payload = {
            "commit": self.commit,
            "branch": self.branch,
            "passed": self.passed,
            "violations": [{"category": v.category, "detail": v.detail} for v in self.violations],
            "guard_hits": list(self.guard_hits),
            "tier0_ms": self.tier0_ms,
            "tier1_ms": self.tier1_ms,
            "flaky_checks": list(self.flaky_checks),
        }
        return json.dumps(payload, separators=(",", ":"))


@dataclass(frozen=True)
class TierHeadroom:
    tier: str
    ceiling_ms: int
    max_elapsed_ms: int
    avg_elapsed_ms: int
    headroom_pct: float


@dataclass(frozen=True)
class ShadowReportResult:
    mode: str
    evaluated_count: int
    would_auto_merge_count: int
    would_auto_merge_pct: float
    would_catch_count: int
    would_catch_breakdown: dict[str, int]
    guard_hits_count: int
    top_guard_rules: tuple[tuple[str, int], ...]
    ceiling_headroom: tuple[TierHeadroom, ...]
    baseline: ShadowBaseline

    def to_dict(self) -> dict[str, object]:
        return {
            "mode": self.mode,
            "evaluated_count": self.evaluated_count,
            "would_auto_merge": {
                "count": self.would_auto_merge_count,
                "percentage": round(self.would_auto_merge_pct, 1),
            },
            "would_catch": {
                "count": self.would_catch_count,
                "breakdown": dict(self.would_catch_breakdown),
            },
            "guard_hits": {
                "count": self.guard_hits_count,
                "top_rules": [
                    {"rule_id": rule, "count": cnt} for rule, cnt in self.top_guard_rules
                ],
            },
            "ceiling_headroom": [
                {
                    "tier": t.tier,
                    "ceiling_ms": t.ceiling_ms,
                    "max_elapsed_ms": t.max_elapsed_ms,
                    "avg_elapsed_ms": t.avg_elapsed_ms,
                    "headroom_pct": round(t.headroom_pct, 1),
                }
                for t in self.ceiling_headroom
            ],
            "baseline": self.baseline.to_dict(),
        }

    def format_text(self) -> str:
        lines = [
            f"ratchet shadow-report (mode={self.mode}, evaluated={self.evaluated_count})",
            (
                f"  would_auto_merge: {self.would_auto_merge_count}/{self.evaluated_count} "
                f"({float(self.would_auto_merge_pct)}%)"
            ),
            f"  would_catch: {self.would_catch_count}",
            *(f"    - {cat}: {cnt}" for cat, cnt in sorted(self.would_catch_breakdown.items())),
            f"  guard_hits: {self.guard_hits_count}",
            *(f"    - {rule}: {cnt}" for rule, cnt in self.top_guard_rules),
            "  ceiling_headroom:",
            *(
                f"    - {t.tier}: max {t.max_elapsed_ms}ms / ceiling {t.ceiling_ms}ms "
                f"({float(t.headroom_pct)}% headroom)"
                for t in self.ceiling_headroom
            ),
            (
                f"  baseline: coverage={float(self.baseline.coverage_pct)}% "
                f"({self.baseline.coverage_source}), "
                f"max_cyclomatic={self.baseline.max_cyclomatic}, "
                f"suppressions={self.baseline.suppressions}, "
                f"legacy_prose_comments={self.baseline.legacy_prose_comments}, "
                f"tests={self.baseline.test_count}"
            ),
        ]
        return "\n".join(lines) + "\n"


@dataclass(frozen=True)
class EnforceResult:
    applied: bool
    branch: str
    branch_created: bool
    pr_opened: bool
    pr_title: str
    pr_body: str
    pr_body_path: Path | None
    updated_toml: str
    baseline: ShadowBaseline
    evidence: ShadowReportResult
    written_paths: tuple[Path, ...]

    def to_dict(self) -> dict[str, object]:
        return {
            "applied": self.applied,
            "branch": self.branch,
            "branch_created": self.branch_created,
            "pr_opened": self.pr_opened,
            "pr_title": self.pr_title,
            "pr_body": self.pr_body,
            "pr_body_path": None if self.pr_body_path is None else str(self.pr_body_path),
            "baseline": self.baseline.to_dict(),
            "evidence": self.evidence.to_dict(),
            "written_paths": [str(p) for p in self.written_paths],
        }

    def format_text(self) -> str:
        mode = "enforced" if self.applied else "dry-run"
        lines = [
            (
                f"ratchet enforce: {mode} (branch={self.branch}, "
                f"baseline_coverage={float(self.baseline.coverage_pct)}%)"
            ),
            f"pr_title: {self.pr_title}",
            *(f"wrote {path}" for path in self.written_paths),
        ]
        if not self.applied:
            lines.extend(["", self.pr_body.rstrip("\n")])
        return "\n".join(lines) + "\n"


@dataclass(frozen=True)
class _RepoScan:
    source_files: int
    observed_max_cyclomatic: int
    suppressions: int
    legacy_prose_comments: int
    test_count: int
    coverage_pct: float
    coverage_source: str


def _round1(value: float) -> float:
    return round(value, 1)


def _clamp_pct(value: float) -> float:
    return _round1(max(0.0, min(MAX_PCT, value)))


def _toml_key(key: str) -> str:
    if key and all(ch.isalnum() or ch in {"_", "-"} for ch in key):
        return key
    return json.dumps(key)


def _toml_str_list(items: Sequence[str]) -> str:
    return "[" + ", ".join(json.dumps(item) for item in items) + "]"


def _str_list(mapping: Mapping[str, object], key: str) -> list[str]:
    raw = mapping.get(key)
    return [str(item) for item in raw] if isinstance(raw, list) else []


def _write_text(path: Path, content: str) -> Path:
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")
    except OSError as exc:
        msg = f"cannot write {path}: {exc}"
        raise ShadowError(msg) from exc
    return path


def _is_test_path(rel: str) -> bool:
    lower = rel.lower()
    name = Path(lower).name
    return (
        lower.startswith(("tests/", "test/"))
        or "/tests/" in lower
        or "/test/" in lower
        or "_test." in lower
        or ".test." in lower
        or ".spec." in lower
        or name.startswith("test_")
    )


def _collect_source_files(repo_dir: Path) -> list[str]:
    found: list[str] = []

    def walk(current: Path, prefix: str) -> None:
        for entry in sorted(current.iterdir(), key=lambda p: p.name):
            if entry.is_dir():
                if entry.name in IGNORED_DIRS:
                    continue
                next_prefix = entry.name if not prefix else f"{prefix}/{entry.name}"
                walk(entry, next_prefix)
            elif entry.suffix.lower() in SOURCE_EXTENSIONS:
                rel = entry.name if not prefix else f"{prefix}/{entry.name}"
                found.append(rel)

    walk(repo_dir, "")
    return sorted(found)


def _parse_float(raw: str) -> float | None:
    try:
        val = float(raw)
    except ValueError:
        return None
    return val if math.isfinite(val) else None


def parse_coverage_xml(text: str) -> float | None:
    attrs = dict(XML_ATTR_RE.findall(text))
    if "line-rate" in attrs:
        rate = _parse_float(attrs["line-rate"])
        if rate is not None:
            return _clamp_pct(rate * MAX_PCT if rate <= 1.0 else rate)
    valid = _parse_float(attrs.get("lines-valid", ""))
    covered = _parse_float(attrs.get("lines-covered", ""))
    if valid is not None and covered is not None and valid > 0.0:
        return _clamp_pct((covered / valid) * MAX_PCT)
    return None


def parse_lcov_info(text: str) -> float | None:
    found = 0
    hit = 0
    for raw_line in text.splitlines():
        line = raw_line.strip()
        if line.startswith("LF:") and line[3:].strip().isdigit():
            found += int(line[3:].strip())
        elif line.startswith("LH:") and line[3:].strip().isdigit():
            hit += int(line[3:].strip())
    return _clamp_pct((hit / found) * MAX_PCT) if found > 0 else None


def _nested_number(data: Mapping[str, object], path: Sequence[str]) -> float | None:
    cur: object = data
    for key in path:
        if not isinstance(cur, dict):
            return None
        cur = cur.get(key)
    if isinstance(cur, (int, float)) and not isinstance(cur, bool) and math.isfinite(float(cur)):
        return float(cur)
    return None


def parse_coverage_json(text: str) -> float | None:
    try:
        data = json.loads(text)
    except ValueError:
        return None
    if not isinstance(data, dict):
        return None
    for path in (
        ("totals", "percent_covered"),
        ("total", "lines", "pct"),
        ("coverage_pct",),
        ("line_coverage",),
    ):
        found = _nested_number(data, path)
        if found is not None:
            return _clamp_pct(found)
    return None


def _detect_coverage(repo_dir: Path) -> tuple[float, str]:
    readers: tuple[tuple[str, Callable[[str], float | None]], ...] = (
        ("coverage.xml", parse_coverage_xml),
        ("lcov.info", parse_lcov_info),
        ("coverage.json", parse_coverage_json),
    )
    for filename, parser in readers:
        target = repo_dir / filename
        if target.is_file():
            try:
                text = target.read_text(encoding="utf-8")
            except OSError:
                continue
            parsed = parser(text)
            if parsed is not None:
                return parsed, filename
    return 0.0, "default"


def _line_has_suppression(line: str) -> bool:
    lower = line.lower()
    return any(marker in lower for marker in SUPPRESSION_MARKERS)


def _is_prose_comment(line: str) -> bool:
    trimmed = line.strip()
    if not trimmed or trimmed.startswith(("#!", "#[")) or _line_has_suppression(trimmed):
        return False
    return trimmed.startswith(("#", "//", "/*", "* "))


def _count_line_branches(line: str) -> int:
    trimmed = line.strip()
    if not trimmed or _is_prose_comment(trimmed):
        return 0
    tokens = TOKEN_SPLIT.split(trimmed)
    count = sum(1 for tok in tokens if tok in BRANCH_KEYWORDS)
    count += int("&&" in trimmed) + int("||" in trimmed) + int(" ? " in trimmed)
    return count


def _max_cyclomatic(text: str) -> int:
    max_cc = 1
    current = 1
    saw_fn = False
    for line in text.splitlines():
        trimmed = line.strip()
        if trimmed.startswith(FN_PREFIXES) or "=> {" in trimmed:
            if saw_fn:
                max_cc = max(max_cc, current)
            saw_fn = True
            current = 1
        current += _count_line_branches(line)
    return max(max_cc, current)


def _scan_repo(repo_dir: Path) -> _RepoScan:
    files = _collect_source_files(repo_dir)
    observed_max = 1
    suppressions = 0
    legacy_prose = 0
    test_count = 0
    for rel in files:
        try:
            text = (repo_dir / rel).read_text(encoding="utf-8")
        except (OSError, UnicodeDecodeError):
            continue
        observed_max = max(observed_max, _max_cyclomatic(text))
        for line in text.splitlines():
            if _line_has_suppression(line):
                suppressions += 1
            elif _is_prose_comment(line):
                legacy_prose += 1
        if _is_test_path(rel):
            test_count += sum(
                1 for line in text.splitlines() if line.strip().startswith(TEST_PREFIXES)
            )
    cov_pct, cov_source = _detect_coverage(repo_dir)
    return _RepoScan(
        source_files=len(files),
        observed_max_cyclomatic=observed_max,
        suppressions=suppressions,
        legacy_prose_comments=legacy_prose,
        test_count=test_count,
        coverage_pct=cov_pct,
        coverage_source=cov_source,
    )


def scan_baseline(
    repo_dir: Path,
    *,
    coverage: float | None = None,
    max_cyclomatic: int | None = None,
    test_count: int | None = None,
) -> ShadowBaseline:
    if coverage is not None and (not math.isfinite(coverage) or not (0.0 <= coverage <= MAX_PCT)):
        msg = "coverage must be a finite number between 0 and 100"
        raise ShadowError(msg)
    if max_cyclomatic is not None and max_cyclomatic < 1:
        msg = "max_cyclomatic must be at least 1"
        raise ShadowError(msg)
    metrics = _scan_repo(repo_dir)
    cov_pct, cov_source = (
        (_round1(coverage), "override")
        if coverage is not None
        else (metrics.coverage_pct, metrics.coverage_source)
    )
    cc_limit = (
        max_cyclomatic
        if max_cyclomatic is not None
        else max(metrics.observed_max_cyclomatic + CYCLOMATIC_HEADROOM, MIN_CYCLOMATIC_BASELINE)
    )
    tests = metrics.test_count if test_count is None else test_count
    return ShadowBaseline(
        mode="shadow",
        coverage_pct=cov_pct,
        coverage_source=cov_source,
        max_cyclomatic=cc_limit,
        suppressions=metrics.suppressions,
        legacy_prose_comments=metrics.legacy_prose_comments,
        test_count=tests,
        source_files=metrics.source_files,
    )


def render_thresholds_toml(baseline: ShadowBaseline) -> str:
    return (
        "[coverage]\n"
        f"baseline = {float(baseline.coverage_pct)}\n\n"
        "[tests]\n"
        f"min_count = {baseline.test_count}\n\n"
        "[ceilings.complexity]\n"
        f"max_cyclomatic = {baseline.max_cyclomatic}\n\n"
        "[ceilings.suppressions]\n"
        f"max = {baseline.suppressions}\n\n"
        "[ceilings.comments]\n"
        f"legacy_prose = {baseline.legacy_prose_comments}\n"
    )


def _render_gate_lines(gates: Sequence[Mapping[str, object]]) -> list[str]:
    lines: list[str] = []
    for gate in gates:
        lines.extend(["", "[[gate]]", f"name = {json.dumps(str(gate['name']))}"])
        question = str(gate.get("question", ""))
        if question:
            lines.append(f"question = {json.dumps(question)}")
        lines.append(f"tier = {json.dumps(str(gate.get('tier', '0')))}")
        lines.append(f"command = {json.dumps(str(gate.get('command', '')))}")
        timeout = gate.get("timeout_seconds")
        if isinstance(timeout, int) and not isinstance(timeout, bool):
            lines.append(f"timeout_seconds = {timeout}")
        paths = _str_list(gate, "paths")
        if paths:
            lines.append(f"paths = {_toml_str_list(paths)}")
        tool = str(gate.get("tool", ""))
        if tool:
            lines.append(f"tool = {json.dumps(tool)}")
    return lines


def _render_ceilings_lines(ceilings: Mapping[str, object]) -> list[str]:
    lines: list[str] = []
    scalars = (
        ("tier0_seconds", True),
        ("tier1_seconds", True),
        ("tier2_seconds", True),
        ("decision_points", False),
        ("architecture_parts", False),
    )
    present = [(k, is_f) for k, is_f in scalars if k in ceilings]
    if present:
        lines.extend(["", "[ceilings]"])
        for key, is_f in present:
            raw = ceilings[key]
            val = str(float(raw)) if is_f and isinstance(raw, (int, float)) else str(raw)
            lines.append(f"{key} = {val}")
    for sub in ("per_gate", "thresholds"):
        table = ceilings.get(sub)
        if isinstance(table, dict) and table:
            lines.extend(["", f"[ceilings.{sub}]"])
            lines.extend(f"{_toml_key(str(k))} = {float(table[k])}" for k in sorted(table))
    return lines


def _render_config_with_opt_ins(cfg: Mapping[str, object]) -> str:
    project = cfg["project"]
    if not isinstance(project, dict):
        msg = "missing [project] table"
        raise ShadowError(msg)
    lines = [
        "[project]",
        f"name = {json.dumps(str(project['name']))}",
        f"ratchet_version = {json.dumps(str(project['ratchet_version']))}",
        f"schema_version = {project.get('schema_version', 1)}",
        f"application_types = {_toml_str_list(_str_list(project, 'application_types'))}",
        f"lifecycle = {json.dumps(str(project['lifecycle']))}",
        f"merge = {json.dumps(str(project['merge']))}",
        f"default_branch = {json.dumps(str(project['default_branch']))}",
    ]
    raw_gates = cfg.get("gate")
    if isinstance(raw_gates, list):
        lines.extend(_render_gate_lines([g for g in raw_gates if isinstance(g, dict)]))
    raw_ceilings = cfg.get("ceilings")
    if isinstance(raw_ceilings, dict):
        lines.extend(_render_ceilings_lines(raw_ceilings))
    raw_guards = cfg.get("guard")
    if isinstance(raw_guards, list):
        for guard in raw_guards:
            if isinstance(guard, dict):
                lines.extend(["", "[[guard]]", f"name = {json.dumps(str(guard['name']))}"])
                reason = str(guard.get("reason", ""))
                if reason:
                    lines.append(f"reason = {json.dumps(reason)}")
                lines.append(f"mode = {json.dumps(str(guard.get('mode', 'immutable')))}")
                lines.append(f"paths = {_toml_str_list(_str_list(guard, 'paths'))}")
    raw_opt_ins = cfg.get("opt_ins")
    if isinstance(raw_opt_ins, dict) and raw_opt_ins:
        lines.extend(["", "[opt_ins]"])
        for key in sorted(raw_opt_ins):
            val = "true" if raw_opt_ins[key] else "false"
            lines.append(f"{_toml_key(str(key))} = {val}")
    return "\n".join(lines) + "\n"


def _apply_baseline_to_cfg(
    cfg: dict[str, object], baseline: ShadowBaseline, *, shadow: bool
) -> None:
    opt_ins = cfg.get("opt_ins")
    opt_map: dict[str, object] = dict(opt_ins) if isinstance(opt_ins, dict) else {}
    opt_map[SHADOW_MODE_OPT_IN] = shadow
    cfg["opt_ins"] = opt_map

    ceilings = cfg.get("ceilings")
    ceil_map: dict[str, object] = dict(ceilings) if isinstance(ceilings, dict) else {}
    raw_thresh = ceil_map.get("thresholds")
    thresh_map: dict[str, object] = dict(raw_thresh) if isinstance(raw_thresh, dict) else {}
    thresh_map["coverage.baseline"] = float(baseline.coverage_pct)
    thresh_map["complexity.max_cyclomatic"] = float(baseline.max_cyclomatic)
    thresh_map["suppressions.max"] = float(baseline.suppressions)
    thresh_map["comments.legacy_prose"] = float(baseline.legacy_prose_comments)
    thresh_map["tests.min_count"] = float(baseline.test_count)
    ceil_map["thresholds"] = thresh_map
    cfg["ceilings"] = ceil_map


def _ensure_shadow_log_gitignored(repo_dir: Path) -> Path | None:
    gi_path = repo_dir / ".gitignore"
    existing = gi_path.read_text(encoding="utf-8") if gi_path.is_file() else ""
    covered = {".ratchet", ".ratchet/", "/.ratchet/", ".ratchet/shadow-log.jsonl"}
    if any(line.strip() in covered for line in existing.splitlines()):
        return None
    suffix = "" if (not existing or existing.endswith("\n")) else "\n"
    return _write_text(gi_path, f"{existing}{suffix}.ratchet/shadow-log.jsonl\n")


def adopt_shadow(
    repo_dir: Path,
    registry_dir: Path | None = None,
    *,
    options: ShadowAdoptOptions | None = None,
) -> ShadowAdoptResult:
    opts = ShadowAdoptOptions() if options is None else options
    config_path = repo_dir / instant_floor.CONFIG_FILENAME
    if opts.apply and not opts.force and config_path.exists():
        msg = f"{config_path} already exists (pass --force to overwrite)"
        raise ShadowError(msg)
    baseline = scan_baseline(
        repo_dir,
        coverage=opts.coverage,
        max_cyclomatic=opts.max_cyclomatic,
        test_count=opts.test_count,
    )
    try:
        floor = instant_floor.adopt_instant_floor(
            repo_dir, registry_dir, pack_id=opts.pack_id, apply=False, force=opts.force
        )
    except instant_floor.InstantFloorError as exc:
        raise ShadowError(str(exc)) from exc

    cfg = tomllib.loads(floor.toml)
    _apply_baseline_to_cfg(cfg, baseline, shadow=True)
    rendered_toml = _render_config_with_opt_ins(cfg)
    baseline_toml = baseline.to_toml()
    thresholds_toml = render_thresholds_toml(baseline)

    written: list[Path] = []
    if opts.apply:
        written.append(_write_text(config_path, rendered_toml))
        manifest_path = repo_dir / instant_floor.GUARDS_MANIFEST_REL
        if opts.force or not manifest_path.exists():
            written.append(_write_text(manifest_path, floor.guards_manifest_toml))
        bites_path = repo_dir / instant_floor.BITES_REGISTRY_REL
        if opts.force or not bites_path.exists():
            written.append(_write_text(bites_path, floor.bites_toml))
        thresholds_path = repo_dir / THRESHOLDS_REL
        if opts.force or not thresholds_path.exists():
            written.append(_write_text(thresholds_path, thresholds_toml))
        written.append(_write_text(repo_dir / SHADOW_BASELINE_REL, baseline_toml))
        log_path = repo_dir / SHADOW_LOG_REL
        if not log_path.exists():
            written.append(_write_text(log_path, ""))
        gi = _ensure_shadow_log_gitignored(repo_dir)
        if gi is not None:
            written.append(gi)

    return ShadowAdoptResult(
        selected_pack=floor.selected_pack,
        fallback=floor.fallback,
        applied=opts.apply,
        gates=floor.gates,
        baseline=baseline,
        toml=rendered_toml,
        baseline_toml=baseline_toml,
        thresholds_toml=thresholds_toml,
        written_paths=tuple(written),
    )


def _load_ratchet_config(repo_dir: Path) -> dict[str, object]:
    config_path = repo_dir / instant_floor.CONFIG_FILENAME
    try:
        data = tomllib.loads(config_path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError) as exc:
        msg = f"cannot load {config_path}: {exc}"
        raise ShadowError(msg) from exc
    return data


def _as_int(value: object, default: int) -> int:
    if isinstance(value, (int, float)) and not isinstance(value, bool):
        return max(0, int(value))
    return default


def _as_float(value: object, default: float) -> float:
    if isinstance(value, (int, float)) and not isinstance(value, bool):
        return float(value)
    return default


def _load_baseline(repo_dir: Path, cfg: Mapping[str, object]) -> ShadowBaseline:
    path = repo_dir / SHADOW_BASELINE_REL
    if path.is_file():
        try:
            data = tomllib.loads(path.read_text(encoding="utf-8"))
        except (OSError, tomllib.TOMLDecodeError) as exc:
            msg = f"invalid shadow baseline TOML: {exc}"
            raise ShadowError(msg) from exc
        return ShadowBaseline(
            mode=str(data.get("mode", "shadow")),
            coverage_pct=_round1(_as_float(data.get("coverage_pct"), 0.0)),
            coverage_source=str(data.get("coverage_source", "default")),
            max_cyclomatic=max(1, _as_int(data.get("max_cyclomatic"), MIN_CYCLOMATIC_BASELINE)),
            suppressions=_as_int(data.get("suppressions"), 0),
            legacy_prose_comments=_as_int(data.get("legacy_prose_comments"), 0),
            test_count=_as_int(data.get("test_count"), 0),
            source_files=_as_int(data.get("source_files"), 0),
        )
    opt_ins = cfg.get("opt_ins")
    in_shadow = isinstance(opt_ins, dict) and opt_ins.get(SHADOW_MODE_OPT_IN) is True
    ceilings = cfg.get("ceilings")
    raw_t = ceilings.get("thresholds") if isinstance(ceilings, dict) else None
    thresh = raw_t if isinstance(raw_t, dict) else {}
    return ShadowBaseline(
        mode="shadow" if in_shadow else "enforced",
        coverage_pct=_round1(_as_float(thresh.get("coverage.baseline"), 0.0)),
        coverage_source="config",
        max_cyclomatic=max(
            1, _as_int(thresh.get("complexity.max_cyclomatic"), MIN_CYCLOMATIC_BASELINE)
        ),
        suppressions=_as_int(thresh.get("suppressions.max"), 0),
        legacy_prose_comments=_as_int(thresh.get("comments.legacy_prose"), 0),
        test_count=_as_int(thresh.get("tests.min_count"), 0),
        source_files=0,
    )


def record_shadow_eval(repo_dir: Path, record: ShadowEvalRecord) -> Path:
    path = repo_dir / SHADOW_LOG_REL
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("a", encoding="utf-8") as handle:
            handle.write(record.to_json() + "\n")
    except OSError as exc:
        msg = f"cannot write {path}: {exc}"
        raise ShadowError(msg) from exc
    return path


def _run_shell_gate(command: str, repo_dir: Path) -> tuple[int, int]:
    started = time.monotonic()
    completed = subprocess.run(
        ["bash", "-euo", "pipefail", "-c", command],
        cwd=repo_dir,
        capture_output=True,
        text=True,
        check=False,
    )
    elapsed_ms = round((time.monotonic() - started) * 1000.0)
    return completed.returncode, elapsed_ms


def _run_git(repo_dir: Path, args: Sequence[str]) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["git", *args],
        cwd=repo_dir,
        capture_output=True,
        text=True,
        check=False,
    )


def _evaluate_tree(
    repo_dir: Path, cfg: Mapping[str, object], baseline: ShadowBaseline
) -> tuple[list[ShadowViolation], list[str], int, int]:
    metrics = _scan_repo(repo_dir)
    violations: list[ShadowViolation] = []
    if metrics.coverage_source != "default" and metrics.coverage_pct + 1e-6 < baseline.coverage_pct:
        violations.append(
            ShadowViolation(
                "coverage_drop",
                f"coverage dropped to {float(metrics.coverage_pct)}% "
                f"(baseline {float(baseline.coverage_pct)}%)",
            )
        )
    if metrics.observed_max_cyclomatic > baseline.max_cyclomatic:
        violations.append(
            ShadowViolation(
                "complexity_spike",
                f"max cyclomatic {metrics.observed_max_cyclomatic} "
                f"exceeded baseline {baseline.max_cyclomatic}",
            )
        )
    if metrics.suppressions > baseline.suppressions:
        violations.append(
            ShadowViolation(
                "new_suppressions",
                f"suppressions increased to {metrics.suppressions} "
                f"(baseline {baseline.suppressions})",
            )
        )
    if metrics.test_count < baseline.test_count:
        violations.append(
            ShadowViolation(
                "failing_check",
                f"test count dropped to {metrics.test_count} (baseline {baseline.test_count})",
            )
        )

    tier0_ms, tier1_ms, flaky, gate_violations = _evaluate_gates(repo_dir, cfg)
    violations.extend(gate_violations)
    return violations, flaky, tier0_ms, tier1_ms


def _evaluate_gates(
    repo_dir: Path, cfg: Mapping[str, object]
) -> tuple[int, int, list[str], list[ShadowViolation]]:
    raw_gates = cfg.get("gate")
    gates = [g for g in raw_gates if isinstance(g, dict)] if isinstance(raw_gates, list) else []
    tier0_ms = 0
    tier1_ms = 0
    flaky: list[str] = []
    violations: list[ShadowViolation] = []
    for gate in gates:
        tier = str(gate.get("tier", "0"))
        if tier not in {"0", "1"}:
            continue
        name = str(gate.get("name", ""))
        cmd = str(gate.get("command", ""))
        code, ms = _run_shell_gate(cmd, repo_dir)
        if tier == "0":
            tier0_ms += ms
        else:
            tier1_ms += ms
        if code != 0:
            retry_code, _ = _run_shell_gate(cmd, repo_dir)
            if retry_code == 0:
                flaky.append(name)
                violations.append(
                    ShadowViolation("flaky_check", f"gate '{name}' failed then passed on retry")
                )
            else:
                violations.append(
                    ShadowViolation("failing_check", f"gate '{name}' exited with {code}")
                )
    return tier0_ms, tier1_ms, flaky, violations


def _guard_hits_for_files(cfg: Mapping[str, object], files: Sequence[str]) -> list[str]:
    raw_guards = cfg.get("guard")
    guards = [g for g in raw_guards if isinstance(g, dict)] if isinstance(raw_guards, list) else []
    hits: set[str] = set()
    for rel in files:
        for guard in guards:
            patterns = _str_list(guard, "paths")
            if patterns and gatelib.matches(rel, patterns):
                hits.add(f"guard:{guard.get('name', '')}")
    return sorted(hits)


def _recent_commits(repo_dir: Path, limit: int) -> list[str]:
    if limit <= 0:
        return []
    proc = _run_git(repo_dir, ["log", "-n", str(limit), "--format=%H"])
    if proc.returncode != 0:
        return []
    return [line.strip() for line in proc.stdout.splitlines() if line.strip()]


def _commit_added_suppressions(repo_dir: Path, sha: str) -> int:
    proc = _run_git(repo_dir, ["show", "--format=", "-U0", sha])
    if proc.returncode != 0:
        return 0
    return sum(
        1
        for line in proc.stdout.splitlines()
        if line.startswith("+") and not line.startswith("+++") and _line_has_suppression(line[1:])
    )


def evaluate_shadow(repo_dir: Path, *, since_commits: int = 0) -> list[ShadowEvalRecord]:
    cfg = _load_ratchet_config(repo_dir)
    baseline = _load_baseline(repo_dir, cfg)
    branch_proc = _run_git(repo_dir, ["rev-parse", "--abbrev-ref", "HEAD"])
    branch = branch_proc.stdout.strip() if branch_proc.returncode == 0 else "local"
    branch = branch or "local"
    tree_violations, flaky, tier0_ms, tier1_ms = _evaluate_tree(repo_dir, cfg, baseline)
    commits = _recent_commits(repo_dir, since_commits)
    if not commits:
        record = ShadowEvalRecord(
            commit="working-tree",
            branch=branch,
            passed=not tree_violations,
            violations=tuple(tree_violations),
            guard_hits=(),
            tier0_ms=tier0_ms,
            tier1_ms=tier1_ms,
            flaky_checks=tuple(flaky),
        )
        record_shadow_eval(repo_dir, record)
        return [record]

    records: list[ShadowEvalRecord] = []
    for idx, sha in enumerate(commits):
        diff_proc = _run_git(repo_dir, ["diff-tree", "--no-commit-id", "--name-only", "-r", sha])
        touched = [line.strip() for line in diff_proc.stdout.splitlines() if line.strip()]
        hits = _guard_hits_for_files(cfg, touched)
        violations = [ShadowViolation("guard_hit", f"commit {sha} touched {h}") for h in hits]
        if idx == 0:
            violations.extend(tree_violations)
            rec_t0, rec_t1, rec_flaky = tier0_ms, tier1_ms, tuple(flaky)
        else:
            added = _commit_added_suppressions(repo_dir, sha)
            if added > 0:
                violations.append(
                    ShadowViolation(
                        "new_suppressions", f"commit {sha} added {added} suppression(s)"
                    )
                )
            rec_t0, rec_t1, rec_flaky = 0, 0, ()
        record = ShadowEvalRecord(
            commit=sha,
            branch=branch,
            passed=not violations,
            violations=tuple(violations),
            guard_hits=tuple(hits),
            tier0_ms=rec_t0,
            tier1_ms=rec_t1,
            flaky_checks=rec_flaky,
        )
        record_shadow_eval(repo_dir, record)
        records.append(record)
    return records


def _parse_eval_record(line: str) -> ShadowEvalRecord:
    try:
        data = json.loads(line)
    except ValueError as exc:
        msg = f"invalid shadow log JSON: {exc}"
        raise ShadowError(msg) from exc
    if not isinstance(data, dict):
        msg = "shadow log entry must be a JSON object"
        raise ShadowError(msg)
    raw_v = data.get("violations")
    violations = tuple(
        ShadowViolation(str(item.get("category", "unknown")), str(item.get("detail", "")))
        for item in (raw_v if isinstance(raw_v, list) else [])
        if isinstance(item, dict)
    )
    return ShadowEvalRecord(
        commit=str(data.get("commit", "unknown")),
        branch=str(data.get("branch", "local")),
        passed=bool(data.get("passed", False)),
        violations=violations,
        guard_hits=tuple(_str_list(data, "guard_hits")),
        tier0_ms=_as_int(data.get("tier0_ms"), 0),
        tier1_ms=_as_int(data.get("tier1_ms"), 0),
        flaky_checks=tuple(_str_list(data, "flaky_checks")),
    )


def _read_shadow_log(repo_dir: Path) -> list[ShadowEvalRecord]:
    path = repo_dir / SHADOW_LOG_REL
    if not path.is_file():
        return []
    return [
        _parse_eval_record(line.strip())
        for line in path.read_text(encoding="utf-8").splitlines()
        if line.strip()
    ]


def _read_events_guard_hits(repo_dir: Path) -> list[str]:
    path = repo_dir / EVENTS_TSV_REL
    if not path.is_file():
        return []
    hits: list[str] = []
    for raw_line in path.read_text(encoding="utf-8").splitlines():
        line = raw_line.strip()
        if not line or line.startswith("date\t"):
            continue
        cols = line.split("\t")
        if len(cols) >= MIN_EVENT_COLS:
            event, sign = cols[1].strip(), cols[2].strip()
            if event in {"guard", "guard_hit", "deny"} or sign.startswith("guard:"):
                hits.append(sign)
    return hits


def _compute_tier_headroom(tier: str, ceiling_secs: float, samples: Sequence[int]) -> TierHeadroom:
    ceiling_ms = round(max(0.0, ceiling_secs) * 1000.0)
    max_ms = max(samples, default=0)
    avg_ms = (sum(samples) // len(samples)) if samples else 0
    if ceiling_ms == 0:
        headroom = 0.0
    else:
        headroom = _round1((max(0, ceiling_ms - max_ms) / ceiling_ms) * MAX_PCT)
    return TierHeadroom(
        tier=tier,
        ceiling_ms=ceiling_ms,
        max_elapsed_ms=max_ms,
        avg_elapsed_ms=avg_ms,
        headroom_pct=headroom,
    )


def shadow_report(
    repo_dir: Path,
    *,
    since_commits: int = 0,
    run_eval: bool = False,
) -> ShadowReportResult:
    cfg = _load_ratchet_config(repo_dir)
    if run_eval:
        evaluate_shadow(repo_dir, since_commits=since_commits)
    baseline = _load_baseline(repo_dir, cfg)
    records = _read_shadow_log(repo_dir)
    evaluated = len(records)
    auto_merge = sum(1 for r in records if r.passed)
    auto_pct = _round1((auto_merge / evaluated) * MAX_PCT) if evaluated else 0.0

    breakdown: Counter[str] = Counter()
    guard_counts: Counter[str] = Counter()
    t0_samples: list[int] = []
    t1_samples: list[int] = []
    for rec in records:
        for violation in rec.violations:
            breakdown[violation.category] += 1
        for hit in rec.guard_hits:
            guard_counts[hit] += 1
        t0_samples.append(rec.tier0_ms)
        t1_samples.append(rec.tier1_ms)
    for hit in _read_events_guard_hits(repo_dir):
        guard_counts[hit] += 1

    top_rules = tuple(
        sorted(guard_counts.items(), key=lambda item: (-item[1], item[0]))[:TOP_GUARD_RULES_LIMIT]
    )
    ceilings = cfg.get("ceilings")
    ceil_map = ceilings if isinstance(ceilings, dict) else {}
    t0_ceil = _as_float(ceil_map.get("tier0_seconds"), instant_floor.DEFAULT_TIER0_SECONDS)
    t1_ceil = _as_float(ceil_map.get("tier1_seconds"), instant_floor.DEFAULT_TIER1_SECONDS)
    headroom = (
        _compute_tier_headroom("tier0", t0_ceil, t0_samples),
        _compute_tier_headroom("tier1", t1_ceil, t1_samples),
    )
    opt_ins = cfg.get("opt_ins")
    mode = (
        "shadow"
        if isinstance(opt_ins, dict) and opt_ins.get(SHADOW_MODE_OPT_IN) is True
        else baseline.mode
    )
    return ShadowReportResult(
        mode=mode,
        evaluated_count=evaluated,
        would_auto_merge_count=auto_merge,
        would_auto_merge_pct=auto_pct,
        would_catch_count=sum(breakdown.values()),
        would_catch_breakdown=dict(sorted(breakdown.items())),
        guard_hits_count=sum(guard_counts.values()),
        top_guard_rules=top_rules,
        ceiling_headroom=headroom,
        baseline=baseline,
    )


def _render_enforce_pr_body(baseline: ShadowBaseline, evidence: ShadowReportResult) -> str:
    lines = [
        "## Why",
        "",
        (
            "Transition this repository from Ratchet brownfield shadow mode to enforced Ratchet "
            "Method using the recorded Day-1 baseline floor without rewriting legacy files."
        ),
        "",
        "## Shadow Evidence",
        "",
        f"- Evaluations recorded: {evidence.evaluated_count}",
        (
            f"- Would auto-merge: {evidence.would_auto_merge_count}/{evidence.evaluated_count} "
            f"({float(evidence.would_auto_merge_pct)}%)"
        ),
        f"- Would catch: {evidence.would_catch_count}",
        *(f"  - `{cat}`: {cnt}" for cat, cnt in sorted(evidence.would_catch_breakdown.items())),
        f"- Guard hits recorded: {evidence.guard_hits_count}",
        "",
        "## Day-1 Ratchet Floor",
        "",
        (
            f"- Coverage floor: `{float(baseline.coverage_pct)}%` "
            f"(source: `{baseline.coverage_source}`)"
        ),
        f"- Max cyclomatic complexity ceiling: `{baseline.max_cyclomatic}`",
        f"- Suppressions ceiling: `{baseline.suppressions}`",
        f"- Legacy prose comments ceiling: `{baseline.legacy_prose_comments}`",
        f"- Minimum test count floor: `{baseline.test_count}`",
        "",
        "## What changed",
        "",
        "- Flipped `opt_ins.shadow_mode` to `false` in `ratchet.toml`.",
        "- Preserved all recorded baselines in `ratchet.toml` and `quality/thresholds.toml`.",
        "- Zero legacy source files modified.",
    ]
    return "\n".join(lines) + "\n"


def enforce_shadow(
    repo_dir: Path,
    *,
    branch: str | None = None,
    apply: bool = False,
    dry_run: bool = False,
    open_pr: bool = False,
) -> EnforceResult:
    cfg = _load_ratchet_config(repo_dir)
    baseline = _load_baseline(repo_dir, cfg)
    opt_ins = cfg.get("opt_ins")
    in_shadow = (
        isinstance(opt_ins, dict) and opt_ins.get(SHADOW_MODE_OPT_IN) is True
    ) or baseline.mode == "shadow"
    if not in_shadow:
        msg = "repository is not currently in shadow mode"
        raise ShadowError(msg)

    evidence = shadow_report(repo_dir)
    enforced_baseline = ShadowBaseline(
        mode="enforced",
        coverage_pct=baseline.coverage_pct,
        coverage_source=baseline.coverage_source,
        max_cyclomatic=baseline.max_cyclomatic,
        suppressions=baseline.suppressions,
        legacy_prose_comments=baseline.legacy_prose_comments,
        test_count=baseline.test_count,
        source_files=baseline.source_files,
    )
    _apply_baseline_to_cfg(cfg, enforced_baseline, shadow=False)
    updated_toml = _render_config_with_opt_ins(cfg)
    thresholds_toml = render_thresholds_toml(enforced_baseline)
    branch_name = DEFAULT_ENFORCE_BRANCH if branch is None else branch
    pr_title = (
        f"chore(ratchet): enforce Ratchet from {float(enforced_baseline.coverage_pct)}% baseline"
    )
    pr_body = _render_enforce_pr_body(enforced_baseline, evidence)

    should_apply = apply and not dry_run
    branch_created = False
    pr_opened = False
    pr_body_path: Path | None = None
    written: list[Path] = []
    if should_apply:
        if branch is not None:
            proc = _run_git(repo_dir, ["checkout", "-B", branch])
            if proc.returncode != 0:
                msg = f"git checkout -B {branch} failed: {proc.stderr.strip()}"
                raise ShadowError(msg)
            branch_created = True
        written.append(_write_text(repo_dir / instant_floor.CONFIG_FILENAME, updated_toml))
        written.append(_write_text(repo_dir / THRESHOLDS_REL, thresholds_toml))
        written.append(_write_text(repo_dir / SHADOW_BASELINE_REL, enforced_baseline.to_toml()))
        pr_body_path = _write_text(repo_dir / SHADOW_ENFORCE_PR_REL, pr_body)
        written.append(pr_body_path)
        if open_pr:
            gh = subprocess.run(
                [
                    "gh",
                    "pr",
                    "create",
                    "--title",
                    pr_title,
                    "--body-file",
                    SHADOW_ENFORCE_PR_REL.as_posix(),
                ],
                cwd=repo_dir,
                capture_output=True,
                text=True,
                check=False,
            )
            if gh.returncode != 0:
                msg = f"gh pr create failed: {gh.stderr.strip()}"
                raise ShadowError(msg)
            pr_opened = True

    return EnforceResult(
        applied=should_apply,
        branch=branch_name,
        branch_created=branch_created,
        pr_opened=pr_opened,
        pr_title=pr_title,
        pr_body=pr_body,
        pr_body_path=pr_body_path,
        updated_toml=updated_toml,
        baseline=enforced_baseline,
        evidence=evidence,
        written_paths=tuple(written),
    )


def _native_adopt_argv(native: Path, options: argparse.Namespace) -> list[str]:
    reg = stack_packs.DEFAULT_REGISTRY_DIR if options.registry is None else options.registry
    argv = [str(native), "adopt", "--shadow", "--repo", str(options.repo), "--registry", str(reg)]
    pairs = (
        ("--pack", options.pack),
        ("--coverage", options.coverage),
        ("--max-cyclomatic", options.max_cyclomatic),
        ("--test-count", options.test_count),
    )
    for flag, val in pairs:
        if val is not None:
            argv.extend([flag, str(val)])
    for flag, enabled in (("--apply", options.apply), ("--force", options.force)):
        if enabled:
            argv.append(flag)
    return argv


def _native_enforce_argv(native: Path, options: argparse.Namespace) -> list[str]:
    argv = [str(native), "enforce", "--repo", str(options.repo)]
    if options.branch is not None:
        argv.extend(["--branch", options.branch])
    flags = (
        ("--apply", options.apply),
        ("--dry-run", options.dry_run),
        ("--open-pr", options.open_pr),
    )
    for flag, enabled in flags:
        if enabled:
            argv.append(flag)
    return argv


def _delegate_native(options: argparse.Namespace) -> int | None:
    if options.offline:
        return None
    native = ratchet_bin.resolve_binary(allow_download=False)
    if native is None:
        return None
    if options.command == "adopt-shadow":
        argv = _native_adopt_argv(native, options)
    elif options.command == "shadow-report":
        argv = [
            str(native),
            "shadow-report",
            "--repo",
            str(options.repo),
            "--since-commits",
            str(options.since_commits),
        ]
        if options.eval:
            argv.append("--eval")
    else:
        argv = _native_enforce_argv(native, options)
    if options.json:
        argv.append("--json")
    return subprocess.run(argv, check=False).returncode


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="shadow_mode.py")
    sub = parser.add_subparsers(dest="command", required=True)

    p_adopt = sub.add_parser("adopt-shadow")
    p_adopt.add_argument("--repo", type=Path, default=Path())
    p_adopt.add_argument("--registry", type=Path, default=None)
    p_adopt.add_argument("--pack", default=None)
    p_adopt.add_argument("--coverage", type=float, default=None)
    p_adopt.add_argument("--max-cyclomatic", type=int, default=None)
    p_adopt.add_argument("--test-count", type=int, default=None)
    p_adopt.add_argument("--apply", action="store_true")
    p_adopt.add_argument("--force", action="store_true")
    p_adopt.add_argument("--json", action="store_true")
    p_adopt.add_argument("--offline", action="store_true")

    p_rep = sub.add_parser("shadow-report")
    p_rep.add_argument("--repo", type=Path, default=Path())
    p_rep.add_argument("--since-commits", type=int, default=0)
    p_rep.add_argument("--eval", action="store_true")
    p_rep.add_argument("--json", action="store_true")
    p_rep.add_argument("--offline", action="store_true")

    p_enf = sub.add_parser("enforce")
    p_enf.add_argument("--repo", type=Path, default=Path())
    p_enf.add_argument("--branch", default=None)
    p_enf.add_argument("--apply", action="store_true")
    p_enf.add_argument("--dry-run", action="store_true")
    p_enf.add_argument("--open-pr", action="store_true")
    p_enf.add_argument("--json", action="store_true")
    p_enf.add_argument("--offline", action="store_true")
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    options = _build_parser().parse_args(argv)
    delegated = _delegate_native(options)
    if delegated is not None:
        return delegated
    try:
        if options.command == "adopt-shadow":
            adopt_opts = ShadowAdoptOptions(
                pack_id=options.pack,
                apply=options.apply,
                force=options.force,
                coverage=options.coverage,
                max_cyclomatic=options.max_cyclomatic,
                test_count=options.test_count,
            )
            result: ShadowAdoptResult | ShadowReportResult | EnforceResult = adopt_shadow(
                options.repo.resolve(),
                options.registry,
                options=adopt_opts,
            )
        elif options.command == "shadow-report":
            result = shadow_report(
                options.repo.resolve(),
                since_commits=options.since_commits,
                run_eval=options.eval,
            )
        else:
            result = enforce_shadow(
                options.repo.resolve(),
                branch=options.branch,
                apply=options.apply,
                dry_run=options.dry_run,
                open_pr=options.open_pr,
            )
    except ShadowError as exc:
        sys.stderr.write(f"shadow-mode: {exc}\n")
        return 1
    if options.json:
        sys.stdout.write(json.dumps(result.to_dict(), indent=2) + "\n")
    else:
        sys.stdout.write(result.format_text())
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
