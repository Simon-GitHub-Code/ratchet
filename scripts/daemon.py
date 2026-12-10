#!/usr/bin/env python3
from __future__ import annotations

import argparse
import json
import subprocess
import sys
import tomllib
from pathlib import Path
from typing import TYPE_CHECKING, Any

import ratchet_bin

if TYPE_CHECKING:
    from collections.abc import Sequence

BAR_WIDTH = 20
MAX_DECISIONS = 10
MIN_EVENT_COLS = 4
OVER_PCT = 100.0
WARN_PCT = 80.0


def _load_timings(root: Path) -> dict[str, dict[str, Any]]:
    rows: dict[str, dict[str, Any]] = {}
    path = root / ".ratchet" / "timing.jsonl"
    if not path.is_file():
        return rows
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line:
            continue
        try:
            data = json.loads(line)
        except ValueError:
            continue
        key = data.get("key") if isinstance(data, dict) else None
        if not isinstance(key, str) or not key:
            continue
        seconds = data.get("seconds", 0.0)
        ceiling = data.get("ceiling")
        rows[key] = {
            "name": key,
            "seconds": float(seconds) if isinstance(seconds, (int, float)) else 0.0,
            "status": str(data.get("status", "unknown")),
            "source": "timing.jsonl",
            "ceiling_seconds": float(ceiling) if isinstance(ceiling, (int, float)) else None,
        }
    return rows


def _load_toml(path: Path) -> dict[str, Any]:
    if not path.is_file():
        return {}
    try:
        return tomllib.loads(path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError):
        return {}


def _collect_number_map(mapping: object) -> dict[str, float]:
    if not isinstance(mapping, dict):
        return {}
    return {
        str(key): float(value) for key, value in mapping.items() if isinstance(value, (int, float))
    }


def _load_ceilings(root: Path) -> dict[str, float]:
    out: dict[str, float] = {}
    thresholds = _load_toml(root / "quality" / "thresholds.toml")
    sec_tbl = thresholds.get("ceilings")
    if isinstance(sec_tbl, dict):
        out.update(_collect_number_map(sec_tbl.get("seconds")))
    cfg = _load_toml(root / "ratchet.toml")
    cfg_ceilings = cfg.get("ceilings")
    if isinstance(cfg_ceilings, dict):
        for tier_key, field in (
            ("tier0", "tier0_seconds"),
            ("tier1", "tier1_seconds"),
            ("tier2", "tier2_seconds"),
        ):
            val = cfg_ceilings.get(field)
            if isinstance(val, (int, float)):
                out[tier_key] = float(val)
        out.update(_collect_number_map(cfg_ceilings.get("per_gate")))
    return out


def _load_cache_stats(root: Path) -> dict[str, Any]:
    path = root / ".ratchet" / "daemon-cache.json"
    default = {
        "daemon_running": False,
        "pid": 0,
        "cache_entries": 0,
        "cache_hits": 0,
        "cache_misses": 0,
        "hit_rate": 0.0,
        "prewarmed": 0,
    }
    if not path.is_file():
        return default
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return default
    if not isinstance(data, dict):
        return default
    hits = int(data.get("cache_hits", 0))
    misses = int(data.get("cache_misses", 0))
    total = hits + misses
    entries = data.get("entries", [])
    return {
        "daemon_running": False,
        "pid": 0,
        "cache_entries": len(entries) if isinstance(entries, list) else 0,
        "cache_hits": hits,
        "cache_misses": misses,
        "hit_rate": round(hits / total, 4) if total > 0 else 0.0,
        "prewarmed": int(data.get("prewarmed", 0)),
    }


def _load_owed(root: Path) -> list[dict[str, str]]:
    data = _load_toml(root / "quality" / "owed.toml")
    items = data.get("owed", [])
    if not isinstance(items, list):
        return []
    out: list[dict[str, str]] = []
    for entry in items:
        if not isinstance(entry, dict):
            continue
        out.append(
            {
                "rule": str(entry.get("rule", "")),
                "path": str(entry.get("path", "")),
                "problem": str(entry.get("problem", "")),
                "since": str(entry.get("since", "")),
            }
        )
    return out


def _load_guard_decisions(root: Path) -> list[dict[str, str]]:
    rows: list[dict[str, str]] = []
    tsv = root / ".ratchet" / "events.tsv"
    if tsv.is_file():
        for idx, raw in enumerate(tsv.read_text(encoding="utf-8").splitlines()):
            line = raw.strip()
            if not line:
                continue
            parts = line.split("\t")
            if idx == 0 and parts[0] == "date":
                continue
            if len(parts) >= MIN_EVENT_COLS:
                rows.append(
                    {
                        "timestamp": parts[0],
                        "event": parts[1],
                        "target": parts[2],
                        "decision": parts[3],
                    }
                )
    return rows[-MAX_DECISIONS:]


def collect_offline_snapshot(root: Path) -> dict[str, Any]:
    timings_map = _load_timings(root)
    ceilings_map = _load_ceilings(root)
    for key, row in timings_map.items():
        if row["ceiling_seconds"] is None and key in ceilings_map:
            row["ceiling_seconds"] = ceilings_map[key]
    ceilings: list[dict[str, Any]] = []
    for key in sorted(ceilings_map):
        limit = ceilings_map[key]
        elapsed = timings_map[key]["seconds"] if key in timings_map else 0.0
        pct = (elapsed / limit * 100.0) if limit > 0.0 else 0.0
        status = "OVER" if pct > OVER_PCT else ("WARN" if pct >= WARN_PCT else "OK")
        ceilings.append(
            {
                "name": key,
                "elapsed_seconds": round(elapsed, 3),
                "ceiling_seconds": round(limit, 3),
                "pct_used": round(pct, 1),
                "status": status,
            }
        )
    return {
        "repo": str(root),
        "timings": [timings_map[k] for k in sorted(timings_map)],
        "ceilings": ceilings,
        "cache": _load_cache_stats(root),
        "owed": _load_owed(root),
        "guard_decisions": _load_guard_decisions(root),
    }


def _bar(value: float, max_value: float) -> str:
    ratio = 0.0 if max_value <= 0.0 else min(1.0, max(0.0, value / max_value))
    filled = round(ratio * BAR_WIDTH)
    return "[" + ("#" * filled) + ("." * (BAR_WIDTH - filled)) + "]"


def render_offline_text(snapshot: dict[str, Any], *, ansi: bool = False) -> str:
    def title(label: str) -> str:
        return f"\x1b[1;36m== {label} ==\x1b[0m" if ansi else f"== {label} =="

    lines = [f"Ratchet Dashboard — {snapshot['repo']}", "", title("1. Live Gate Gantt / Timings")]
    timings = snapshot["timings"]
    if not timings:
        lines.append("  (no gate timings recorded)")
    else:
        max_s = max((float(item["seconds"]) for item in timings), default=0.001) or 0.001
        for item in timings:
            bar = _bar(float(item["seconds"]), max_s)
            lines.append(
                f"  {item['name']:<20} {bar} {item['seconds']:>6.2f}s  "
                f"{item['status']:<10} ({item['source']})"
            )

    lines.extend(["", title("2. Ceiling Headroom")])
    ceilings = snapshot["ceilings"]
    if not ceilings:
        lines.append("  (no ceilings configured)")
    else:
        for item in ceilings:
            bar = _bar(float(item["elapsed_seconds"]), float(item["ceiling_seconds"]))
            lines.append(
                f"  {item['name']:<20} {bar} {item['elapsed_seconds']:>6.2f}s / "
                f"{item['ceiling_seconds']:>6.2f}s ({item['pct_used']:>5.1f}%) {item['status']}"
            )

    cache = snapshot["cache"]
    cache_line = (
        f"  daemon: stopped | entries={cache['cache_entries']} hits={cache['cache_hits']} "
        f"misses={cache['cache_misses']} hit_rate={cache['hit_rate'] * 100.0:.1f}% "
        f"prewarmed={cache['prewarmed']}"
    )
    lines.extend(["", title("3. Cache Hit Rates"), cache_line, "", title("4. Active Owed Items")])
    owed = snapshot["owed"]
    if not owed:
        lines.append("  none")
    else:
        lines.extend(
            f"  [{item['rule']}] {item['path']} — {item['problem']} (since {item['since']})"
            for item in owed
        )

    lines.extend(["", title("5. Live Guard Decisions")])
    decisions = snapshot["guard_decisions"]
    if not decisions:
        lines.append("  (no guard decisions recorded)")
    else:
        lines.extend(
            f"  {item['timestamp']}  {item['event']:<10}  {item['target']:<24}  {item['decision']}"
            for item in decisions
        )
    return "\n".join(lines) + "\n"


def _run_offline_tui(args: Sequence[str]) -> int:
    parser = argparse.ArgumentParser(prog="daemon.py tui")
    parser.add_argument("--once", action="store_true")
    parser.add_argument("--json", action="store_true", dest="json_mode")
    parser.add_argument("--no-ansi", action="store_true")
    parser.add_argument("--offline", action="store_true")
    parser.add_argument("--repo", type=Path, default=Path.cwd())
    opts, _unknown = parser.parse_known_args(list(args))
    snap = collect_offline_snapshot(opts.repo.resolve())
    if opts.json_mode:
        sys.stdout.write(json.dumps(snap, sort_keys=True) + "\n")
    else:
        sys.stdout.write(render_offline_text(snap, ansi=not opts.no_ansi))
    return 0


def main(argv: Sequence[str]) -> int:
    args = list(argv[1:])
    if not args or args[0] in ("-h", "--help"):
        sys.stdout.write(
            "usage: daemon.py <daemon|tui> [args...]\n\n"
            "Subcommands:\n"
            "  daemon   Delegate local gate daemon control to the native binary\n"
            "  tui      Render live dashboard (native binary or offline fallback)\n"
        )
        return 0
    subcommand, rest = args[0], args[1:]
    if subcommand not in ("daemon", "tui"):
        sys.stderr.write(f"ratchet-daemon: unknown subcommand '{subcommand}'\n")
        return 2
    force_offline = subcommand == "tui" and "--offline" in rest
    native = None if force_offline else ratchet_bin.resolve_binary(allow_download=False)
    if native is not None:
        return subprocess.run([str(native), subcommand, *rest], check=False).returncode
    if subcommand == "tui":
        return _run_offline_tui(rest)
    sys.stderr.write("ratchet-daemon: native binary unavailable for daemon control\n")
    return 127


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
