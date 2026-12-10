#!/usr/bin/env python3
from __future__ import annotations

import argparse
import json
import math
import os
import shlex
import subprocess
import sys
import time
import tomllib
from collections import Counter
from datetime import UTC, datetime
from pathlib import Path
from typing import TYPE_CHECKING, cast

import ratchet_bin
import telemetry_sink

if TYPE_CHECKING:
    from collections.abc import Callable, Mapping, Sequence

    SshRunner = Callable[[list[str]], tuple[int, str, str]]

TELEMETRY_SCHEMA_VERSION = 1
EVENTS_FILENAME = "events.jsonl"
FLEET_CONFIG_FILENAME = "fleet.toml"
PRUNE_CANDIDATE_SECONDS = 30.0
SECONDS_PER_DAY = 86_400
SECONDS_PER_WEEK = 604_800.0
MAX_SCAN_DEPTH = 3
SLOW_GATE_THRESHOLD_S = 30.0
SKIP_DIRS = frozenset({".git", "node_modules", "target", ".venv", "__pycache__", ".ratchet"})
LOCK_NAMES = frozenset({"lock", "in_use", ".in_use", "session"})
LOCK_EXTS = frozenset({".lock", ".pid", ".session"})
GUARD_ACTION_MAP = {
    "allow": "allow",
    "allowed": "allow",
    "accepted": "allow",
    "deny": "deny",
    "denied": "deny",
    "block": "deny",
    "declined": "deny",
    "ask": "ask",
    "prompt": "ask",
}
MERGE_MODE_MAP = {
    "agent": "agent",
    "agent-merge-ready": "agent",
    "owner": "owner",
    "owner-merge-ready": "owner",
    "wait": "wait",
}


class TelemetryFleetError(ValueError):
    pass


def default_telemetry_dir() -> Path:
    return telemetry_sink.default_telemetry_dir()


def _ratchet_home_subpath(env_key: str, subpath: str) -> Path:
    override = os.environ.get(env_key, "").strip()
    if override:
        return Path(override)
    return Path.home() / ".ratchet" / subpath


def default_fleet_config_path() -> Path:
    return _ratchet_home_subpath("RATCHET_FLEET_CONFIG", FLEET_CONFIG_FILENAME)


def default_versions_dir() -> Path:
    return _ratchet_home_subpath("RATCHET_VERSIONS_DIR", "versions")


def parse_timestamp(raw: object) -> int | None:
    if isinstance(raw, bool):
        return None
    if isinstance(raw, int):
        return raw if raw >= 0 else None
    if not isinstance(raw, str):
        return None
    cleaned = raw.strip()
    if cleaned.isdigit():
        return int(cleaned)
    iso = cleaned[:-1] + "+00:00" if cleaned.endswith("Z") else cleaned
    try:
        parsed = datetime.fromisoformat(iso)
    except ValueError:
        return None
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=UTC)
    epoch = int(parsed.timestamp())
    return epoch if epoch >= 0 else None


def _req_str(mapping: Mapping[str, object], key: str) -> str:
    raw = mapping.get(key)
    if not isinstance(raw, str) or not raw.strip():
        msg = f"missing non-empty '{key}'"
        raise TelemetryFleetError(msg)
    return raw.strip()


def _opt_str(mapping: Mapping[str, object], key: str) -> str:
    raw = mapping.get(key)
    return raw if isinstance(raw, str) else ""


def _non_neg_float(
    mapping: Mapping[str, object], key: str, *, default: float | None = None
) -> float:
    raw = mapping.get(key)
    if raw is None:
        if default is not None:
            return default
        msg = f"missing numeric field '{key}'"
        raise TelemetryFleetError(msg)
    if isinstance(raw, bool) or not isinstance(raw, int | float):
        msg = f"'{key}' must be a number"
        raise TelemetryFleetError(msg)
    val = float(raw)
    if not math.isfinite(val) or val < 0.0:
        msg = f"'{key}' must be finite and non-negative"
        raise TelemetryFleetError(msg)
    return val


def _parse_gate_run(data: Mapping[str, object], repo: str) -> dict[str, object]:
    gate = _req_str(data, "gate")
    status = _req_str(data, "status")
    duration_s = _non_neg_float(data, "duration_s")
    raw_cache = data.get("cache_hit")
    if raw_cache is not None and not isinstance(raw_cache, bool):
        msg = "'cache_hit' must be boolean"
        raise TelemetryFleetError(msg)
    raw_caught = data.get("caught_defect")
    if raw_caught is None:
        caught_defect = status in {"fail", "failed"}
    elif isinstance(raw_caught, bool):
        caught_defect = raw_caught
    else:
        msg = "'caught_defect' must be boolean"
        raise TelemetryFleetError(msg)
    return {
        "repo": repo,
        "branch": _opt_str(data, "branch"),
        "gate": gate,
        "tier": _opt_str(data, "tier"),
        "status": status,
        "duration_s": duration_s,
        "cache_hit": raw_cache,
        "caught_defect": caught_defect,
    }


def _parse_guard_decision(data: Mapping[str, object], repo: str) -> dict[str, object]:
    action_raw = _req_str(data, "action")
    action = GUARD_ACTION_MAP.get(action_raw.lower())
    if action is None:
        msg = f"invalid guard action '{action_raw}'"
        raise TelemetryFleetError(msg)
    raw_latency = data.get("latency_ms", 0)
    if raw_latency is None:
        raw_latency = 0
    if isinstance(raw_latency, bool) or not isinstance(raw_latency, int) or raw_latency < 0:
        msg = "'latency_ms' must be a non-negative integer"
        raise TelemetryFleetError(msg)
    return {
        "repo": repo,
        "rule": _req_str(data, "rule"),
        "action": action,
        "latency_ms": raw_latency,
    }


def _parse_merge_verdict(data: Mapping[str, object], repo: str) -> dict[str, object]:
    mode_raw = _req_str(data, "merge_mode")
    merge_mode = MERGE_MODE_MAP.get(mode_raw.lower())
    if merge_mode is None:
        msg = f"invalid merge_mode '{mode_raw}'"
        raise TelemetryFleetError(msg)
    raw_pr = data.get("pr")
    if isinstance(raw_pr, str) and raw_pr.strip():
        pr_str = raw_pr.strip()
    elif isinstance(raw_pr, int) and not isinstance(raw_pr, bool) and raw_pr >= 0:
        pr_str = str(raw_pr)
    else:
        msg = "missing non-empty 'pr'"
        raise TelemetryFleetError(msg)
    return {
        "repo": repo,
        "pr": pr_str,
        "merge_mode": merge_mode,
        "cycle_time_s": _non_neg_float(data, "cycle_time_s", default=0.0),
    }


def _parse_bite_run(data: Mapping[str, object], repo: str) -> dict[str, object]:
    passed = data.get("passed")
    if not isinstance(passed, bool):
        msg = "'passed' must be boolean"
        raise TelemetryFleetError(msg)
    return {
        "repo": repo,
        "gate": _req_str(data, "gate"),
        "bite": _req_str(data, "bite"),
        "passed": passed,
        "duration_s": _non_neg_float(data, "duration_s", default=0.0),
    }


def _parse_flake_event(data: Mapping[str, object], repo: str) -> dict[str, object]:
    return {
        "repo": repo,
        "gate": _req_str(data, "gate"),
        "test_name": _req_str(data, "test_name"),
    }


def _parse_formal_run(data: Mapping[str, object], repo: str) -> dict[str, object]:
    passed = data.get("passed")
    if not isinstance(passed, bool):
        msg = "'passed' must be boolean"
        raise TelemetryFleetError(msg)
    raw_states = data.get("states_explored", 0)
    if raw_states is None:
        raw_states = 0
    if isinstance(raw_states, bool) or not isinstance(raw_states, int) or raw_states < 0:
        msg = "'states_explored' must be a non-negative integer"
        raise TelemetryFleetError(msg)
    raw_cached = data.get("cached", False)
    if raw_cached is None:
        raw_cached = False
    if not isinstance(raw_cached, bool):
        msg = "'cached' must be boolean"
        raise TelemetryFleetError(msg)
    return {
        "repo": repo,
        "model": _req_str(data, "model"),
        "backend": _opt_str(data, "backend"),
        "passed": passed,
        "states_explored": raw_states,
        "cached": raw_cached,
        "duration_s": _non_neg_float(data, "duration_s", default=0.0),
    }


EVENT_PARSERS: dict[str, Callable[[Mapping[str, object], str], dict[str, object]]] = {
    "gate_run": _parse_gate_run,
    "bite_run": _parse_bite_run,
    "guard_decision": _parse_guard_decision,
    "merge_verdict": _parse_merge_verdict,
    "flake_event": _parse_flake_event,
    "formal_run": _parse_formal_run,
}


def _parse_event_header(data: Mapping[str, object], default_ts: int | None) -> tuple[int, str, str]:
    version = data.get("version", TELEMETRY_SCHEMA_VERSION)
    if version is None:
        version = TELEMETRY_SCHEMA_VERSION
    if version != TELEMETRY_SCHEMA_VERSION or isinstance(version, bool):
        msg = f"unsupported version {version!r}"
        raise TelemetryFleetError(msg)
    raw_ts = data.get("ts")
    if raw_ts is None:
        ts = int(time.time()) if default_ts is None else default_ts
    else:
        parsed_ts = parse_timestamp(raw_ts)
        if parsed_ts is None:
            msg = f"invalid ts {raw_ts!r}"
            raise TelemetryFleetError(msg)
        ts = parsed_ts
    return ts, _req_str(data, "kind"), _req_str(data, "repo")


def parse_event(raw: str, *, default_ts: int | None = None) -> dict[str, object]:
    try:
        data = json.loads(raw)
    except json.JSONDecodeError as exc:
        msg = f"invalid telemetry JSON: {exc}"
        raise TelemetryFleetError(msg) from exc
    if not isinstance(data, dict):
        msg = "event must be a JSON object"
        raise TelemetryFleetError(msg)
    ts, kind, repo = _parse_event_header(data, default_ts)
    parser = EVENT_PARSERS.get(kind)
    if parser is None:
        msg = f"unknown event kind '{kind}'"
        raise TelemetryFleetError(msg)
    return {"version": TELEMETRY_SCHEMA_VERSION, "ts": ts, "kind": kind, **parser(data, repo)}


def append_event(telemetry_dir: Path, event: Mapping[str, object]) -> Path:
    return telemetry_sink.record_event(event, telemetry_dir=telemetry_dir)


def read_events(telemetry_dir: Path) -> list[dict[str, object]]:
    path = telemetry_dir / EVENTS_FILENAME
    try:
        text = path.read_text(encoding="utf-8")
    except OSError:
        return []
    out: list[dict[str, object]] = []
    for line in text.splitlines():
        stripped = line.strip()
        if not stripped:
            continue
        try:
            out.append(parse_event(stripped, default_ts=0))
        except TelemetryFleetError:
            continue
    return out


def _ingest_timing_jsonl(path: Path, repo_name: str) -> list[dict[str, object]]:
    try:
        text = path.read_text(encoding="utf-8")
    except OSError:
        return []
    out: list[dict[str, object]] = []
    for line in text.splitlines():
        stripped = line.strip()
        if not stripped:
            continue
        try:
            rec = json.loads(stripped)
        except json.JSONDecodeError:
            continue
        if not isinstance(rec, dict):
            continue
        ts = parse_timestamp(rec.get("at")) or 0
        if rec.get("kind") == "fault":
            gate = rec.get("gate")
            bite = rec.get("bite")
            if not isinstance(gate, str) or not isinstance(bite, str):
                continue
            raw_sec = rec.get("seconds", 0.0)
            dur = (
                float(raw_sec)
                if isinstance(raw_sec, int | float)
                and not isinstance(raw_sec, bool)
                and raw_sec >= 0
                else 0.0
            )
            out.append(
                {
                    "version": TELEMETRY_SCHEMA_VERSION,
                    "ts": ts,
                    "kind": "bite_run",
                    "repo": repo_name,
                    "gate": gate,
                    "bite": bite,
                    "passed": True,
                    "duration_s": dur,
                }
            )
            continue
        key = rec.get("key")
        sec = rec.get("seconds")
        if (
            not isinstance(key, str)
            or not key
            or isinstance(sec, bool)
            or not isinstance(sec, int | float)
            or not math.isfinite(float(sec))
            or float(sec) < 0
        ):
            continue
        raw_exit = rec.get("exit", 0)
        exit_code = raw_exit if isinstance(raw_exit, int) and not isinstance(raw_exit, bool) else 0
        raw_status = rec.get("status")
        status = (
            raw_status
            if isinstance(raw_status, str) and raw_status
            else ("pass" if exit_code == 0 else "fail")
        )
        raw_cache = rec.get("cache_hit")
        cache_hit = raw_cache if isinstance(raw_cache, bool) else None
        out.append(
            {
                "version": TELEMETRY_SCHEMA_VERSION,
                "ts": ts,
                "kind": "gate_run",
                "repo": repo_name,
                "branch": _opt_str(rec, "branch"),
                "gate": key,
                "tier": _opt_str(rec, "tier"),
                "status": status,
                "duration_s": float(sec),
                "cache_hit": cache_hit,
                "caught_defect": status in {"fail", "failed"} or exit_code != 0,
            }
        )
    return out


def _ingest_events_tsv(path: Path, repo_name: str) -> list[dict[str, object]]:
    try:
        text = path.read_text(encoding="utf-8")
    except OSError:
        return []
    out: list[dict[str, object]] = []
    for line in text.splitlines():
        stripped = line.strip()
        if not stripped:
            continue
        cols = stripped.split("\t")
        if len(cols) < 4 or cols[0].lower() == "date":  # noqa: PLR2004 # -- 4 TSV columns
            continue
        ts = parse_timestamp(cols[0]) or 0
        ev_kind, sign, status = cols[1].strip(), cols[2].strip(), cols[3].strip()
        if ev_kind == "flake":
            event: dict[str, object] = {
                "kind": "flake_event",
                "gate": sign,
                "test_name": status,
            }
        elif ev_kind == "guard":
            event = {
                "kind": "guard_decision",
                "rule": sign,
                "action": GUARD_ACTION_MAP.get(status.lower(), "deny"),
                "latency_ms": 0,
            }
        elif ev_kind == "merge":
            event = {
                "kind": "merge_verdict",
                "pr": sign,
                "merge_mode": MERGE_MODE_MAP.get(status.lower(), "owner"),
                "cycle_time_s": 0.0,
            }
        else:
            event = {
                "kind": "guard_decision",
                "rule": f"{ev_kind}:{sign}",
                "action": GUARD_ACTION_MAP.get(status.lower(), "allow"),
                "latency_ms": 0,
            }
        out.append({"version": TELEMETRY_SCHEMA_VERSION, "ts": ts, "repo": repo_name, **event})
    return out


def _ingest_formal_cache(path: Path, repo_name: str) -> list[dict[str, object]]:
    try:
        raw = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return []
    entries = raw.get("entries") if isinstance(raw, dict) else None
    if not isinstance(entries, dict):
        return []
    out: list[dict[str, object]] = []
    for rec in entries.values():
        if not isinstance(rec, dict):
            continue
        model = rec.get("name")
        if not isinstance(model, str) or not model.strip():
            continue
        raw_states = rec.get("states_explored", 0)
        states = (
            raw_states if isinstance(raw_states, int) and not isinstance(raw_states, bool) else 0
        )
        out.append(
            {
                "version": TELEMETRY_SCHEMA_VERSION,
                "ts": 0,
                "kind": "formal_run",
                "repo": repo_name,
                "model": model.strip(),
                "backend": _opt_str(rec, "backend"),
                "passed": bool(rec.get("passed", False)),
                "states_explored": max(states, 0),
                "cached": True,
                "duration_s": 0.0,
            }
        )
    return out


def ingest_repo_local(repo_root: Path, repo_name: str) -> list[dict[str, object]]:
    return [
        *_ingest_timing_jsonl(repo_root / ".ratchet" / "timing.jsonl", repo_name),
        *_ingest_events_tsv(repo_root / ".ratchet" / "events.tsv", repo_name),
        *_ingest_formal_cache(repo_root / ".ratchet" / "formal-cache.json", repo_name),
    ]


def _round_metric(value: float) -> float:
    return round(value, 4)


def _gate_bucket(gate_agg: dict[str, dict[str, object]], gate: str) -> dict[str, object]:
    return gate_agg.setdefault(
        gate,
        {"runs": 0, "failed_runs": 0, "bite_catches": 0, "total_dur": 0.0, "durations": []},
    )


def _observe_gate_run(
    ev: Mapping[str, object],
    counts: dict[str, int],
    gate_agg: dict[str, dict[str, object]],
) -> None:
    counts["gate_runs"] += 1
    hit = ev.get("cache_hit")
    if isinstance(hit, bool):
        counts["cache_measured"] += 1
        if hit:
            counts["cache_hits"] += 1
    bucket = _gate_bucket(gate_agg, str(ev.get("gate", "")))
    bucket["runs"] = int(str(bucket["runs"])) + 1
    if ev.get("caught_defect") is True:
        bucket["failed_runs"] = int(str(bucket["failed_runs"])) + 1
    dur = ev.get("duration_s", 0.0)
    dur_f = float(dur) if isinstance(dur, int | float) else 0.0
    bucket["total_dur"] = float(str(bucket["total_dur"])) + dur_f
    cast("list[float]", bucket["durations"]).append(dur_f)


def _observe_event(
    ev: Mapping[str, object],
    *,
    counts: dict[str, int],
    friction: Counter[str],
    gate_agg: dict[str, dict[str, object]],
    formal_models: dict[str, bool],
) -> float:
    kind = ev.get("kind")
    if kind == "gate_run":
        _observe_gate_run(ev, counts, gate_agg)
    elif kind == "bite_run":
        counts["bite_runs"] += 1
        if ev.get("passed") is True:
            bucket = _gate_bucket(gate_agg, str(ev.get("gate", "")))
            bucket["bite_catches"] = int(str(bucket["bite_catches"])) + 1
    elif kind == "guard_decision":
        counts["guard_decisions"] += 1
        if ev.get("action") == "deny":
            counts["denied_guards"] += 1
            friction[str(ev.get("rule", ""))] += 1
    elif kind == "merge_verdict":
        return _observe_merge(ev, counts)
    elif kind == "flake_event":
        counts["flakes"] += 1
    elif kind == "formal_run":
        _observe_formal(ev, counts, formal_models)
    return 0.0


def _observe_formal(
    ev: Mapping[str, object], counts: dict[str, int], formal_models: dict[str, bool]
) -> None:
    model = str(ev.get("model", ""))
    formal_models[model] = bool(ev.get("passed", False))
    states = ev.get("states_explored", 0)
    if isinstance(states, int) and not isinstance(states, bool):
        counts["formal_states"] += max(states, 0)
    if ev.get("cached") is True:
        counts["formal_cached"] += 1


def _observe_merge(ev: Mapping[str, object], counts: dict[str, int]) -> float:
    counts["merge_verdicts"] += 1
    mode = ev.get("merge_mode")
    if mode == "agent":
        counts["agent_merges"] += 1
    elif mode == "owner":
        counts["owner_merges"] += 1
    else:
        counts["wait_verdicts"] += 1
    cycle = ev.get("cycle_time_s", 0.0)
    if mode != "wait" and isinstance(cycle, int | float) and float(cycle) > 0.0:
        counts["green_cycles"] += 1
        return float(cycle)
    return 0.0


def _compute_p95(durations: Sequence[float]) -> float:
    if not durations:
        return 0.0
    ordered = sorted(durations)
    n = len(ordered)
    idx = min(max(((n * 95 + 99) // 100) - 1, 0), n - 1)
    return ordered[idx]


def _build_efficiency_rows(gate_agg: Mapping[str, dict[str, object]]) -> list[dict[str, object]]:
    efficiency: list[dict[str, object]] = []
    for gate, bucket in gate_agg.items():
        runs_i = int(str(bucket["runs"]))
        failed_i = int(str(bucket["failed_runs"]))
        bites_i = int(str(bucket["bite_catches"]))
        catches_i = failed_i + bites_i
        total_dur = float(str(bucket["total_dur"]))
        mean_dur = total_dur / runs_i if runs_i > 0 else 0.0
        p95_dur = _compute_p95(cast("list[float]", bucket["durations"]))
        dph = catches_i / (total_dur / 3600.0) if total_dur > 0.0 else 0.0
        prune = catches_i == 0 and total_dur >= PRUNE_CANDIDATE_SECONDS
        rec = (
            f"prune or demote to tier 2 (0 catches across {runs_i} runs, "
            f"{total_dur:.1f}s total, p95={p95_dur:.1f}s)"
            if prune
            else "keep"
        )
        efficiency.append(
            {
                "gate": gate,
                "runs": runs_i,
                "failed_runs": failed_i,
                "bite_catches": bites_i,
                "defects_caught": catches_i,
                "total_duration_s": _round_metric(total_dur),
                "mean_duration_s": _round_metric(mean_dur),
                "p95_duration_s": _round_metric(p95_dur),
                "defects_per_hour": _round_metric(dph),
                "prune_candidate": prune,
                "recommendation": rec,
            }
        )
    efficiency.sort(
        key=lambda row: (
            not bool(row["prune_candidate"]),
            -float(str(row["total_duration_s"])),
            str(row["gate"]),
        )
    )
    return efficiency


def _compute_weeks(since_days: int | None, timestamps: Sequence[int]) -> float:
    if since_days is not None:
        return max(since_days / 7.0, 1.0 / 7.0)
    if timestamps:
        return max((max(timestamps) - min(timestamps)) / SECONDS_PER_WEEK, 1.0)
    return 1.0


def compute_stats(
    events: Sequence[Mapping[str, object]],
    *,
    repo: str | None = None,
    since_days: int | None = None,
    now_ts: int | None = None,
) -> dict[str, object]:
    now = int(time.time()) if now_ts is None else now_ts
    cutoff = max(0, now - since_days * SECONDS_PER_DAY) if since_days is not None else None
    counts = dict.fromkeys(
        (
            "total",
            "gate_runs",
            "bite_runs",
            "guard_decisions",
            "merge_verdicts",
            "agent_merges",
            "owner_merges",
            "wait_verdicts",
            "denied_guards",
            "flakes",
            "cache_hits",
            "cache_measured",
            "green_cycles",
            "formal_states",
            "formal_cached",
        ),
        0,
    )
    green_cycle_sum = 0.0
    timestamps: list[int] = []
    friction: Counter[str] = Counter()
    gate_agg: dict[str, dict[str, object]] = {}
    formal_models: dict[str, bool] = {}

    for ev in events:
        if repo is not None and ev.get("repo") != repo:
            continue
        raw_ts = ev.get("ts", 0)
        ts = raw_ts if isinstance(raw_ts, int) and not isinstance(raw_ts, bool) else 0
        if cutoff is not None and ts < cutoff:
            continue
        counts["total"] += 1
        if ts > 0:
            timestamps.append(ts)
        green_cycle_sum += _observe_event(
            ev,
            counts=counts,
            friction=friction,
            gate_agg=gate_agg,
            formal_models=formal_models,
        )

    owner_interrupts_total = counts["owner_merges"] + counts["denied_guards"]
    weeks = _compute_weeks(since_days, timestamps)
    top_friction = [
        {"rule": rule, "count": count}
        for rule, count in sorted(friction.items(), key=lambda kv: (-kv[1], kv[0]))[:10]
    ]
    return {
        "total_events": counts["total"],
        "gate_runs_total": counts["gate_runs"],
        "bite_runs_total": counts["bite_runs"],
        "guard_decisions_total": counts["guard_decisions"],
        "merge_verdicts_total": counts["merge_verdicts"],
        "agent_merges": counts["agent_merges"],
        "owner_merges": counts["owner_merges"],
        "wait_verdicts": counts["wait_verdicts"],
        "owner_interrupts_total": owner_interrupts_total,
        "flake_events": counts["flakes"],
        "autonomy_rate": (
            _round_metric(counts["agent_merges"] / counts["merge_verdicts"])
            if counts["merge_verdicts"] > 0
            else None
        ),
        "owner_interrupts_per_week": _round_metric(owner_interrupts_total / weeks),
        "mean_time_to_green_s": (
            _round_metric(green_cycle_sum / counts["green_cycles"])
            if counts["green_cycles"] > 0
            else None
        ),
        "top_guard_friction": top_friction,
        "cache_hit_ratio": (
            _round_metric(counts["cache_hits"] / counts["cache_measured"])
            if counts["cache_measured"] > 0
            else None
        ),
        "flake_rate": (
            _round_metric(counts["flakes"] / counts["gate_runs"])
            if counts["gate_runs"] > 0
            else None
        ),
        "per_gate_efficiency": _build_efficiency_rows(gate_agg),
        "formal_models_total": len(formal_models),
        "formal_models_passing": sum(1 for ok in formal_models.values() if ok),
        "formal_states_explored": counts["formal_states"],
        "formal_cached_runs": counts["formal_cached"],
    }


def format_stats_text(summary: Mapping[str, object]) -> str:
    def _pct(val: object) -> str:
        return f"{float(val) * 100.0:.1f}%" if isinstance(val, int | float) else "n/a"

    mttg_raw = summary["mean_time_to_green_s"]
    mttg = f"{float(mttg_raw):.2f}s" if isinstance(mttg_raw, int | float) else "n/a"
    lines = [
        f"Ratchet Telemetry Stats (events={summary['total_events']})",
        f"  autonomy_rate:             {_pct(summary['autonomy_rate'])}",
        (
            f"  owner_interrupts_per_week: {float(str(summary['owner_interrupts_per_week'])):.2f} "
            f"(total={summary['owner_interrupts_total']})"
        ),
        f"  mean_time_to_green_s:      {mttg}",
        f"  cache_hit_ratio:           {_pct(summary['cache_hit_ratio'])}",
        (
            f"  flake_rate:                {_pct(summary['flake_rate'])} "
            f"(flakes={summary['flake_events']}, runs={summary['gate_runs_total']})"
        ),
        (
            f"  formal_coverage:           {summary['formal_models_passing']}/"
            f"{summary['formal_models_total']} models passing "
            f"(states={summary['formal_states_explored']}, "
            f"cached={summary['formal_cached_runs']})"
        ),
    ]
    friction = summary["top_guard_friction"]
    if isinstance(friction, list) and friction:
        lines.append("  top_guard_friction:")
        lines.extend(f"    - {item['rule']}: {item['count']}" for item in friction)
    else:
        lines.append("  top_guard_friction:        none")
    gates = summary["per_gate_efficiency"]
    if isinstance(gates, list) and gates:
        lines.append("  per_gate_efficiency:")
        for row in gates:
            flag = f" [prune-candidate: {row['recommendation']}]" if row["prune_candidate"] else ""
            lines.append(
                f"    - {row['gate']}: runs={row['runs']} catches={row['defects_caught']} "
                f"(failed={row['failed_runs']}, bites={row['bite_catches']}) "
                f"total={row['total_duration_s']:.2f}s mean={row['mean_duration_s']:.2f}s "
                f"p95={row['p95_duration_s']:.2f}s{flag}"
            )
    else:
        lines.append("  per_gate_efficiency:       none")
    return "\n".join(lines) + "\n"


def _parse_host_entry(item: object) -> dict[str, object]:
    if not isinstance(item, dict):
        msg = "[[host]] entries must be tables"
        raise TelemetryFleetError(msg)
    alias = item.get("alias") or item.get("name")
    if not isinstance(alias, str) or not alias.strip():
        msg = "[[host]] entry missing alias"
        raise TelemetryFleetError(msg)
    raw_host_roots = item.get("roots", [])
    if not isinstance(raw_host_roots, list) or not all(isinstance(r, str) for r in raw_host_roots):
        msg = f"host '{alias}' roots must be a list of strings"
        raise TelemetryFleetError(msg)
    bin_path = item.get("ratchet_bin")
    return {
        "alias": alias.strip(),
        "roots": list(raw_host_roots),
        "ratchet_bin": bin_path.strip() if isinstance(bin_path, str) and bin_path.strip() else None,
    }


def load_fleet_config(path: Path) -> tuple[list[Path], list[dict[str, object]]]:
    if not path.exists():
        return [], []
    try:
        data = tomllib.loads(path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError) as exc:
        msg = f"invalid fleet config {path}: {exc}"
        raise TelemetryFleetError(msg) from exc
    local_roots: list[Path] = []
    local = data.get("local")
    if isinstance(local, dict) and "roots" in local:
        raw_roots = local["roots"]
        if not isinstance(raw_roots, list) or not all(isinstance(r, str) for r in raw_roots):
            msg = "[local].roots must be a list of strings"
            raise TelemetryFleetError(msg)
        local_roots = [Path(r) for r in raw_roots]
    raw_hosts = data.get("host")
    if raw_hosts is None:
        return local_roots, []
    if not isinstance(raw_hosts, list):
        msg = "[[host]] must be an array of tables"
        raise TelemetryFleetError(msg)
    return local_roots, [_parse_host_entry(item) for item in raw_hosts]


def _is_adopted_repo(path: Path) -> bool:
    return (
        (path / "ratchet.toml").is_file()
        or (path / "docs/process/binding.md").is_file()
        or (path / "guards/manifest.toml").is_file()
    )


def _walk_repos(directory: Path, depth: int, found: set[Path]) -> None:
    if not directory.is_dir():
        return
    if _is_adopted_repo(directory):
        found.add(directory)
        return
    if depth >= MAX_SCAN_DEPTH:
        return
    for child in sorted(directory.iterdir()):
        if child.is_dir() and child.name not in SKIP_DIRS:
            _walk_repos(child, depth + 1, found)


def discover_repos(roots: Sequence[Path]) -> list[Path]:
    found: set[Path] = set()
    for root in roots:
        _walk_repos(root, 0, found)
    return sorted(found)


def _read_branch(repo_root: Path) -> str:
    git_entry = repo_root / ".git"
    head_path = git_entry / "HEAD"
    if git_entry.is_file():
        text = git_entry.read_text(encoding="utf-8", errors="replace").strip()
        if text.startswith("gitdir:"):
            target = Path(text.split(":", 1)[1].strip())
            resolved = target if target.is_absolute() else (repo_root / target)
            head_path = resolved / "HEAD"
    try:
        head = head_path.read_text(encoding="utf-8").strip()
    except OSError:
        return "unknown"
    prefix = "ref: refs/heads/"
    return head[len(prefix) :] if head.startswith(prefix) else "unknown"


def _pin_from_binding(repo_root: Path) -> str | None:
    binding = repo_root / "docs/process/binding.md"
    if not binding.is_file():
        return None
    for line in binding.read_text(encoding="utf-8", errors="replace").splitlines():
        stripped = line.strip()
        if stripped.startswith("- Ratchet plugin:"):
            parts = stripped.removeprefix("- Ratchet plugin:").split()
            if parts:
                return parts[0]
    return None


def _read_name_and_pin(repo_root: Path) -> tuple[str, str | None]:
    name = repo_root.name or "repo"
    pin: str | None = None
    toml_path = repo_root / "ratchet.toml"
    if toml_path.is_file():
        try:
            parsed = tomllib.loads(toml_path.read_text(encoding="utf-8"))
        except (OSError, tomllib.TOMLDecodeError):
            parsed = {}
        project = parsed.get("project")
        if isinstance(project, dict):
            raw_name = project.get("name")
            if isinstance(raw_name, str) and raw_name.strip():
                name = raw_name.strip()
            raw_pin = project.get("pin") or project.get("ratchet_version")
            if isinstance(raw_pin, str) and raw_pin.strip():
                pin = raw_pin.strip()
    return name, pin if pin is not None else _pin_from_binding(repo_root)


def _count_owed(repo_root: Path) -> int:
    owed_path = repo_root / "quality/owed.toml"
    if not owed_path.is_file():
        return 0
    try:
        parsed = tomllib.loads(owed_path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError):
        return 0
    owed_list = parsed.get("owed")
    item_list = parsed.get("item")
    owed_count = len(owed_list) if isinstance(owed_list, list) else 0
    item_count = len(item_list) if isinstance(item_list, list) else 0
    return owed_count + item_count


def _inspect_timing(repo_root: Path) -> tuple[list[str], list[str]]:
    path = repo_root / ".ratchet/timing.jsonl"
    if not path.is_file():
        return [], []
    latest_failed: dict[str, bool] = {}
    slow: set[str] = set()
    for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
        stripped = line.strip()
        if not stripped:
            continue
        try:
            rec = json.loads(stripped)
        except json.JSONDecodeError:
            continue
        if not isinstance(rec, dict):
            continue
        key = rec.get("key")
        if not isinstance(key, str) or not key:
            continue
        status = rec.get("status") if isinstance(rec.get("status"), str) else ""
        raw_exit = rec.get("exit", 0)
        exit_code = raw_exit if isinstance(raw_exit, int) and not isinstance(raw_exit, bool) else 0
        latest_failed[key] = status in {"fail", "failed"} or exit_code != 0
        raw_sec = rec.get("seconds", 0.0)
        seconds = float(raw_sec) if isinstance(raw_sec, int | float) else 0.0
        raw_ceil = rec.get("ceiling")
        over_ceil = isinstance(raw_ceil, int | float) and seconds > float(raw_ceil)
        if status == "over" or over_ceil or seconds >= SLOW_GATE_THRESHOLD_S:
            slow.add(key)
    failed = sorted(gate for gate, is_failed in latest_failed.items() if is_failed)
    return failed, sorted(slow)


def _inspect_locks(repo_root: Path) -> list[str]:
    state = repo_root / ".ratchet"
    if not state.is_dir():
        return []
    locks = []
    for entry in state.iterdir():
        lower = entry.name.lower()
        if lower in LOCK_NAMES or entry.suffix.lower() in LOCK_EXTS:
            locks.append(entry.name)
    return sorted(locks)


def scan_local_repo(
    repo_root: Path, versions_dir: Path, installed_version: str
) -> dict[str, object]:
    name, pinned = _read_name_and_pin(repo_root)
    pin_drift = pinned is not None and pinned != installed_version
    broken_pin_cache = pinned is not None and not (versions_dir / pinned).is_dir()
    owed_count = _count_owed(repo_root)
    failed, slow = _inspect_timing(repo_root)
    locks = _inspect_locks(repo_root)
    healthy = not pin_drift and not broken_pin_cache and owed_count == 0 and not failed
    return {
        "name": name,
        "path": str(repo_root),
        "is_worktree": (repo_root / ".git").is_file(),
        "branch": _read_branch(repo_root),
        "installed_version": installed_version,
        "pinned_version": pinned,
        "pin_drift": pin_drift,
        "broken_pin_cache": broken_pin_cache,
        "owed_count": owed_count,
        "recent_failed_gates": failed,
        "recent_slow_gates": slow,
        "active_locks": locks,
        "healthy": healthy,
    }


def _default_ssh_runner(cmd: list[str]) -> tuple[int, str, str]:
    try:
        proc = subprocess.run(cmd, capture_output=True, text=True, check=False)
    except OSError as exc:
        return 127, "", str(exc)
    return proc.returncode, proc.stdout, proc.stderr


def scan_remote_host(
    host: Mapping[str, object], *, runner: SshRunner | None = None
) -> dict[str, object]:
    alias = str(host["alias"])
    raw_bin = host.get("ratchet_bin")
    bin_cmd = str(raw_bin) if isinstance(raw_bin, str) and raw_bin else "ratchet"
    remote_cmd = f"{bin_cmd} fleet --json"
    raw_roots = host.get("roots")
    if isinstance(raw_roots, list):
        for root in raw_roots:
            remote_cmd += f" --root {shlex.quote(str(root))}"
    ssh_cmd = ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=5", alias, remote_cmd]
    execute = _default_ssh_runner if runner is None else runner
    code, stdout, stderr = execute(ssh_cmd)
    if code != 0:
        detail = stderr.strip() or f"ssh exited with code {code}"
        return {"host": alias, "reachable": False, "error": detail, "repos": []}
    try:
        payload = json.loads(stdout)
    except json.JSONDecodeError as exc:
        return {
            "host": alias,
            "reachable": False,
            "error": f"invalid remote JSON: {exc}",
            "repos": [],
        }
    repos = payload.get("local_repos") if isinstance(payload, dict) else None
    if repos is None and isinstance(payload, dict):
        repos = payload.get("repos")
    if not isinstance(repos, list):
        return {
            "host": alias,
            "reachable": False,
            "error": "remote JSON missing local_repos array",
            "repos": [],
        }
    valid_repos = [r for r in repos if isinstance(r, dict) and "name" in r and "path" in r]
    return {"host": alias, "reachable": True, "error": None, "repos": valid_repos}


def scan_fleet(
    local_roots: Sequence[Path],
    hosts: Sequence[Mapping[str, object]],
    *,
    versions_dir: Path,
    installed_version: str,
    runner: SshRunner | None = None,
) -> dict[str, object]:
    local_repos = [
        scan_local_repo(repo, versions_dir, installed_version)
        for repo in discover_repos(local_roots)
    ]
    remote_hosts = [scan_remote_host(host, runner=runner) for host in hosts]
    remote_repos = [
        repo
        for host in remote_hosts
        for repo in (host["repos"] if isinstance(host["repos"], list) else [])
    ]
    total = len(local_repos) + len(remote_repos)
    unhealthy = sum(1 for r in (*local_repos, *remote_repos) if not r.get("healthy", True))
    unreachable = sum(1 for h in remote_hosts if not h["reachable"])
    return {
        "installed_version": installed_version,
        "local_repos": local_repos,
        "remote_hosts": remote_hosts,
        "total_repos": total,
        "unhealthy_repos": unhealthy,
        "unreachable_hosts": unreachable,
    }


def _format_repo_line(host_label: str, repo: Mapping[str, object]) -> str:
    status = "OK" if repo.get("healthy") else "WARN"
    pin = repo.get("pinned_version") or "unpinned"
    kind = "worktree" if repo.get("is_worktree") else "repo"
    parts = [
        f"  [{status}] host={host_label} {kind}={repo['name']} branch={repo['branch']} pin={pin}"
    ]
    if repo.get("pin_drift"):
        parts.append("pin-drift")
    if repo.get("broken_pin_cache"):
        parts.append("broken-pin-cache")
    owed = repo.get("owed_count", 0)
    if isinstance(owed, int) and owed > 0:
        parts.append(f"owed={owed}")
    failed = repo.get("recent_failed_gates")
    if isinstance(failed, list) and failed:
        parts.append("failed=" + ",".join(str(g) for g in failed))
    slow = repo.get("recent_slow_gates")
    if isinstance(slow, list) and slow:
        parts.append("slow=" + ",".join(str(g) for g in slow))
    locks = repo.get("active_locks")
    if isinstance(locks, list) and locks:
        parts.append("locks=" + ",".join(str(k) for k in locks))
    return " ".join(parts)


def format_fleet_text(report: Mapping[str, object]) -> str:
    lines = [
        (
            f"Ratchet Fleet (installed={report['installed_version']}, "
            f"repos={report['total_repos']}, unhealthy={report['unhealthy_repos']}, "
            f"unreachable_hosts={report['unreachable_hosts']})"
        )
    ]
    locals_list = report["local_repos"]
    if isinstance(locals_list, list) and locals_list:
        lines.extend(_format_repo_line("local", repo) for repo in locals_list)
    else:
        lines.append("  local: no adopted repositories found")
    for host in cast("Sequence[Mapping[str, object]]", report["remote_hosts"]):
        if not host["reachable"]:
            lines.append(f"  [ERR] host={host['host']} error={host['error'] or 'unreachable'}")
        elif not host["repos"]:
            lines.append(f"  [OK]  host={host['host']} no adopted repositories")
        else:
            repos = cast("Sequence[Mapping[str, object]]", host["repos"])
            lines.extend(_format_repo_line(str(host["host"]), r) for r in repos)
    return "\n".join(lines) + "\n"


def _delegate_native(subcommand: str, args: Sequence[str]) -> int | None:
    native = ratchet_bin.resolve_binary(allow_download=False)
    if native is None:
        return None
    proc = subprocess.run(
        [str(native), subcommand, *args], capture_output=True, text=True, check=False
    )
    if proc.stdout:
        sys.stdout.write(proc.stdout)
    if proc.stderr:
        sys.stderr.write(proc.stderr)
    return proc.returncode


def _run_stats(options: argparse.Namespace) -> int:
    telemetry_dir = options.dir if options.dir is not None else default_telemetry_dir()
    if options.record_json is not None:
        event = parse_event(options.record_json)
        dest = append_event(telemetry_dir, event)
        if options.json:
            sys.stdout.write(json.dumps(event, separators=(",", ":")) + "\n")
        else:
            sys.stdout.write(f"recorded {event['kind']} event to {dest}\n")
        return 0
    cwd = Path.cwd()
    events = [
        *read_events(telemetry_dir),
        *ingest_repo_local(cwd, cwd.name or "repo"),
    ]
    summary = compute_stats(events, repo=options.repo, since_days=options.since_days)
    if options.json:
        sys.stdout.write(json.dumps(summary, separators=(",", ":")) + "\n")
    else:
        sys.stdout.write(format_stats_text(summary))
    return 0


def _run_fleet(options: argparse.Namespace, *, runner: SshRunner | None = None) -> int:
    cfg_path = options.config if options.config is not None else default_fleet_config_path()
    file_roots, hosts = load_fleet_config(cfg_path)
    local_roots = options.root or file_roots or [Path.cwd()]
    seen_aliases = {str(h["alias"]) for h in hosts}
    for alias in options.host:
        if alias not in seen_aliases:
            hosts.append({"alias": alias, "roots": [], "ratchet_bin": None})
            seen_aliases.add(alias)
    versions_dir = (
        options.versions_dir if options.versions_dir is not None else default_versions_dir()
    )
    report = scan_fleet(
        local_roots,
        hosts,
        versions_dir=versions_dir,
        installed_version=ratchet_bin.plugin_version(),
        runner=runner,
    )
    if options.json:
        sys.stdout.write(json.dumps(report, separators=(",", ":")) + "\n")
    else:
        sys.stdout.write(format_fleet_text(report))
    return 0


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="fleet.py")
    sub = parser.add_subparsers(dest="command", required=True)
    stats_p = sub.add_parser("stats")
    stats_p.add_argument("--repo", default=None)
    stats_p.add_argument("--dir", type=Path, default=None)
    stats_p.add_argument("--since-days", type=int, default=None)
    stats_p.add_argument("--record-json", default=None)
    stats_p.add_argument("--json", action="store_true")
    stats_p.add_argument("--offline", action="store_true")

    fleet_p = sub.add_parser("fleet")
    fleet_p.add_argument("--root", action="append", type=Path, default=[])
    fleet_p.add_argument("--host", action="append", default=[])
    fleet_p.add_argument("--versions-dir", type=Path, default=None)
    fleet_p.add_argument("--config", type=Path, default=None)
    fleet_p.add_argument("--json", action="store_true")
    fleet_p.add_argument("--offline", action="store_true")
    return parser


def main(argv: Sequence[str] | None = None, *, runner: SshRunner | None = None) -> int:
    raw = list(sys.argv[1:] if argv is None else argv[1:])
    options = _build_parser().parse_args(raw)
    if not options.offline and runner is None:
        native_code = _delegate_native(options.command, raw[1:])
        if native_code is not None:
            return native_code
    try:
        if options.command == "stats":
            return _run_stats(options)
        return _run_fleet(options, runner=runner)
    except (TelemetryFleetError, ValueError, OSError) as exc:
        sys.stderr.write(f"fleet: {exc}\n")
        return 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
