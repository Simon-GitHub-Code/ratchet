#!/usr/bin/env python3
"""The jobs tier 1 runs as in CI, read from the justfile's `tier1_jobs`.

`tier1_jobs` is one plain string. Each word is a job: a gate of `tier1_gates` alone is a job of
its own, `NAME=A,B` is the job NAME that runs the gates A and B of the tier, and `rest` runs
every gate of the tier that no other job names. A gate whose every row of the binding's Gates
table says `none:` or `later:`, and whose recipe only echoes such a line, is green by its row and
runs in no job; one line names each such gate.

`--output FILE` writes the CI shape job's outputs to FILE: the shard `count` and `list` from the
binding's `- Shards: N` line, the jobs `tier1`, and `tier1_long`, the jobs of one sharded gate.
It refuses a list it cannot read in that form, or that drops a gate, names one twice, or names
two jobs alike. `--run NAME` runs the job NAME: a gate alone through the runner, a group through
`parallel.py`, which names every red gate, with the schedule the justfile's recipes and the
binding's Speed section state. With `--report FILE` a group adds one line to FILE, after the
line of each gate, naming the job and its gates, so `budget.py NAME --report FILE` holds each
gate to its own ceiling by its own seconds.
"""

from __future__ import annotations

import argparse
import contextlib
import json
import os
import re
import shlex
import subprocess
import sys
import tomllib
from collections import Counter
from dataclasses import dataclass, field
from enum import Enum
from pathlib import Path
from typing import TYPE_CHECKING

import application_types
import budget
import build_cache
import change_size
import gatelib
import justfile_text
import markdown_text
import pages_lane
import parallel
import project_bite
import runrecord
import schedule

if TYPE_CHECKING:
    from collections.abc import Callable, Iterator, Mapping, Sequence

GATES, SHARDED, JOBS = "tier1_gates", "tier1_sharded", "tier1_jobs"
TIER2_GATES, TIER2_SHARDED, TIER2_JOBS = "tier2_gates", "tier2_sharded", "tier2_jobs"
REST = "rest"
OWN_JOBS = "Own jobs"
SPEED = "## Speed"
THRESHOLDS = Path("quality/thresholds.toml")
WORKFLOW = Path(".github/workflows/ci.yml")
SHARDS = re.compile(r"^- Shards: *([1-9][0-9]*) *$", re.MULTILINE)
BITE_SHARDS = re.compile(r"^- Bite shards: *([1-9][0-9]*) *$", re.MULTILINE)
MUTATION_SHARDS = re.compile(r"^- Mutation shards: *([1-9][0-9]*) *$", re.MULTILINE)
MUTATION_SHARDING = re.compile(r"^- Mutation sharding: *(file|mutant) *$", re.MULTILINE)
STABILITY_SHARDS = re.compile(r"^- Stability shards: *([1-9][0-9]*) *$", re.MULTILINE)
QUOTED_WORD = re.compile(r"""["']([\w-]+)["']""")
GROUP = re.compile(r"([A-Za-z_][\w-]*)=([\w-]+(?:,[\w-]+)*)")
WAITS = (application_types.NONE, application_types.LATER)
SCRIPT = "ci_jobs.py"
ROUTE = 'just ci-job "${{ matrix.gate }}"'
RECIPE = "ci-job"
BITES_PER_SHARD = 4
MUTATION_CHANGED = "mutation-changed"
MUTATION_FULL = "mutation"
STABILITY_CHANGED = "test-stability-changed"
STABILITY_FULL = "test-stability"
GATE_SHARD_CAPS: dict[str, re.Pattern[str]] = {
    budget.PROOF: BITE_SHARDS,
    budget.FULL_PROOF: BITE_SHARDS,
    MUTATION_CHANGED: MUTATION_SHARDS,
    MUTATION_FULL: MUTATION_SHARDS,
    STABILITY_CHANGED: STABILITY_SHARDS,
    STABILITY_FULL: STABILITY_SHARDS,
}
MUTATION_LINES_PER_SHARD = 25
STABILITY_FILES_PER_SHARD = 2
FAST_FIRST = frozenset(
    {
        "change-size",
        "conformance",
        "settings-check",
        "incidents",
        "guard-diff",
        "triggers",
    }
)


class Kind(Enum):
    NAME = "name"
    TWICE = "twice"
    DROPPED = "dropped"
    GROUPED = "grouped"
    DRIFT = "drift"


STRUCTURAL = frozenset({Kind.NAME, Kind.TWICE, Kind.DROPPED})


@dataclass(frozen=True)
class Job:
    name: str
    gates: tuple[str, ...]

    @property
    def alone(self) -> bool:
        return self.gates == (self.name,)


@dataclass(frozen=True)
class Lists:
    gates: tuple[str, ...]
    sharded: frozenset[str]
    words: tuple[str, ...]


@dataclass(frozen=True)
class Own:
    reason: str


@dataclass(frozen=True)
class Facts:
    ceilings: frozenset[str] = frozenset()
    own: frozenset[str] = frozenset()
    set_up: frozenset[str] = frozenset()


@dataclass(frozen=True)
class Problem:
    kind: Kind
    gate: str
    text: str


@dataclass(frozen=True)
class Plan:
    jobs: tuple[Job, ...]
    idle: dict[str, str] = field(default_factory=dict)


def lists_for(
    justfile: str, *, gates_var: str, sharded_var: str, jobs_var: str
) -> Lists | Own | None:
    names = (gates_var, sharded_var, jobs_var)
    if not all(justfile_text.defines_variable(justfile, name) for name in names):
        return None
    gates, sharded, words = (justfile_text.ordered(justfile, name) for name in names)
    if gates is None or sharded is None:
        return Own(f"`{gates_var if gates is None else sharded_var}` is not a value read exactly")
    if words is None or not justfile_text.plain(justfile, jobs_var):
        return Own(f"`{jobs_var}` is not one plain string")
    for word in words:
        group = GROUP.fullmatch(word)
        if word not in (REST, *gates) and not (group and set(group[2].split(",")) <= set(gates)):
            return Own(
                f"`{jobs_var}` holds `{word}`, which is no gate of `{gates_var}`, `{REST}` or"
                " `NAME=gate,gate`"
            )
    return Lists(gates, frozenset(sharded), words)


def lists(justfile: str) -> Lists | Own | None:
    return lists_for(justfile, gates_var=GATES, sharded_var=SHARDED, jobs_var=JOBS)


def lists_tier2(justfile: str) -> Lists | Own | None:
    return lists_for(
        justfile, gates_var=TIER2_GATES, sharded_var=TIER2_SHARDED, jobs_var=TIER2_JOBS
    )


def routed(workflow: str, justfile: str) -> bool:
    return ROUTE in workflow and justfile_text.defines_recipe(justfile, RECIPE)


def refused(found: Lists) -> list[Problem]:
    return [one for one in problems(found, Facts()) if one.kind in STRUCTURAL]


def named(words: tuple[str, ...]) -> list[tuple[str, tuple[str, ...] | None]]:
    jobs: list[tuple[str, tuple[str, ...] | None]] = []
    for word in words:
        name, joined, gates = word.partition("=")
        if word == REST:
            jobs.append((REST, None))
        elif joined:
            jobs.append((name, tuple(gate for gate in gates.split(",") if gate)))
        else:
            jobs.append((word, (word,)))
    return jobs


def resolved(found: Lists) -> tuple[Job, ...]:
    jobs = named(found.words)
    taken = {gate for _, gates in jobs for gate in gates or ()}
    rest = tuple(gate for gate in found.gates if gate not in taken)
    return tuple(Job(name, rest if gates is None else gates) for name, gates in jobs)


def held_alone(gate: str, found: Lists, facts: Facts) -> str | None:
    if gate in facts.ceilings or (gate == budget.PROOF and budget.FULL_PROOF in facts.ceilings):
        return (
            "its own ceiling under `[ceilings.seconds]` is found by the name of the job that"
            " runs it, so a group does not hold it"
        )
    if gate in found.sharded:
        return (
            f"it is in `{SHARDED}`, whose gates run in the long job, one job per shard with a time"
            " limit of its own"
        )
    if gate in facts.set_up:
        return "the workflow sets up a step for it alone by `matrix.gate`, which a group skips"
    return None


def has_reason(gate: str, found: Lists, facts: Facts) -> bool:
    return gate == budget.PROOF or gate in facts.own or held_alone(gate, found, facts) is not None


def problems(found: Lists, facts: Facts) -> list[Problem]:
    jobs = named(found.words)
    return [
        *misnamed(jobs, found),
        *misplaced(jobs, found),
        *ungrouped(found, facts),
    ]


def misnamed(jobs: list[tuple[str, tuple[str, ...] | None]], found: Lists) -> Iterator[Problem]:
    for name, count in Counter(name for name, _ in jobs).items():
        if count > 1:
            yield Problem(Kind.NAME, name, f"`{JOBS}` names the job `{name}` {count} times")
    for name, gates in jobs:
        if gates is not None and gates != (name,) and (name in found.gates or name == REST):
            what = "every gate no other job names" if name == REST else "a gate of the tier"
            yield Problem(
                Kind.NAME,
                name,
                f"the group `{name}` of `{JOBS}` has the name of {what}, whose ceiling would hold"
                " it; give the group a name of its own",
            )


def misplaced(jobs: list[tuple[str, tuple[str, ...] | None]], found: Lists) -> Iterator[Problem]:
    seen: dict[str, str] = {}
    for name, gate in ((name, gate) for name, gates in jobs for gate in gates or ()):
        if seen.setdefault(gate, name) != name:
            yield Problem(
                Kind.TWICE,
                gate,
                f"`{gate}` runs in the jobs `{seen[gate]}` and `{name}` of `{JOBS}`;"
                " name it in one",
            )
    for gate in () if REST in found.words else found.gates:
        if gate not in seen:
            yield Problem(
                Kind.DROPPED,
                gate,
                f"`{gate}` is in `{GATES}` and no job of `{JOBS}` runs it; add `{REST}`, the job of"
                " every gate no other job names",
            )


def ungrouped(found: Lists, facts: Facts) -> Iterator[Problem]:
    for job in resolved(found):
        for gate in () if job.alone else job.gates:
            why = held_alone(gate, found, facts)
            if why is not None:
                yield Problem(
                    Kind.GROUPED,
                    gate,
                    f"`{gate}` runs in the group `{job.name}`, but {why}; give it a job of its own"
                    f" in `{JOBS}`",
                )
        if job.alone and job.name in found.gates and not has_reason(job.name, found, facts):
            yield Problem(
                Kind.DRIFT,
                job.name,
                f"`{job.name}` runs in a job of its own with no reason the check can read: no"
                f" ceiling of its own, not in `{SHARDED}`, no step the workflow sets up for it"
                f" alone, and no `- {OWN_JOBS}:` line of the binding's Speed section naming it;"
                f" move it into `{REST}`",
            )


def default(gates: tuple[str, ...], sharded: frozenset[str], facts: Facts) -> tuple[str, ...]:
    found = Lists(gates, sharded, ())
    return (*(gate for gate in gates if has_reason(gate, found, facts)), REST)


def given_own(gate: str) -> Callable[[list[str]], list[str]]:
    def change(words: list[str]) -> list[str]:
        kept: list[str] = []
        for word in words:
            name, joined, gates = word.partition("=")
            left = [one for one in gates.split(",") if one and one != gate]
            if not joined:
                kept.append(word)
            elif left:
                kept.append(f"{name}={','.join(left)}")
        if gate in kept:
            return kept
        at = kept.index(REST) if REST in kept else len(kept)
        return [*kept[:at], gate, *kept[at:]]

    return change


def into_rest(gate: str) -> Callable[[list[str]], list[str]]:
    def change(words: list[str]) -> list[str]:
        return with_rest([word for word in words if word != gate])

    return change


def with_rest(words: list[str]) -> list[str]:
    return words if REST in words else [*words, REST]


def waiting(binding: str, justfile: str) -> dict[str, str]:
    rows: dict[str, list[str]] = {}
    for row in project_bite.gate_rows(binding):
        if row.gate:
            rows.setdefault(row.gate, []).append(row.tool)
    return {
        gate: tools[0]
        for gate, tools in rows.items()
        if all(any(wait.match(tool) for wait in WAITS) for tool in tools)
        and (said := justfile_text.echoed(justfile, gate)) is not None
        and parallel.standing_of(said, tool=False) is not parallel.Standing.GREEN
    }


def planned(jobs: tuple[Job, ...], idle: dict[str, str]) -> Plan:
    kept = tuple(
        Job(job.name, gates)
        for job in jobs
        if (gates := tuple(gate for gate in job.gates if gate not in idle))
    )
    shown = {gate: idle[gate] for job in jobs for gate in job.gates if gate in idle}
    return Plan(kept, shown)


def idle_line(idle: dict[str, str]) -> str:
    each = ", ".join(f"`{gate}` ({tool.strip('`')})" for gate, tool in idle.items())
    return (
        "ci_jobs: no runner for the gates whose every row of the binding's Gates table says"
        f" none: or later: and whose recipe only says so, so each is green by its row: {each}"
    )


def shard_count(binding: str) -> int | None:
    found = SHARDS.search(markdown_text.section(binding, SPEED))
    return int(found.group(1)) if found else None


def gate_shard_cap(binding: str, gate: str, default: int) -> int:
    pattern = GATE_SHARD_CAPS.get(gate)
    if pattern is None:
        return default
    found = pattern.search(markdown_text.section(binding, SPEED))
    return int(found.group(1)) if found else default


def mutation_shard_cap(binding: str, default: int) -> int:
    return gate_shard_cap(binding, MUTATION_CHANGED, default)


def facts(root: Path) -> Facts:
    binding = gatelib.read_text(root / gatelib.BINDING) or ""
    try:
        table = tomllib.loads(gatelib.read_text(root / THRESHOLDS) or "").get("ceilings", {})
    except tomllib.TOMLDecodeError:
        table = {}
    seconds = table.get("seconds", {}) if isinstance(table, dict) else {}
    own = markdown_text.bullets(markdown_text.section(binding, SPEED)).get(OWN_JOBS, "")
    workflow = gatelib.read_text(root / WORKFLOW) or ""
    set_up = {
        word
        for line in workflow.splitlines()
        if "matrix.gate" in line and justfile_text.BINDS not in line
        for word in QUOTED_WORD.findall(line)
    }
    return Facts(
        frozenset(seconds) if isinstance(seconds, dict) else frozenset(),
        frozenset(() if own.startswith("<") else markdown_text.ticked(own)),
        frozenset(set_up),
    )


def say(text: str) -> None:
    print(text, flush=True)


def bite_shards(root: Path, *, max_shards: int, base: str) -> int:
    if gatelib.adoption(root, base):
        return 1
    touched = project_bite.gate_paths_changed(root, base)
    if touched == []:
        return 1
    rows, registry, problems, _ = project_bite.inspect(root)
    if problems:
        return max_shards
    causes = project_bite.could_affect(root, base, touched)
    chosen = project_bite.targeted(rows, causes)
    if not chosen:
        return 1
    tasks = project_bite.fault_tasks(
        [(row, project_bite.chosen_bites(row, registry.bites, causes)) for row in chosen], ()
    )
    if not tasks:
        return 1
    units = sum(BITES_PER_SHARD if bites[0].whole else 1 for _, bites in tasks)
    return min(max_shards, (units + BITES_PER_SHARD - 1) // BITES_PER_SHARD)


def mutation_sharding_mode(binding: str) -> str:
    found = MUTATION_SHARDING.search(markdown_text.section(binding, SPEED))
    return found.group(1) if found else "mutant"


def mutation_shards(root: Path, *, max_shards: int, base: str) -> int:
    size = change_size.measure(root, base)
    if size.product_files == 0:
        return 1
    binding = gatelib.read_text(root / gatelib.BINDING) or ""
    if mutation_sharding_mode(binding) == "file":
        return min(max_shards, size.product_files)
    line_shards = (size.product_lines + MUTATION_LINES_PER_SHARD - 1) // MUTATION_LINES_PER_SHARD
    return min(max_shards, max(size.product_files, line_shards))


def changed_non_deleted(root: Path, base: str) -> list[str]:
    tracked = (
        gatelib.git(root, "diff", "--name-only", "-z", "--no-renames", "--diff-filter=d", base)
        or ""
    )
    untracked = gatelib.git(root, "ls-files", "-z", "--others", "--exclude-standard") or ""
    return sorted({name for name in f"{tracked}\0{untracked}".split("\0") if name})


def stability_shards(root: Path, *, max_shards: int, base: str) -> int:
    binding = gatelib.read_text(root / gatelib.BINDING)
    patterns, _ = change_size.test_paths(binding)
    if patterns is None:
        return max_shards
    changed = sum(1 for path in changed_non_deleted(root, base) if gatelib.matches(path, patterns))
    if changed == 0:
        return 1
    return min(max_shards, (changed + STABILITY_FILES_PER_SHARD - 1) // STABILITY_FILES_PER_SHARD)


def long_matrix(
    root: Path,
    long: Sequence[str],
    *,
    count: int,
    base: str | None = None,
) -> list[dict[str, object]]:
    if not long:
        return []
    resolved_base = gatelib.base_commit(root) if base is None else base
    skipped = (
        set(pages_lane.filter_gates(list(long), pages_lane.classify(root, list(long)))[1])
        if base is None and resolved_base is not None
        else set()
    )
    binding = gatelib.read_text(root / gatelib.BINDING) or ""
    entries: list[dict[str, object]] = []
    for gate in long:
        cap = gate_shard_cap(binding, gate, count)
        if cap <= 1 or gate in skipped:
            shards = 1
        elif resolved_base is not None and gate == budget.PROOF:
            shards = bite_shards(root, max_shards=cap, base=resolved_base)
        elif resolved_base is not None and gate == MUTATION_CHANGED:
            shards = mutation_shards(root, max_shards=cap, base=resolved_base)
        elif resolved_base is not None and gate == STABILITY_CHANGED:
            shards = stability_shards(root, max_shards=cap, base=resolved_base)
        else:
            shards = cap
        entries.extend({"gate": gate, "shard": s, "shards": shards} for s in range(1, shards + 1))
    return entries


def deep_long_matrix(binding: str, long: Sequence[str], *, count: int) -> list[dict[str, object]]:
    entries: list[dict[str, object]] = []
    for gate in long:
        shards = gate_shard_cap(binding, gate, count)
        entries.extend({"gate": gate, "shard": s, "shards": shards} for s in range(1, shards + 1))
    return entries


@dataclass(frozen=True)
class Shape:
    count: int
    tier: str
    short: list[str]
    long: list[str]
    matrix: list[dict[str, object]] = field(default_factory=list)


def emit_shape(output: Path, shaped: Shape) -> int:
    lines = {
        "count": str(shaped.count),
        "list": json.dumps(list(range(1, shaped.count + 1)), separators=(",", ":")),
        shaped.tier: json.dumps(shaped.short, separators=(",", ":")),
        f"{shaped.tier}_long": json.dumps(shaped.long, separators=(",", ":")),
        f"{shaped.tier}_long_matrix": json.dumps(shaped.matrix, separators=(",", ":")),
    }
    with output.open("a", encoding="utf-8") as handle:
        handle.writelines(f"{key}={value}\n" for key, value in lines.items())
    return 0


def _filter_shape(
    shaped: Shape,
    decision: pages_lane.Decision,
    *,
    filter_fn: Callable[[Sequence[str], pages_lane.Decision], tuple[list[str], list[str]]],
    summary_fn: Callable[[pages_lane.Decision, Sequence[str]], str],
    jobs: Mapping[str, tuple[str, ...]] | None = None,
) -> Shape:
    if not decision.active:
        return shaped
    kept_short: list[str] = []
    skipped: list[str] = []
    for name in shaped.short:
        gates = jobs[name] if jobs and name in jobs else (name,)
        kept_gates, skipped_gates = filter_fn(gates, decision)
        if kept_gates:
            kept_short.append(name)
        else:
            skipped.extend(skipped_gates)
    kept_long, skipped_long = filter_fn(shaped.long, decision)
    skipped.extend(skipped_long)
    if skipped:
        say(summary_fn(decision, skipped))
    return Shape(shaped.count, shaped.tier, kept_short, kept_long, shaped.matrix)


def filter_tier1_shape(
    root: Path,
    shaped: Shape,
    *,
    jobs: Mapping[str, tuple[str, ...]] | None = None,
) -> Shape:
    return _filter_shape(
        shaped,
        pages_lane.classify(root),
        filter_fn=pages_lane.filter_gates,
        summary_fn=pages_lane.summary,
        jobs=jobs,
    )


def filter_deep_shape(
    root: Path,
    shaped: Shape,
    *,
    previous_deep: str,
    jobs: Mapping[str, tuple[str, ...]] | None = None,
) -> Shape:
    return _filter_shape(
        shaped,
        pages_lane.classify_deep_push(root, previous_deep=previous_deep),
        filter_fn=pages_lane.filter_deep_gates,
        summary_fn=pages_lane.deep_summary,
        jobs=jobs,
    )


def shape_planned(
    root: Path,
    output: Path,
    *,
    found: Lists | Own,
    tier: str,
    previous_deep: str = "none",
) -> int:
    binding = gatelib.read_text(root / gatelib.BINDING) or ""
    count = shard_count(binding)
    if isinstance(found, Own):
        say(f"justfile: {found.reason}, so no jobs are read from it")
        return 1
    if count is None:
        say(f"{gatelib.BINDING}: no '- Shards: N' line")
        return 1
    broken = refused(found)
    for one in broken:
        say(f"justfile: {one.text}")
    if broken:
        return 1
    justfile = schedule.justfile(root)
    plan = planned(resolved(found), waiting(binding, justfile))
    if plan.idle:
        say(idle_line(plan.idle))
    long = [job.name for job in plan.jobs if job.alone and job.name in found.sharded]
    short = [job.name for job in plan.jobs if job.name not in long]
    by_name = {job.name: job.gates for job in plan.jobs}
    shaped = Shape(count, tier, short, long)
    if tier == "tier1":
        shaped = filter_tier1_shape(root, shaped, jobs=by_name)
        matrix = long_matrix(root, shaped.long, count=count)
    else:
        shaped = filter_deep_shape(root, shaped, previous_deep=previous_deep, jobs=by_name)
        matrix = deep_long_matrix(binding, shaped.long, count=count)
    return emit_shape(output, Shape(shaped.count, shaped.tier, shaped.short, shaped.long, matrix))


def shape(root: Path, output: Path) -> int:
    justfile = schedule.justfile(root)
    found = lists(justfile)
    if found is None:
        say(f"justfile: no `{GATES}`, `{SHARDED}` and `{JOBS}` to read the jobs from")
        return 1
    return shape_planned(root, output, found=found, tier="tier1")


def shape_tier2(root: Path, output: Path, *, previous_deep: str = "none") -> int:
    justfile = schedule.justfile(root)
    binding = gatelib.read_text(root / gatelib.BINDING) or ""
    if justfile_text.defines_variable(justfile, TIER2_JOBS):
        found = lists_tier2(justfile)
        if found is not None:
            return shape_planned(
                root,
                output,
                found=found,
                tier="tier2",
                previous_deep=previous_deep,
            )
    gates = justfile_text.ordered(justfile, TIER2_GATES)
    sharded = justfile_text.ordered(justfile, TIER2_SHARDED)
    if gates is None or sharded is None:
        missing = TIER2_GATES if gates is None else TIER2_SHARDED
        say(f"justfile: no `{missing}` to read the tier 2 jobs from")
        return 1
    count = shard_count(binding)
    if count is None:
        say(f"{gatelib.BINDING}: no '- Shards: N' line")
        return 1
    idle = waiting(binding, justfile)
    shown = {gate: idle[gate] for gate in (*gates, *sharded) if gate in idle}
    if shown:
        say(idle_line(shown))
    long = [gate for gate in sharded if gate not in idle]
    long_set = set(long)
    short = [gate for gate in gates if gate not in idle and gate not in long_set]
    shaped = filter_deep_shape(
        root, Shape(count, "tier2", short, long), previous_deep=previous_deep
    )
    matrix = deep_long_matrix(binding, shaped.long, count=count)
    return emit_shape(output, Shape(shaped.count, shaped.tier, shaped.short, shaped.long, matrix))


def write_group_log(path: Path | None, job: str, gates: tuple[str, ...]) -> None:
    if path is None:
        return
    with contextlib.suppress(OSError), path.open("a", encoding="utf-8") as handle:
        handle.write(json.dumps({"kind": budget.GROUP, "job": job, "gates": list(gates)}) + "\n")


def select_job(justfile: str, name: str, *, deep: bool) -> Job | str:
    found = lists_tier2(justfile) if deep else lists(justfile)
    if isinstance(found, Own):
        return f"justfile: {found.reason}, so no job `{name}` is read from it"
    if found is not None:
        job = next((one for one in resolved(found) if one.name == name), None)
        label = TIER2_JOBS if deep else JOBS
        return job if job is not None else f"justfile: `{label}` names no job `{name}`"
    if deep:
        gates = justfile_text.ordered(justfile, TIER2_GATES) or ()
        if name in gates:
            return Job(name, (name,))
        return f"justfile: `{TIER2_GATES}` names no gate `{name}`"
    return f"justfile: `{JOBS}` names no job `{name}`"


def run(root: Path, name: str, options: argparse.Namespace) -> int:
    group_path = os.environ.pop(budget.GROUP_ENV, None)
    justfile = schedule.justfile(root)
    job = select_job(justfile, name, deep=options.deep)
    if isinstance(job, str):
        say(job)
        return 2
    plan = planned((job,), waiting(gatelib.read_text(root / gatelib.BINDING) or "", justfile))
    if plan.idle:
        say(idle_line(plan.idle))
    if not plan.jobs:
        return 0
    gates = plan.jobs[0].gates
    if job.alone:
        if not options.deep:
            lane = pages_lane.classify(root, [name])
            _, skipped = pages_lane.filter_gates([name], lane)
            if skipped:
                say(pages_lane.summary(lane, skipped))
                return 0
        command = [*shlex.split(options.runner), name]
        return subprocess.run(command, cwd=root, check=False).returncode
    group_log = Path(group_path) if group_path else None
    write_group_log(group_log, name, gates)
    code = parallel.main(
        ["parallel.py", *flags(justfile, gates, options), "--", *gates],
        group_log=group_log,
    )
    if options.report:
        ran: dict[str, object] = {"kind": budget.GROUP, "job": name, "gates": list(gates)}
        ran |= runrecord.stamp(root)
        runrecord.append(root / options.report, ran, root=root)
    return code


def fast_first(
    gates: tuple[str, ...],
    *,
    binding: str,
    apart: schedule.Groups,
    alone: frozenset[str],
) -> list[str]:
    present = frozenset(gates)
    deps = parallel.build_spec_deps(build_cache.parse_build_spec(binding), gates)
    groups = [members for group in apart if len(members := present.intersection(group)) > 1]
    kept = (present & FAST_FIRST) - alone
    while True:
        blocked = {gate for gate in kept if deps.get(gate, frozenset()) - kept}
        blocked.update(gate for members in groups if members - kept for gate in members & kept)
        if not blocked:
            break
        kept -= blocked
    return [gate for gate in gates if gate in kept] if 0 < len(kept) < len(present) else []


def flags(justfile: str, gates: tuple[str, ...], options: argparse.Namespace) -> list[str]:
    given = schedule.recipes(justfile)[0].among(gates)
    alone = [gate for gate in gates if gate in given.alone]
    groups: list[set[str]] = []
    for group in given.apart:
        joined = set(group) - set(alone)
        for other in [other for other in groups if other & joined]:
            joined |= other
            groups.remove(other)
        groups.append(joined)
    out = ["--runner", options.runner, "--root", str(options.root), "--partial"]
    out += ["--jobs", str(options.jobs)] if options.jobs else []
    out += ["--report", options.report] if options.report else []
    for kept in groups:
        out += ["--serial", *(gate for gate in gates if gate in kept)] if len(kept) > 1 else []
    out += ["--alone", *alone] if alone else []
    wide = [gate for gate in gates if gate in given.wide]
    out += ["--wide", *wide] if wide else []
    binding = gatelib.read_text(options.root / gatelib.BINDING) or ""
    stated = schedule.stated(binding).among(gates)
    first = fast_first(
        gates,
        binding=binding,
        apart=(*given.apart, *stated.apart),
        alone=given.alone | stated.alone,
    )
    return out + (["--first", *first] if first else [])


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(prog="ci_jobs.py", description=__doc__)
    parser.add_argument("--root", type=Path, default=Path())
    action = parser.add_mutually_exclusive_group(required=True)
    action.add_argument("--output", type=Path)
    action.add_argument("--run", metavar="NAME")
    parser.add_argument("--runner", default="just")
    parser.add_argument("--deep", action="store_true")
    parser.add_argument("--previous-deep", choices=("green", "red", "none"), default="none")
    parser.add_argument("--jobs", type=int)
    parser.add_argument("--report")
    options = parser.parse_args(argv[1:])
    options.root = options.root.resolve()
    if options.output is not None:
        if options.deep:
            return shape_tier2(options.root, options.output, previous_deep=options.previous_deep)
        return shape(options.root, options.output)
    return run(options.root, options.run, options)


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
