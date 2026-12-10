#!/usr/bin/env python3
from __future__ import annotations

import argparse
import json
import sys
import tomllib
from collections.abc import Mapping
from dataclasses import asdict, dataclass
from pathlib import Path

import dispute
import feature_preflight as preflight
import gatelib
import owed
import plugin_pin
import queue_notes
import route

PLUGIN_ROOT = Path(__file__).resolve().parents[1]


@dataclass(frozen=True, slots=True)
class RepoStatus:
    root: str
    mode: str
    branch: str
    default_branch: str
    dirty: bool
    forge: bool
    pr_status: str
    ci_status: str
    owed_count: int
    owed_problems: int
    upgrade_available: bool
    pinned_version: str
    plugin_version: str
    open_disputes: int
    dispute_ids: tuple[str, ...]
    loop_seconds: float | None
    gate_ceilings: int
    change_size_summary: str
    ready_tickets: int
    ticket_source: str
    quarantined_tickets: int

    def as_dict(self) -> dict[str, object]:
        data = asdict(self)
        data["dispute_ids"] = list(self.dispute_ids)
        return data


def detect_mode(root: Path, *, is_git: bool) -> str:
    if not is_git:
        return "safety (not a git repo)"
    if not route.names_method(root):
        return "safety"
    if not (root / gatelib.BINDING).is_file():
        return "initializing"
    return "method"


def _parse_json_list(raw: str | None) -> list[dict[str, object]] | None:
    if raw is None:
        return None
    try:
        parsed: object = json.loads(raw)
    except ValueError:
        return None
    if not isinstance(parsed, list):
        return None
    return [item for item in parsed if isinstance(item, dict)]


def _summarize_pr(branch: str, gh: preflight.Runner | None, *, forge: bool) -> str:
    if not forge:
        return "no forge"
    if not branch or branch in ("(detached)", "(unborn)"):
        return "none"
    if gh is None:
        return "offline"
    items = _parse_json_list(
        gh(["pr", "list", "--head", branch, "--state", "open", "--json", "number,url,isDraft"])
    )
    if items is None:
        return "unavailable"
    if not items:
        return "none"
    first = items[0]
    number = first.get("number")
    draft = " (draft)" if first.get("isDraft") is True else ""
    url = first.get("url")
    label = f"#{number}" if isinstance(number, int) and not isinstance(number, bool) else "open"
    return f"{label}{draft} {url}".strip() if isinstance(url, str) and url else f"{label}{draft}"


def _summarize_ci(branch: str, gh: preflight.Runner | None, *, forge: bool) -> str:
    if not forge:
        return "no forge"
    if not branch or branch in ("(detached)", "(unborn)"):
        return "none"
    if gh is None:
        return "offline"
    runs = _parse_json_list(
        gh(
            [
                "run",
                "list",
                "--branch",
                branch,
                "--limit",
                "5",
                "--json",
                "workflowName,status,conclusion",
            ]
        )
    )
    if runs is None:
        return "unavailable"
    if not runs:
        return "no runs"
    pending = sum(run.get("status") != "completed" for run in runs)
    failed = sum(
        run.get("status") == "completed"
        and run.get("conclusion") not in ("success", "skipped", "neutral")
        for run in runs
    )
    if failed:
        result = f"red ({failed} failed, {pending} running)"
    elif pending:
        result = f"running ({pending} in progress)"
    else:
        result = f"green ({len(runs)} recent)"
    return result


def _positive_number(value: object) -> float | None:
    if isinstance(value, (int, float)) and not isinstance(value, bool):
        return float(value)
    return None


def _summarize_thresholds(root: Path) -> tuple[float | None, int, str]:
    text = gatelib.read_text(root / gatelib.THRESHOLDS)
    if not text:
        return None, 0, "unset"
    try:
        data = tomllib.loads(text)
    except tomllib.TOMLDecodeError:
        return None, 0, "invalid toml"
    ceilings = data.get("ceilings")
    loop_seconds: float | None = None
    gate_count = 0
    if isinstance(ceilings, dict):
        loop = ceilings.get("loop")
        if isinstance(loop, dict):
            loop_seconds = _positive_number(loop.get("seconds"))
        seconds = ceilings.get("seconds")
        if isinstance(seconds, dict):
            gate_count = sum(_positive_number(val) is not None for val in seconds.values())
    size_summary = _change_size_summary(data.get("change_size"))
    return loop_seconds, gate_count, size_summary


def _change_size_summary(raw: object) -> str:
    if not isinstance(raw, Mapping):
        return "default"
    parts: list[str] = []
    lines = _positive_number(raw.get("product_lines"))
    lines_hard = _positive_number(raw.get("product_lines_hard"))
    if lines is not None:
        parts.append(
            f"{int(lines)}/{int(lines_hard)} lines"
            if lines_hard is not None
            else f"{int(lines)} lines"
        )
    files = _positive_number(raw.get("product_files"))
    files_hard = _positive_number(raw.get("product_files_hard"))
    if files is not None:
        parts.append(
            f"{int(files)}/{int(files_hard)} files"
            if files_hard is not None
            else f"{int(files)} files"
        )
    return ", ".join(parts) if parts else "default"


def collect(
    root: Path,
    *,
    plugin: Path = PLUGIN_ROOT,
    gh: preflight.Runner | None = None,
) -> RepoStatus:
    checkout = route.observe(root)
    is_git = checkout is not None
    branch = checkout.branch if checkout and checkout.branch else ("(detached)" if is_git else "")
    default_branch = checkout.default_branch if checkout else ""
    dirty = checkout.dirty if checkout else False
    forge = checkout.forge if checkout else False
    mode = detect_mode(root, is_git=is_git)
    pr_status = _summarize_pr(branch, gh, forge=forge)
    ci_status = _summarize_ci(branch, gh, forge=forge)
    ledger = owed.read(root)
    pin = plugin_pin.pinned(gatelib.read_text(root / gatelib.BINDING))
    upgrade_available = (
        pin is not None and plugin_pin.relation(pin, plugin) is plugin_pin.Relation.NEWER
    )
    pinned_ver = pin.version if pin is not None else "none"
    plugin_ver = plugin_pin.version_of(plugin) or "unknown"
    open_list = dispute.list_disputes(root, status="open")
    loop_seconds, gate_count, size_summary = _summarize_thresholds(root)
    ready_list, is_local = route.agent_ready(root, gh)
    quarantine = queue_notes.read_quarantine(root)
    return RepoStatus(
        root=str(root),
        mode=mode,
        branch=branch or "none",
        default_branch=default_branch or "none",
        dirty=dirty,
        forge=forge,
        pr_status=pr_status,
        ci_status=ci_status,
        owed_count=len(ledger.entries),
        owed_problems=len(ledger.problems),
        upgrade_available=upgrade_available,
        pinned_version=pinned_ver,
        plugin_version=plugin_ver,
        open_disputes=len(open_list),
        dispute_ids=tuple(item.dispute_id for item in open_list),
        loop_seconds=loop_seconds,
        gate_ceilings=gate_count,
        change_size_summary=size_summary,
        ready_tickets=len(ready_list),
        ticket_source="local" if is_local else "tracker",
        quarantined_tickets=len(quarantine),
    )


def render_text(info: RepoStatus) -> str:
    dirty_tag = " (dirty)" if info.dirty else ""
    upgrade_tag = (
        f" | upgrade available: {info.pinned_version} -> {info.plugin_version}"
        if info.upgrade_available
        else f" | pin: {info.pinned_version}"
    )
    disputes_tag = (
        f"{info.open_disputes} open ({', '.join(info.dispute_ids)})"
        if info.open_disputes
        else "0 open"
    )
    loop_tag = f"{info.loop_seconds:g}s" if info.loop_seconds is not None else "unset"
    owed_tag = (
        f"{info.owed_count} owed ({info.owed_problems} ledger error(s))"
        if info.owed_problems
        else f"{info.owed_count} owed"
    )
    head = (
        f"ratchet-status: {info.mode} | branch: {info.branch}{dirty_tag}"
        f" (default: {info.default_branch})"
    )
    ceilings_line = (
        f"  ceilings:   loop={loop_tag} | gates={info.gate_ceilings}"
        f" | size={info.change_size_summary}"
    )
    queue_line = (
        f"  queue:      {info.ready_tickets} ready ({info.ticket_source})"
        f" | {info.quarantined_tickets} quarantined"
    )
    lines = [
        head,
        f"  pr/ci:      pr={info.pr_status} | ci={info.ci_status}",
        f"  owed:       {owed_tag}{upgrade_tag}",
        f"  disputes:   {disputes_tag}",
        ceilings_line,
        queue_line,
    ]
    return "\n".join(lines) + "\n"


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(
        prog="status.py",
        description="Display a compact Ratchet repository dashboard.",
    )
    parser.add_argument("--root", default=".")
    parser.add_argument("--plugin", default=str(PLUGIN_ROOT))
    parser.add_argument("--offline", action="store_true")
    parser.add_argument("--json", action="store_true", dest="as_json")
    options = parser.parse_args(argv[1:])
    root = Path(options.root).resolve()
    plugin = Path(options.plugin).resolve()
    gh: preflight.Runner | None = (
        None if options.offline else lambda args: preflight.run_gh(args, cwd=root)
    )
    info = collect(root, plugin=plugin, gh=gh)
    if options.as_json:
        print(json.dumps(info.as_dict(), indent=2))
    else:
        print(render_text(info), end="")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
