#!/usr/bin/env python3
from __future__ import annotations

import argparse
import json
import re
import sys
import tomllib
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING, Literal

import adr_tripwires
import application_types
import conformance
import doctor
import documents
import fleet
import formal as formal_engine
import formal_deep
import formal_model
import gatelib
import hooks_installed
import owed
import plugin_pin
import project_bite
import route
import runrecord
import settings_rules
import triggers
import upgrade

if TYPE_CHECKING:
    from collections.abc import Sequence

Status = Literal["green", "warn", "red"]
DISPUTE_OPEN = re.compile(r"^-\s*Status:\s*open\b", re.IGNORECASE | re.MULTILINE)
NOT_A_TYPE = re.compile(r"^none:\s*not a\b", re.IGNORECASE)
SHARD_KEY = re.compile(r"mutation.*shard|shard.*mutation", re.IGNORECASE)
PATH_TOKEN = re.compile(r"([A-Za-z0-9_./-]+\.(?:md|toml|yml|yaml|json|py|js|ts|sh))")
SARIF_SCHEMA = "https://json.schemastore.org/sarif-2.1.0.json"
SARIF_VERSION = "2.1.0"
MIN_SHARD_SKEW_RATIO = 2.0
MIN_SHARD_SKEW_SPREAD = 15.0

AREAS: dict[str, tuple[str, ...]] = {
    "guards": ("conformance", "hooks", "settings", "incidents", "hook-latency"),
    "bites": ("conformance", "budgets", "runtime-health"),
    "gates": ("gate-efficiency", "budgets", "runtime-health"),
    "speed": ("budgets", "runtime-health", "hook-latency"),
    "ci": ("plugin-pin", "pin-cache", "hooks", "owed", "opt-ins", "worktrees"),
    "formal": ("formal-model", "triggers"),
    "lifecycle": ("life-events", "triggers", "records", "adr-tripwires", "binding-review"),
}

FIX_ACTIONS: dict[str, str] = {
    "conformance": "fix conformance failures on a branch and verify with `just check`",
    "plugin-pin": "run `/ratchet:upgrade` to align the plugin pin and workflow refs",
    "pin-cache": "run `/ratchet:doctor --repair-pins` (or `/ratchet:upgrade`)",
    "hooks": "install or repair repository git hooks (`just hooks-install`)",
    "hook-latency": "investigate slow hook runtime with `/ratchet:doctor`",
    "settings": "align harness permission rules with `guards/manifest.toml` on a branch",
    "incidents": "add missing incident regression tests or bites on a branch",
    "triggers": "run `/ratchet:safeguard` or `/ratchet:architecture` for owed triggers",
    "life-events": "run `/ratchet:safeguard <event>` or decline with `route.py --decline <event>`",
    "formal-model": "run `/ratchet:safeguard` to sync the formal model with the default branch",
    "owed": "run `/ratchet:fill` and clear entries in `quality/owed.toml`",
    "opt-ins": "review available opt-ins and apply desired updates via `/ratchet:upgrade`",
    "budgets": "set `[ceilings.loop]` or tighten ceilings with `just budget <gate> --set`",
    "gate-efficiency": (
        "prune or demote zero-catch slow gates flagged by empirical catch-rate telemetry"
    ),
    "runtime-health": "narrow slow or flaky gates and rebalance skewed mutation shards",
    "records": (
        "resolve open disputes via `/ratchet:dispute` or prune stale pages via `/ratchet:prune`"
    ),
    "adr-tripwires": (
        "review tripped ADR tripwires, fix the regression, or supersede the refuted ADR"
    ),
    "worktrees": "clean orphan temp worktrees with `git worktree prune` or `git worktree remove`",
}


@dataclass(frozen=True)
class Section:
    name: str
    status: Status
    summary: str
    items: tuple[str, ...] = ()

    def as_dict(self) -> dict[str, object]:
        return {
            "name": self.name,
            "status": self.status,
            "summary": self.summary,
            "items": list(self.items),
        }


def default_branch(root: Path) -> str:
    checkout = route.observe(root)
    return checkout.default_branch if checkout is not None else "main"


def conformance_section(
    red: list[conformance.Finding],
    unchecked: list[str],
) -> Section:
    if red:
        items: list[str] = []
        for finding in red:
            lines = conformance.then_lines(finding.fix)
            hint = f" ({lines[0]})" if lines else ""
            items.append(f"{finding}{hint}")
        return Section("conformance", "red", f"{len(red)} failure(s)", tuple(items))
    if unchecked:
        items = [f"not checked: {project_bite.REGISTRY}: {item}" for item in unchecked]
        return Section(
            "conformance",
            "warn",
            f"0 failures, {len(unchecked)} unchecked",
            tuple(items),
        )
    return Section("conformance", "green", "0 failures")


def plugin_pin_section(binding: str, plugin: Path) -> Section:
    line, is_red = plugin_pin.judged(plugin_pin.pinned(binding), plugin)
    if is_red:
        return Section("plugin-pin", "red", "pin mismatch", (line,))
    return Section("plugin-pin", "green", line.removeprefix("plugin-pin: "))


def _doctor_to_section(result: doctor.CheckResult) -> Section:
    status: Status = (
        "red" if result.status == "fail" else ("warn" if result.status == "warn" else "green")
    )
    items = list(result.details)
    if result.action and status != "green":
        items.append(f"next: {result.action}")
    return Section(result.name, status, result.summary, tuple(items))


def pin_cache_section(root: Path, plugin: Path) -> Section:
    return _doctor_to_section(doctor.check_pin_cache(root, plugin))


def hook_latency_section(root: Path, plugin: Path, *, probe_hooks: bool = True) -> Section:
    if not probe_hooks:
        return Section("hook-latency", "warn", "skipped (--fast / --no-hook-probe)")
    return _doctor_to_section(doctor.check_hook_latency(root, plugin))


def worktrees_section(root: Path) -> Section:
    return _doctor_to_section(doctor.check_orphan_worktrees(root))


def _as_float(value: object) -> float | None:
    if isinstance(value, (int, float)) and not isinstance(value, bool):
        return float(value)
    return None


def gate_efficiency_section(root: Path) -> Section:
    events = fleet.ingest_repo_local(root, root.name or "repo")
    summary = fleet.compute_stats(events)
    rows = summary["per_gate_efficiency"]
    if not isinstance(rows, list) or not rows:
        return Section("gate-efficiency", "green", "no gate timing records yet")
    candidates = [row for row in rows if isinstance(row, dict) and row.get("prune_candidate")]
    if candidates:
        items = tuple(
            f"prune candidate `{row['gate']}`: catches={row['defects_caught']} "
            f"(failed={row['failed_runs']}, bites={row['bite_catches']}), "
            f"total={float(str(row['total_duration_s'])):.1f}s, "
            f"p95={float(str(row['p95_duration_s'])):.1f}s -> {row['recommendation']}"
            for row in candidates
        )
        return Section(
            "gate-efficiency",
            "warn",
            f"{len(candidates)}/{len(rows)} gate(s) flagged as zero-catch slow prune candidates",
            items,
        )
    return Section("gate-efficiency", "green", f"{len(rows)} gate(s) measured, 0 prune candidates")


def runtime_health_section(root: Path) -> Section:
    records = list(runrecord.read(root / runrecord.TIMING))
    if not records:
        return Section("runtime-health", "green", "no timing records yet")
    slow: list[str] = []
    tree_exits: dict[tuple[str, str], set[bool]] = {}
    shard_times: dict[str, float] = {}
    for rec in records:
        key = rec.get("key")
        if not isinstance(key, str) or not key:
            continue
        sec_val = _as_float(rec.get("seconds"))
        ceil_val = _as_float(rec.get("ceiling"))
        if sec_val is not None and ceil_val is not None and sec_val > ceil_val:
            slow.append(f"slow gate `{key}`: {sec_val:.1f}s > {ceil_val:g}s")
        tree = rec.get("tree")
        exit_code = rec.get("exit")
        if (
            isinstance(tree, str)
            and tree
            and tree != runrecord.NO_TREE
            and isinstance(exit_code, int)
            and not isinstance(exit_code, bool)
        ):
            tree_exits.setdefault((key, tree), set()).add(exit_code == 0)
        if sec_val is not None and (SHARD_KEY.search(key) or "shard" in rec):
            shard_times[key] = sec_val
    flaky = sorted({key for (key, _tree), outcomes in tree_exits.items() if len(outcomes) > 1})
    items: list[str] = list(dict.fromkeys(slow))
    items.extend(f"flaky gate `{key}`: passed and failed on the same tree" for key in flaky)
    if len(shard_times) >= 2:  # noqa: PLR2004 # -- skew requires at least two shards
        slowest_key = max(shard_times, key=shard_times.__getitem__)
        fastest_key = min(shard_times, key=shard_times.__getitem__)
        max_s, min_s = shard_times[slowest_key], shard_times[fastest_key]
        if (
            min_s > 0
            and max_s / min_s >= MIN_SHARD_SKEW_RATIO
            and max_s - min_s >= MIN_SHARD_SKEW_SPREAD
        ):
            items.append(
                f"mutation shard skew: `{slowest_key}` ({max_s:.1f}s) vs `{fastest_key}`"
                f" ({min_s:.1f}s, {max_s / min_s:.1f}x)"
            )
    if items:
        return Section(
            "runtime-health",
            "warn",
            f"{len(items)} runtime/perf issue(s)",
            tuple(items),
        )
    return Section("runtime-health", "green", f"{len(records)} timing record(s), healthy")


def hooks_section(
    root: Path,
    *,
    probe_hooks: bool = True,
    hook_timeout: float | None = None,
) -> Section:
    if not probe_hooks:
        return Section("hooks", "warn", "skipped (--no-hook-probe)")
    problem = (
        hooks_installed.check(root)
        if hook_timeout is None
        else hooks_installed.check(root, timeout=hook_timeout)
    )
    if problem is not None:
        return Section("hooks", "red", problem.detail, (f"fix: {problem.produce}",))
    return Section("hooks", "green", "installed and answering")


def settings_section(root: Path) -> Section:
    drifts = settings_rules.drifts(root)
    if drifts:
        return Section(
            "settings",
            "red",
            f"{len(drifts)} drift(s)",
            tuple(drift.line for drift in drifts),
        )
    return Section("settings", "green", "aligned with guards/manifest.toml")


def incidents_section(root: Path) -> Section:
    found = list(conformance.check_incidents(root))
    if found:
        return Section(
            "incidents",
            "red",
            f"{len(found)} failure(s)",
            tuple(str(item) for item in found),
        )
    return Section("incidents", "green", "0 failures")


def triggers_section(root: Path) -> Section:
    safeguards = triggers.owed(root)
    reviews = triggers.reviews_owed(root)
    items = [
        f"safeguard owed: {item.question} ({item.trigger}, {item.count} instance(s))"
        for item in safeguards
    ] + [
        f"architecture review owed: {item.question} ({item.trigger}, {item.count} instance(s))"
        for item in reviews
    ]
    if items:
        return Section(
            "triggers",
            "warn",
            f"{len(safeguards)} safeguard(s), {len(reviews)} architecture review(s) owed",
            tuple(items),
        )
    return Section("triggers", "green", "0 safeguards or architecture reviews owed")


def _formal_manifest_issues(
    root: Path,
) -> tuple[list[str], list[str], list[str], int, int]:
    manifest_file = root / formal_engine.MANIFEST_PATH
    if not manifest_file.is_file():
        return [], [], [], 0, 0
    try:
        models = formal_engine.load_manifest(manifest_file)
    except formal_engine.FormalError as exc:
        return [f"invalid {formal_engine.MANIFEST_PATH}: {exc}"], [], [], 0, 0
    reds: list[str] = []
    warns: list[str] = []
    cache = formal_engine.load_cache(root)
    by_name = {str(rec.get("name", "")): rec for rec in cache.values()}
    passing = 0
    for model in models:
        if not (root / model.spec).is_file():
            reds.append(f"formal model `{model.name}` missing spec `{model.spec}`")
            continue
        if model.planted_fault_spec.strip() and not (root / model.planted_fault_spec).is_file():
            reds.append(
                f"formal model `{model.name}` missing planted_fault_spec"
                f" `{model.planted_fault_spec}`"
            )
            continue
        cached = by_name.get(model.name)
        if cached is None:
            warns.append(
                f"formal model `{model.name}` has no cached run in {formal_engine.CACHE_PATH}"
            )
        elif cached.get("passed") is True:
            passing += 1
        else:
            detail = cached.get("detail", "")
            reds.append(f"formal model `{model.name}` failed last cached run: {detail}")
    return reds, warns, [m.name for m in models], passing, len(models)


def _deep_formal_metrics(root: Path) -> tuple[list[str], int, int]:
    checks = formal_deep.load_deep_cache(root)
    if not checks:
        return [], 0, 0
    reds: list[str] = []
    passing = 0
    for key, rec in sorted(checks.items()):
        if rec.get("passed") is True:
            passing += 1
        else:
            detail = rec.get("detail", "")
            reds.append(f"deep formal check `{key}` failed: {detail}")
    return reds, passing, len(checks)


def formal_section(root: Path, binding: str, branch: str) -> Section:
    formal = formal_model.read(binding)
    reds, warns, _names, passing, total = _formal_manifest_issues(root)
    deep_reds, deep_passing, deep_total = _deep_formal_metrics(root)
    reds.extend(deep_reds)
    deep_note = f", deep={deep_passing}/{deep_total}" if deep_total > 0 else ""
    if formal is None and total == 0 and deep_total == 0 and not reds:
        return Section("formal-model", "green", "no formal model declared")
    behind = formal_model.behind(root, branch, formal) if formal is not None else None
    if behind is not None:
        head = f" (head {behind.commit[:12]})" if behind.commit else ""
        warns.append(
            f"synced commit {behind.synced[:12]} is behind {branch}{head}: "
            f"update the formal model against `{branch}` and advance `- Synced:` in"
            f" {gatelib.BINDING}"
        )
    if reds:
        return Section(
            "formal-model",
            "red",
            f"{len(reds)} formal verification failure(s) ({passing}/{total} passing{deep_note})",
            (*reds, *warns),
        )
    if warns:
        if behind is not None and total == 0 and deep_total == 0:
            head = f" (head {behind.commit[:12]})" if behind.commit else ""
            note = (
                f"update the formal model against `{branch}` and advance `- Synced:` in"
                f" {gatelib.BINDING}"
            )
            return Section(
                "formal-model",
                "warn",
                f"synced commit {behind.synced[:12]} is behind {branch}{head}",
                (note,),
            )
        return Section(
            "formal-model",
            "warn",
            f"{len(warns)} formal warning(s) ({passing}/{total} passing{deep_note})",
            tuple(warns),
        )
    if total > 0:
        sync_note = f", synced at {formal.synced[:12]}" if formal is not None else ""
        summary = f"{passing}/{total} model(s) passing{deep_note}{sync_note}"
    elif deep_total > 0:
        summary = f"{deep_passing}/{deep_total} deep formal check(s) passing"
    else:
        summary = f"synced at {formal.synced[:12]}" if formal else "ok"
    return Section("formal-model", "green", summary)


def owed_section(root: Path) -> Section:
    ledger = owed.read(root)
    if ledger.problems:
        return Section(
            "owed",
            "red",
            f"{len(ledger.problems)} ledger problem(s)",
            tuple(ledger.problems),
        )
    comment_entries = owed.comments(root)
    items = [f"{entry.path}: {entry.problem} (since {entry.since})" for entry in ledger.entries]
    if items:
        comment_note = f", {len(comment_entries)} owed comment(s)" if comment_entries else ""
        return Section(
            "owed",
            "warn",
            f"{len(ledger.entries)} entry(ies){comment_note}",
            tuple(items),
        )
    return Section("owed", "green", "0 owed")


def opt_ins_section(root: Path, offered: list[conformance.Finding]) -> Section:
    opt_ins = upgrade.available_opt_ins(root)
    items = [f"opt-in: {title}: {detail}" for title, detail in opt_ins] + [
        f"offered: {finding}" for finding in offered
    ]
    if items:
        return Section(
            "opt-ins",
            "warn",
            f"{len(opt_ins)} available opt-in(s), {len(offered)} offered",
            tuple(items),
        )
    return Section("opt-ins", "green", "none pending")


def parse_thresholds(root: Path) -> tuple[bool, set[str]]:
    text = gatelib.read_text(root / gatelib.THRESHOLDS) or ""
    try:
        data = tomllib.loads(text)
    except tomllib.TOMLDecodeError:
        return False, set()
    ceilings = data.get("ceilings")
    if not isinstance(ceilings, dict):
        return False, set()
    loop = ceilings.get("loop")
    has_loop = (
        isinstance(loop, dict)
        and isinstance(loop.get("seconds"), int | float)
        and not isinstance(loop.get("seconds"), bool)
    )
    seconds = ceilings.get("seconds")
    recorded = (
        {
            str(key)
            for key, val in seconds.items()
            if isinstance(val, int | float) and not isinstance(val, bool)
        }
        if isinstance(seconds, dict)
        else set()
    )
    return has_loop, recorded


def budgets_section(root: Path, binding: str) -> Section:
    has_loop, recorded = parse_thresholds(root)
    bound_gates = sorted(
        {row.gate for row in project_bite.gate_rows(binding) if row.bound and row.gate}
    )
    unbounded = [gate for gate in bound_gates if gate not in recorded]
    items: list[str] = []
    if not has_loop:
        items.append(f"`[ceilings.loop]` `seconds` is not set in `{gatelib.THRESHOLDS}`")
    items.extend(route.loop_proposals(root))
    items.extend(route.ceiling_proposals(root))
    items.extend(route.slow_bite_proposals(root))
    share = f"{len(unbounded)}/{len(bound_gates)} bound gate(s) unbounded"
    if items:
        return Section("budgets", "warn", f"{len(items)} budget item(s), {share}", tuple(items))
    return Section("budgets", "green", f"loop budget set, {share}")


def open_disputes(root: Path) -> list[str]:
    folder = root / "docs/disputes"
    if not folder.is_dir():
        return []
    found: list[str] = []
    for path in sorted(folder.glob("*.md")):
        if not path.is_symlink():
            text = gatelib.read_text(path) or ""
            if DISPUTE_OPEN.search(text):
                found.append(f"open dispute: {path.relative_to(root).as_posix()}")
    return found


def life_events_section(root: Path, binding: str) -> Section:
    catalogue = application_types.load()
    declared = sorted(application_types.life_events(binding))
    undeclared = [name for name in catalogue.events if name not in declared]
    declined = route.declined_signs(root)
    items: list[str] = []
    for name, signs in application_types.signs_seen(root).items():
        meaning = catalogue.events[name].meaning
        fresh = [path for sign, path in signs.items() if (name, sign) not in declined]
        if fresh:
            items.append(f"undeclared `{name}` ({meaning}): sign `{fresh[0]}`")
        else:
            items.append(
                f"previously declined `{name}` ({meaning}): sign `{next(iter(signs.values()))}`"
                " still present"
            )
    declared_text = ", ".join(declared) if declared else "none"
    if items:
        return Section(
            "life-events",
            "warn",
            f"declared: {declared_text}; {len(items)} undeclared event sign(s)",
            tuple(items),
        )
    if undeclared:
        return Section(
            "life-events",
            "green",
            f"declared: {declared_text}; {len(undeclared)} undeclared ({', '.join(undeclared)})",
        )
    return Section("life-events", "green", f"declared: {declared_text}; all events declared")


def records_section(root: Path) -> Section:
    stale_items = [
        f"stale pass page: `{page}` cites changed `{cited}`"
        for page, cited in documents.stale(root)
    ]
    items = (
        open_disputes(root)
        + [f"expired flag: {line}" for line in route.expired_switches(root)]
        + stale_items
    )
    if items:
        return Section("records", "warn", f"{len(items)} record item(s)", tuple(items))
    return Section("records", "green", "no open disputes, expired flags or stale pages")


def adr_tripwires_section(root: Path, *, run_commands: bool = False) -> Section:
    evaluations = adr_tripwires.evaluate_repo(root, run_commands=run_commands)
    if not evaluations:
        return Section("adr-tripwires", "green", "no ADR tripwires declared")
    tripped = [item for item in evaluations if item.status == "tripped"]
    errors = [item for item in evaluations if item.status == "error"]
    ok = sum(item.status == "ok" for item in evaluations)
    skipped = sum(item.status == "skipped" for item in evaluations)
    no_data = sum(item.status == "no_data" for item in evaluations)
    if tripped or errors:
        items = [f"refuted (tripped): {item.adr_path}: {item.detail}" for item in tripped] + [
            f"invalid tripwire: {item.adr_path}: {item.detail}" for item in errors
        ]
        return Section(
            "adr-tripwires",
            "red",
            f"{len(tripped)} tripped, {len(errors)} error(s), {ok} ok",
            tuple(items),
        )
    parts = [f"{ok} ok"]
    if no_data:
        parts.append(f"{no_data} no-data")
    if skipped:
        parts.append(f"{skipped} skipped (--run-tripwire-commands)")
    return Section("adr-tripwires", "green", ", ".join(parts))


def binding_review_section(binding: str) -> Section:
    rows = project_bite.gate_rows(binding)
    bound = 0
    standing_none: list[str] = []
    later: list[str] = []
    for row in rows:
        if row.bound:
            bound += 1
        elif application_types.LATER.match(row.tool):
            later.append(f"later: {row.question} -> {row.tool}")
        elif application_types.NONE.match(row.tool) and not NOT_A_TYPE.match(row.tool):
            standing_none.append(f"none: {row.question} -> {row.tool}")
    return Section(
        "binding-review",
        "green",
        f"{bound} bound, {len(standing_none)} standing none, {len(later)} later",
        (*standing_none, *later),
    )


def selected_sections(areas: Sequence[str] | None) -> set[str] | None:
    if not areas:
        return None
    wanted: set[str] = set()
    for area in areas:
        wanted.update(AREAS[area])
    return wanted


@dataclass(frozen=True, slots=True)
class AuditOptions:
    fast: bool = False
    areas: tuple[str, ...] = ()
    run_tripwire_commands: bool = False


def audit(
    root: Path,
    plugin: Path,
    *,
    probe_hooks: bool = True,
    hook_timeout: float | None = None,
    options: AuditOptions | None = None,
) -> list[Section]:
    opts = options or AuditOptions()
    wanted = selected_sections(opts.areas)
    binding = gatelib.read_text(root / gatelib.BINDING) or ""
    branch = default_branch(root)
    run_hooks = probe_hooks and not opts.fast
    need_conformance = wanted is None or bool(wanted & {"conformance", "opt-ins"})
    red: list[conformance.Finding] = []
    offered: list[conformance.Finding] = []
    unchecked: list[str] = []
    with runrecord.read_once():
        if need_conformance:
            bites = project_bite.registry_check(root)
            found = conformance.findings(root, bites=bites)
            red, held = conformance.owed_split(root, found)
            offered = [finding for finding in held if finding.identity in conformance.OFFERED]
            unchecked = [str(item) for item in bites.unchecked]
        builders = (
            ("conformance", lambda: conformance_section(red, unchecked)),
            ("plugin-pin", lambda: plugin_pin_section(binding, plugin)),
            ("pin-cache", lambda: pin_cache_section(root, plugin)),
            (
                "hooks",
                lambda: hooks_section(root, probe_hooks=run_hooks, hook_timeout=hook_timeout),
            ),
            ("hook-latency", lambda: hook_latency_section(root, plugin, probe_hooks=run_hooks)),
            ("settings", lambda: settings_section(root)),
            ("incidents", lambda: incidents_section(root)),
            ("triggers", lambda: triggers_section(root)),
            ("life-events", lambda: life_events_section(root, binding)),
            ("formal-model", lambda: formal_section(root, binding, branch)),
            ("owed", lambda: owed_section(root)),
            ("opt-ins", lambda: opt_ins_section(root, offered)),
            ("budgets", lambda: budgets_section(root, binding)),
            ("gate-efficiency", lambda: gate_efficiency_section(root)),
            ("runtime-health", lambda: runtime_health_section(root)),
            ("records", lambda: records_section(root)),
            (
                "adr-tripwires",
                lambda: adr_tripwires_section(root, run_commands=opts.run_tripwire_commands),
            ),
            ("worktrees", lambda: worktrees_section(root)),
            ("binding-review", lambda: binding_review_section(binding)),
        )
        return [build() for name, build in builders if wanted is None or name in wanted]


def build_fix_plan(sections: Sequence[Section]) -> dict[str, object]:
    ordered = [s for s in sections if s.status == "red"] + [
        s for s in sections if s.status == "warn"
    ]
    steps = [
        {
            "priority": "blocking" if sec.status == "red" else "debt",
            "section": sec.name,
            "summary": sec.summary,
            "action": FIX_ACTIONS.get(sec.name, f"resolve findings in `{sec.name}`"),
        }
        for sec in ordered
    ]
    return {
        "branch": "chore/ratchet-audit-fixes",
        "steps": steps,
        "verify": "run the binding's `check` entry point and re-run `/ratchet:audit`",
    }


def finding_keys(sections: Sequence[Section]) -> set[tuple[str, str, str]]:
    keys: set[tuple[str, str, str]] = set()
    for sec in sections:
        if sec.status == "green":
            continue
        if sec.items:
            for item in sec.items:
                keys.add((sec.name, sec.status, item))
        else:
            keys.add((sec.name, sec.status, sec.summary))
    return keys


def snapshot_keys(raw: object) -> set[tuple[str, str, str]] | None:
    if not isinstance(raw, dict):
        return None
    raw_sections = raw.get("sections")
    if not isinstance(raw_sections, list):
        return None
    keys: set[tuple[str, str, str]] = set()
    for entry in raw_sections:
        if not isinstance(entry, dict):
            return None
        name = entry.get("name")
        status = entry.get("status")
        summary = entry.get("summary")
        items = entry.get("items", [])
        if not (
            isinstance(name, str)
            and isinstance(status, str)
            and isinstance(summary, str)
            and isinstance(items, list)
        ):
            return None
        if status == "green":
            continue
        if items:
            for item in items:
                keys.add((name, status, str(item)))
        else:
            keys.add((name, status, summary))
    return keys


def diff_snapshots(
    baseline: set[tuple[str, str, str]], current: set[tuple[str, str, str]]
) -> dict[str, object]:
    added = sorted(current - baseline)
    resolved = sorted(baseline - current)
    unchanged = len(current & baseline)
    return {
        "new": [{"section": s, "status": st, "detail": d} for s, st, d in added],
        "resolved": [{"section": s, "status": st, "detail": d} for s, st, d in resolved],
        "unchanged": unchanged,
    }


def _artifact_uri(text: str) -> str:
    match = PATH_TOKEN.search(text)
    return match.group(1) if match else str(gatelib.BINDING)


def render_sarif(sections: Sequence[Section], *, plugin: Path) -> str:
    version = plugin_pin.version_of(plugin) or "0.0.0"
    rules = [
        {
            "id": f"ratchet/{sec.name}",
            "name": sec.name,
            "shortDescription": {"text": f"Ratchet audit section: {sec.name}"},
        }
        for sec in sections
    ]
    results: list[dict[str, object]] = []
    for sec in sections:
        if sec.status == "green":
            continue
        level = "error" if sec.status == "red" else "warning"
        messages = sec.items or (sec.summary,)
        results.extend(
            {
                "ruleId": f"ratchet/{sec.name}",
                "level": level,
                "message": {"text": f"{sec.name}: {msg}"},
                "locations": [
                    {
                        "physicalLocation": {
                            "artifactLocation": {"uri": _artifact_uri(msg)},
                        }
                    }
                ],
            }
            for msg in messages
        )
    payload = {
        "$schema": SARIF_SCHEMA,
        "version": SARIF_VERSION,
        "runs": [
            {
                "tool": {
                    "driver": {
                        "name": "ratchet-audit",
                        "version": version,
                        "rules": rules,
                    }
                },
                "results": results,
            }
        ],
    }
    return json.dumps(payload, indent=2) + "\n"


def render_text(
    sections: Sequence[Section],
    *,
    fix_plan: dict[str, object] | None = None,
    diff: dict[str, object] | None = None,
) -> str:
    reds = sum(section.status == "red" for section in sections)
    warns = sum(section.status == "warn" for section in sections)
    greens = sum(section.status == "green" for section in sections)
    verdict = "red" if reds else "green"
    lines = [f"ratchet-audit: {verdict} ({reds} red, {warns} warn, {greens} green)"]
    for section in sections:
        tag = f"[{section.status}]"
        lines.append(f"{tag:7s} {section.name}: {section.summary}")
        lines.extend(f"  - {item}" for item in section.items)
    if diff is not None:
        new_items = diff["new"] if isinstance(diff["new"], list) else []
        res_items = diff["resolved"] if isinstance(diff["resolved"], list) else []
        lines.append(
            f"\nsnapshot-diff: +{len(new_items)} new, -{len(res_items)} resolved,"
            f" {diff['unchanged']} unchanged"
        )
        lines.extend(
            f"  + [{item['status']}] {item['section']}: {item['detail']}" for item in new_items
        )
        lines.extend(
            f"  - [{item['status']}] {item['section']}: {item['detail']}" for item in res_items
        )
    if fix_plan is not None:
        steps = fix_plan["steps"] if isinstance(fix_plan["steps"], list) else []
        lines.append(f"\nfix-plan: branch `{fix_plan['branch']}` ({len(steps)} step(s))")
        for idx, step in enumerate(steps, start=1):
            lines.append(f"  {idx}. [{step['priority']}] {step['section']}: {step['action']}")
        lines.append(f"  verify: {fix_plan['verify']}")
    return "\n".join(lines) + "\n"


def render_json(
    sections: Sequence[Section],
    *,
    fix_plan: dict[str, object] | None = None,
    diff: dict[str, object] | None = None,
) -> str:
    reds = sum(section.status == "red" for section in sections)
    warns = sum(section.status == "warn" for section in sections)
    greens = sum(section.status == "green" for section in sections)
    payload: dict[str, object] = {
        "verdict": "red" if reds else "green",
        "counts": {"red": reds, "warn": warns, "green": greens},
        "sections": [section.as_dict() for section in sections],
    }
    if fix_plan is not None:
        payload["fix_plan"] = fix_plan
    if diff is not None:
        payload["diff"] = diff
    return json.dumps(payload, indent=2) + "\n"


def _load_diff(
    diff_path: Path, sections: Sequence[Section]
) -> tuple[dict[str, object] | None, str]:
    try:
        raw: object = json.loads(diff_path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as error:
        return None, f"audit: cannot read snapshot {diff_path}: {error}"
    baseline = snapshot_keys(raw)
    if baseline is None:
        return None, f"audit: invalid snapshot format in {diff_path}"
    return diff_snapshots(baseline, finding_keys(sections)), ""


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="audit.py",
        description="Run a read-only Ratchet compliance scorecard across the repository.",
    )
    parser.add_argument("--root", default=".")
    parser.add_argument("--plugin", default=str(Path(__file__).resolve().parents[1]))
    parser.add_argument("--json", action="store_true", dest="as_json")
    parser.add_argument("--format", choices=("text", "json", "sarif"), default=None)
    parser.add_argument("--no-hook-probe", action="store_true")
    parser.add_argument("--hook-timeout", type=float, default=None)
    parser.add_argument("--fast", action="store_true")
    parser.add_argument("--run-tripwire-commands", action="store_true")
    parser.add_argument("--area", action="append", choices=tuple(AREAS), default=[])
    parser.add_argument("--fix-plan", action="store_true")
    parser.add_argument("--snapshot", type=Path, default=None)
    parser.add_argument("--diff", type=Path, default=None)
    return parser


def main(argv: list[str]) -> int:
    parser = _build_parser()
    options = parser.parse_args(argv[1:])
    root_path = Path(options.root).resolve()
    plugin_path = Path(options.plugin).resolve()
    has_audit_opts = (
        options.no_hook_probe
        or options.hook_timeout is not None
        or options.fast
        or options.run_tripwire_commands
        or bool(options.area)
    )
    sections = (
        audit(
            root_path,
            plugin_path,
            probe_hooks=not options.no_hook_probe,
            hook_timeout=options.hook_timeout,
            options=AuditOptions(
                fast=options.fast,
                areas=tuple(options.area),
                run_tripwire_commands=options.run_tripwire_commands,
            ),
        )
        if has_audit_opts
        else audit(root_path, plugin_path)
    )
    diff: dict[str, object] | None = None
    if options.diff is not None:
        diff, err = _load_diff(options.diff, sections)
        if err:
            print(err, file=sys.stderr)
            return 2
    plan = build_fix_plan(sections) if options.fix_plan else None
    if options.snapshot is not None:
        options.snapshot.parent.mkdir(parents=True, exist_ok=True)
        gatelib.atomic_write_bytes(options.snapshot, render_json(sections).encode("utf-8"))
    fmt = options.format or ("json" if options.as_json else "text")
    if fmt == "sarif":
        output = render_sarif(sections, plugin=plugin_path)
    elif fmt == "json":
        output = render_json(sections, fix_plan=plan, diff=diff)
    else:
        output = render_text(sections, fix_plan=plan, diff=diff)
    print(output, end="")
    return 1 if any(section.status == "red" for section in sections) else 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
