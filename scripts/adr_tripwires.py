#!/usr/bin/env python3
from __future__ import annotations

import argparse
import json
import math
import operator
import re
import shlex
import subprocess
import sys
from collections.abc import Mapping
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import TYPE_CHECKING, Literal

import gatelib
import runrecord

if TYPE_CHECKING:
    from collections.abc import Callable, Sequence

EvalStatus = Literal["ok", "tripped", "no_data", "skipped", "error"]
INACTIVE_STATUSES = frozenset({"superseded", "deprecated", "rejected", "retired"})
TELEMETRY_LOG = gatelib.STATE / "telemetry.jsonl"
DEFAULT_COMMAND_TIMEOUT = 30.0
REPEAT_FAILURE_THRESHOLD = 2
REQUIRED_HYPOTHESES = 2
PERCENTILE_95 = 0.95
INT_RE = re.compile(r"-?\d+")
FLOAT_RE = re.compile(r"-?(?:\d+\.\d*|\.\d+)(?:[eE][+-]?\d+)?")
OPS: dict[str, Callable[[float, float], bool]] = {
    ">": operator.gt,
    ">=": operator.ge,
    "<": operator.lt,
    "<=": operator.le,
}


@dataclass(frozen=True, slots=True)
class Tripwire:
    adr_path: str
    kind: Literal["telemetry", "command"]
    metric: str = ""
    gate: str | None = None
    op: str = ""
    threshold: float = 0.0
    window_runs: int | None = None
    command: tuple[str, ...] = ()
    expect_exit: int = 0
    timeout: float = DEFAULT_COMMAND_TIMEOUT
    message: str = ""


@dataclass(frozen=True, slots=True)
class Evaluation:
    adr_path: str
    kind: str
    status: EvalStatus
    detail: str
    metric: str = ""
    value: float | None = None
    threshold: float | None = None
    op: str = ""
    message: str = ""

    def as_dict(self) -> dict[str, object]:
        return asdict(self)


@dataclass(frozen=True, slots=True)
class LoopBreakerPrompt:
    gate: str
    consecutive_failures: int
    required_hypotheses: int
    message: str

    def as_dict(self) -> dict[str, object]:
        return asdict(self)


def extract_frontmatter(text: str) -> str | None:
    lines = text.splitlines()
    if not lines or lines[0].strip() != "---":
        return None
    for index in range(1, len(lines)):
        if lines[index].strip() == "---":
            return "\n".join(lines[1:index])
    return None


def _parse_inline_list(raw: str) -> list[object]:
    try:
        parsed = json.loads(raw)
    except ValueError:
        parsed = None
    if isinstance(parsed, list):
        return parsed
    inner = raw[1:-1].strip()
    return [_parse_scalar(part) for part in inner.split(",") if part.strip()]


def _parse_quoted(val: str) -> str:
    if val[0] == '"':
        try:
            return str(json.loads(val))
        except ValueError:
            return val[1:-1]
    return val[1:-1]


def _parse_scalar(raw: str) -> object:
    val = raw.strip()
    if not val:
        return ""
    if val.startswith("[") and val.endswith("]"):
        return _parse_inline_list(val)
    if len(val) >= 2 and val[0] == val[-1] and val[0] in {'"', "'"}:  # noqa: PLR2004 # -- quotes wrap a string
        return _parse_quoted(val)
    lower = val.lower()
    literals: dict[str, object] = {"true": True, "false": False, "null": None, "~": None}
    if lower in literals:
        return literals[lower]
    if INT_RE.fullmatch(val):
        return int(val)
    return float(val) if FLOAT_RE.fullmatch(val) else val


def _split_kv(text: str) -> tuple[str, str] | None:
    key, sep, value = text.partition(":")
    if not sep or not key.strip():
        return None
    return key.strip(), value.strip()


def _parse_section_lines(lines: Sequence[tuple[int, str]]) -> object:
    if not lines:
        return {}
    if lines[0][1] == "-" or lines[0][1].startswith("- "):
        return _parse_yaml_list(lines)
    return _parse_yaml_mapping(lines)


def _parse_yaml_mapping(lines: Sequence[tuple[int, str]]) -> dict[str, object]:
    mapping: dict[str, object] = {}
    list_items: list[object] | None = None
    list_indent = -1
    for indent, text in lines:
        if list_items is not None and indent > list_indent and text.startswith("- "):
            list_items.append(_parse_scalar(text[2:]))
            continue
        list_items = None
        pair = _split_kv(text)
        if pair is None:
            continue
        key, val = pair
        if not val:
            list_items = []
            mapping[key] = list_items
            list_indent = indent
        else:
            mapping[key] = _parse_scalar(val)
    return mapping


def _parse_yaml_list(lines: Sequence[tuple[int, str]]) -> list[object]:
    base_indent = lines[0][0]
    groups: list[list[tuple[int, str]]] = []
    for indent, text in lines:
        if indent == base_indent and (text == "-" or text.startswith("- ")):
            rest = text[2:].strip()
            groups.append([(indent + 2, rest)] if rest else [])
        else:
            groups[-1].append((indent, text))
    items: list[object] = []
    for group in groups:
        if not group:
            continue
        if len(group) == 1 and _split_kv(group[0][1]) is None:
            items.append(_parse_scalar(group[0][1]))
        else:
            items.append(_parse_yaml_mapping(group))
    return items


def parse_frontmatter(text: str) -> dict[str, object]:
    raw = extract_frontmatter(text)
    if raw is None:
        return {}
    result: dict[str, object] = {}
    section: str | None = None
    section_lines: list[tuple[int, str]] = []
    for line in raw.splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        indent = len(line) - len(line.lstrip(" "))
        if indent == 0:
            if section is not None:
                result[section] = _parse_section_lines(section_lines)
                section = None
                section_lines = []
            pair = _split_kv(stripped)
            if pair is None:
                continue
            key, val = pair
            if not val:
                section = key
            else:
                result[key] = _parse_scalar(val)
        elif section is not None:
            section_lines.append((indent, stripped))
    if section is not None:
        result[section] = _parse_section_lines(section_lines)
    return result


def _as_finite_float(value: object) -> float | None:
    if isinstance(value, int | float) and not isinstance(value, bool) and math.isfinite(value):
        return float(value)
    return None


def _as_positive_int(value: object) -> int | None:
    if isinstance(value, int) and not isinstance(value, bool) and value > 0:
        return value
    return None


def _parse_telemetry_tripwire(adr_path: str, raw: Mapping[str, object]) -> Tripwire | Evaluation:
    metric = raw.get("metric")
    op = raw.get("op")
    threshold = _as_finite_float(raw.get("threshold"))
    gate = raw.get("gate")
    window = raw.get("window_runs")
    message = raw.get("message", "")
    if not isinstance(metric, str) or not metric.strip():
        return Evaluation(adr_path, "telemetry", "error", "missing or invalid `metric`")
    if not isinstance(op, str) or op not in OPS:
        return Evaluation(adr_path, "telemetry", "error", f"unsupported operator `{op}`")
    if threshold is None:
        return Evaluation(adr_path, "telemetry", "error", "missing or invalid numeric `threshold`")
    if gate is not None and (not isinstance(gate, str) or not gate.strip()):
        return Evaluation(adr_path, "telemetry", "error", "invalid `gate` filter")
    parsed_window = _as_positive_int(window) if window is not None else None
    if window is not None and parsed_window is None:
        return Evaluation(adr_path, "telemetry", "error", "invalid positive integer `window_runs`")
    return Tripwire(
        adr_path=adr_path,
        kind="telemetry",
        metric=metric.strip(),
        gate=gate.strip() if isinstance(gate, str) else None,
        op=op,
        threshold=threshold,
        window_runs=parsed_window,
        message=str(message) if message is not None else "",
    )


def _parse_command_tripwire(adr_path: str, raw: Mapping[str, object]) -> Tripwire | Evaluation:
    cmd = raw.get("command")
    expect_exit = raw.get("expect_exit", 0)
    timeout = raw.get("timeout", DEFAULT_COMMAND_TIMEOUT)
    message = raw.get("message", "")
    if (
        not isinstance(cmd, list)
        or not cmd
        or not all(isinstance(part, str) and part for part in cmd)
    ):
        return Evaluation(
            adr_path, "command", "error", "`command` must be a non-empty list of strings"
        )
    if not isinstance(expect_exit, int) or isinstance(expect_exit, bool):
        return Evaluation(adr_path, "command", "error", "`expect_exit` must be an integer")
    timeout_val = _as_finite_float(timeout)
    if timeout_val is None or timeout_val <= 0:
        return Evaluation(adr_path, "command", "error", "`timeout` must be a positive number")
    return Tripwire(
        adr_path=adr_path,
        kind="command",
        command=tuple(cmd),
        expect_exit=expect_exit,
        timeout=timeout_val,
        message=str(message) if message is not None else "",
    )


def parse_tripwire(adr_path: str, raw: object) -> Tripwire | Evaluation:
    if not isinstance(raw, Mapping):
        return Evaluation(adr_path, "unknown", "error", "tripwire entry must be a mapping")
    kind = raw.get("kind")
    if kind == "telemetry":
        return _parse_telemetry_tripwire(adr_path, raw)
    if kind == "command":
        return _parse_command_tripwire(adr_path, raw)
    return Evaluation(adr_path, str(kind or "unknown"), "error", f"unsupported kind `{kind}`")


def load_adr_tripwires(root: Path) -> list[Tripwire | Evaluation]:
    adr_dir = root / "docs/adr"
    if not adr_dir.is_dir():
        return []
    found: list[Tripwire | Evaluation] = []
    for path in sorted(adr_dir.glob("*.md")):
        if path.is_symlink():
            continue
        text = gatelib.read_text(path)
        if text is None:
            continue
        meta = parse_frontmatter(text)
        status = str(meta.get("status", "accepted")).strip().lower()
        if any(status.startswith(inactive) for inactive in INACTIVE_STATUSES):
            continue
        rel = path.relative_to(root).as_posix()
        raw_entries: list[object] = []
        if "tripwire" in meta:
            raw_entries.append(meta["tripwire"])
        if "tripwires" in meta:
            many = meta["tripwires"]
            if isinstance(many, list):
                raw_entries.extend(many)
            else:
                found.append(
                    Evaluation(rel, "unknown", "error", "`tripwires` must be a list of mappings")
                )
        found.extend(parse_tripwire(rel, entry) for entry in raw_entries)
    return found


def load_telemetry_records(
    root: Path, *, paths: Sequence[Path] | None = None
) -> list[dict[str, object]]:
    sources = paths if paths is not None else (root / runrecord.TIMING, root / TELEMETRY_LOG)
    records: list[dict[str, object]] = []
    for path in sources:
        records.extend(runrecord.read(path))
    return records


def _matches_gate(record: Mapping[str, object], gate: str | None) -> bool:
    if gate is None:
        return True
    return record.get("key") == gate or record.get("gate") == gate


def _gate_duration_metric(
    records: Sequence[Mapping[str, object]],
    *,
    metric: str,
    gate: str | None,
    window_runs: int | None,
) -> float | None:
    values = [
        sec
        for rec in records
        if "kind" not in rec
        and _matches_gate(rec, gate)
        and (sec := _as_finite_float(rec.get("seconds"))) is not None
    ]
    if window_runs is not None:
        values = values[-window_runs:]
    if not values:
        return None
    if metric == "gate_duration_seconds":
        return values[-1]
    ordered = sorted(values)
    index = min(len(ordered) - 1, math.ceil(PERCENTILE_95 * len(ordered)) - 1)
    return ordered[index]


def _flake_rate_metric(
    records: Sequence[Mapping[str, object]],
    *,
    gate: str | None,
    window_runs: int | None,
) -> float | None:
    samples: list[tuple[str, str, bool]] = []
    for rec in records:
        if "kind" in rec or not _matches_gate(rec, gate):
            continue
        key, tree, code = rec.get("key"), rec.get("tree"), rec.get("exit")
        if (
            isinstance(key, str)
            and key
            and isinstance(tree, str)
            and tree
            and tree != runrecord.NO_TREE
            and isinstance(code, int)
            and not isinstance(code, bool)
        ):
            samples.append((key, tree, code == 0))
    if window_runs is not None:
        samples = samples[-window_runs:]
    if not samples:
        return None
    outcomes: dict[tuple[str, str], set[bool]] = {}
    for key, tree, passed in samples:
        outcomes.setdefault((key, tree), set()).add(passed)
    flaky = sum(1 for seen in outcomes.values() if len(seen) > 1)
    return flaky / len(outcomes)


def _guard_denial_rate_metric(
    records: Sequence[Mapping[str, object]],
    *,
    gate: str | None,
    window_runs: int | None,
) -> float | None:
    decisions = [
        decision.lower()
        for rec in records
        if (rec.get("kind") == "guard" or "decision" in rec)
        and _matches_gate(rec, gate)
        and isinstance((decision := rec.get("decision")), str)
    ]
    if window_runs is not None:
        decisions = decisions[-window_runs:]
    if not decisions:
        return None
    denied = sum(1 for item in decisions if item in {"deny", "denied"})
    return denied / len(decisions)


def _generic_numeric_metric(
    records: Sequence[Mapping[str, object]],
    *,
    metric: str,
    gate: str | None,
    window_runs: int | None,
) -> float | None:
    values: list[float] = []
    for rec in records:
        if not _matches_gate(rec, gate):
            continue
        raw = rec.get("value") if rec.get("metric") == metric else rec.get(metric)
        val = _as_finite_float(raw)
        if val is not None:
            values.append(val)
    if window_runs is not None:
        values = values[-window_runs:]
    return values[-1] if values else None


def compute_metric(
    records: Sequence[Mapping[str, object]],
    *,
    metric: str,
    gate: str | None = None,
    window_runs: int | None = None,
) -> float | None:
    if metric in {"gate_p95_seconds", "gate_duration_seconds"}:
        return _gate_duration_metric(records, metric=metric, gate=gate, window_runs=window_runs)
    if metric == "flake_rate":
        return _flake_rate_metric(records, gate=gate, window_runs=window_runs)
    if metric == "guard_denial_rate":
        derived = _guard_denial_rate_metric(records, gate=gate, window_runs=window_runs)
        if derived is not None:
            return derived
    return _generic_numeric_metric(records, metric=metric, gate=gate, window_runs=window_runs)


def evaluate_telemetry(tripwire: Tripwire, records: Sequence[Mapping[str, object]]) -> Evaluation:
    label = f"{tripwire.metric}[{tripwire.gate}]" if tripwire.gate else tripwire.metric
    value = compute_metric(
        records,
        metric=tripwire.metric,
        gate=tripwire.gate,
        window_runs=tripwire.window_runs,
    )
    threshold = tripwire.threshold
    if value is None:
        return Evaluation(
            adr_path=tripwire.adr_path,
            kind="telemetry",
            status="no_data",
            detail=f"{label}: no telemetry data yet",
            metric=tripwire.metric,
            threshold=threshold,
            op=tripwire.op,
            message=tripwire.message,
        )
    tripped = OPS[tripwire.op](value, threshold)
    note = f" ({tripwire.message})" if tripwire.message else ""
    relation = tripwire.op if tripped else f"not {tripwire.op}"
    return Evaluation(
        adr_path=tripwire.adr_path,
        kind="telemetry",
        status="tripped" if tripped else "ok",
        detail=f"{label}={value:.4g} ({relation} {threshold:g}){note}",
        metric=tripwire.metric,
        value=value,
        threshold=threshold,
        op=tripwire.op,
        message=tripwire.message,
    )


def evaluate_command(tripwire: Tripwire, root: Path, *, run_commands: bool = False) -> Evaluation:
    cmd_text = shlex.join(tripwire.command)
    if not run_commands:
        return Evaluation(
            adr_path=tripwire.adr_path,
            kind="command",
            status="skipped",
            detail=f"command `{cmd_text}` skipped (pass --run-commands to execute)",
            message=tripwire.message,
        )
    note = f" ({tripwire.message})" if tripwire.message else ""
    try:
        completed = subprocess.run(
            list(tripwire.command),
            cwd=root,
            capture_output=True,
            text=True,
            check=False,
            timeout=tripwire.timeout,
        )
    except subprocess.TimeoutExpired:
        return Evaluation(
            adr_path=tripwire.adr_path,
            kind="command",
            status="tripped",
            detail=f"command `{cmd_text}` timed out after {tripwire.timeout:g}s{note}",
            message=tripwire.message,
        )
    except OSError as error:
        return Evaluation(
            adr_path=tripwire.adr_path,
            kind="command",
            status="error",
            detail=f"command `{cmd_text}` could not run: {error}{note}",
            message=tripwire.message,
        )
    if completed.returncode != tripwire.expect_exit:
        return Evaluation(
            adr_path=tripwire.adr_path,
            kind="command",
            status="tripped",
            detail=(
                f"command `{cmd_text}` exited {completed.returncode}"
                f" (expected {tripwire.expect_exit}){note}"
            ),
            value=float(completed.returncode),
            threshold=float(tripwire.expect_exit),
            message=tripwire.message,
        )
    return Evaluation(
        adr_path=tripwire.adr_path,
        kind="command",
        status="ok",
        detail=f"command `{cmd_text}` exited {completed.returncode}",
        value=float(completed.returncode),
        threshold=float(tripwire.expect_exit),
        message=tripwire.message,
    )


def evaluate_repo(
    root: Path,
    *,
    run_commands: bool = False,
    telemetry_paths: Sequence[Path] | None = None,
) -> list[Evaluation]:
    entries = load_adr_tripwires(root)
    if not entries:
        return []
    records = load_telemetry_records(root, paths=telemetry_paths)
    results: list[Evaluation] = []
    for entry in entries:
        if isinstance(entry, Evaluation):
            results.append(entry)
        elif entry.kind == "telemetry":
            results.append(evaluate_telemetry(entry, records))
        else:
            results.append(evaluate_command(entry, root, run_commands=run_commands))
    return results


def repeated_gate_failures(
    records: Sequence[Mapping[str, object]],
    *,
    gate: str | None = None,
    threshold: int = REPEAT_FAILURE_THRESHOLD,
) -> list[LoopBreakerPrompt]:
    streaks: dict[str, int] = {}
    for rec in records:
        if "kind" in rec:
            continue
        key, code = rec.get("key"), rec.get("exit")
        if (
            not isinstance(key, str)
            or not key
            or not isinstance(code, int)
            or isinstance(code, bool)
        ):
            continue
        if gate is not None and key != gate:
            continue
        streaks[key] = 0 if code == 0 else streaks.get(key, 0) + 1
    return [
        LoopBreakerPrompt(
            gate=name,
            consecutive_failures=count,
            required_hypotheses=REQUIRED_HYPOTHESES,
            message=(
                f"gate `{name}` failed {count} times in a row: write at least"
                f" {REQUIRED_HYPOTHESES} competing hypotheses and run one discriminating check"
                " before attempting another patch"
            ),
        )
        for name, count in sorted(streaks.items())
        if count >= threshold
    ]


def check_loop_breaker(
    root: Path,
    *,
    gate: str | None = None,
    threshold: int = REPEAT_FAILURE_THRESHOLD,
) -> list[LoopBreakerPrompt]:
    records = list(runrecord.read(root / runrecord.TIMING))
    return repeated_gate_failures(records, gate=gate, threshold=threshold)


def render_evaluations_text(evaluations: Sequence[Evaluation]) -> str:
    tripped = sum(item.status == "tripped" for item in evaluations)
    errors = sum(item.status == "error" for item in evaluations)
    ok = sum(item.status == "ok" for item in evaluations)
    skipped = sum(item.status == "skipped" for item in evaluations)
    no_data = sum(item.status == "no_data" for item in evaluations)
    verdict = "red" if tripped or errors else "green"
    lines = [
        (
            f"adr-tripwires: {verdict} ({tripped} tripped, {errors} error(s), {ok} ok,"
            f" {skipped} skipped, {no_data} no-data)"
        )
    ]
    for item in evaluations:
        tag = "refuted" if item.status == "tripped" else item.status
        lines.append(f"  - [{tag}] {item.adr_path}: {item.detail}")
    return "\n".join(lines) + "\n"


def render_loop_breaker_text(prompts: Sequence[LoopBreakerPrompt]) -> str:
    if not prompts:
        return "loop-breaker: green (no gate failed twice in a row)\n"
    lines = [f"loop-breaker: stop ({len(prompts)} gate(s) failed repeatedly)"]
    lines.extend(f"  - {item.message}" for item in prompts)
    return "\n".join(lines) + "\n"


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="adr_tripwires.py",
        description="Evaluate executable ADR tripwires and the two-fail loop-breaker.",
    )
    parser.add_argument("--root", default=".")
    parser.add_argument("--run-commands", action="store_true")
    parser.add_argument("--check-loop-breaker", action="store_true")
    parser.add_argument("--gate", default=None)
    parser.add_argument("--json", action="store_true", dest="as_json")
    return parser


def main(argv: list[str]) -> int:
    options = _build_parser().parse_args(argv[1:])
    root = Path(options.root).resolve()
    if options.check_loop_breaker:
        prompts = check_loop_breaker(root, gate=options.gate)
        if options.as_json:
            payload = {
                "triggered": bool(prompts),
                "prompts": [item.as_dict() for item in prompts],
            }
            print(json.dumps(payload, indent=2))
        else:
            print(render_loop_breaker_text(prompts), end="")
        return 1 if prompts else 0
    evaluations = evaluate_repo(root, run_commands=options.run_commands)
    failed = any(item.status in {"tripped", "error"} for item in evaluations)
    if options.as_json:
        payload = {
            "verdict": "red" if failed else "green",
            "evaluations": [item.as_dict() for item in evaluations],
        }
        print(json.dumps(payload, indent=2))
    else:
        print(render_evaluations_text(evaluations), end="")
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
