#!/usr/bin/env python3
from __future__ import annotations

import argparse
import difflib
import fcntl
import json
import shutil
import statistics
import subprocess
import sys
import tempfile
from collections import Counter
from dataclasses import dataclass, replace
from pathlib import Path
from typing import TypeVar

import build_cache
import companions
import conformance
import gatelib
import justfile_text
import loop_budget
import markdown_text
import migrate_toml
import owed
import plugin_pin
import ratchet_run
import runrecord
import suites
from conformance import Agent, Auto, Finding, Owner

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "hooks"))
from ratchet_guards.manifest import EditRule, ManifestError, parse

Kept = TypeVar("Kept", bound=Finding)
MANIFEST = Path("guards/manifest.toml")
HEAD, BODY = "    ", "        "
PASSES = 6
INSTRUCTION_FILES = ("AGENTS.md", "CLAUDE.md")
SHORT = 12
EDITORS = {
    EditRule.DENY: "the owner edits it by hand: its guard group `{}` denies agents",
    EditRule.ASK: "a guard path (group `{}`): an agent edits it on a branch, the owner merges",
    EditRule.APPEND: "a record (group `{}`): an addition passes, a change goes to the owner",
}
NOT_GUARDED = "not a guard path: an agent edits it"
REFUSED, STUCK = 2, 3
JUSTFILE = "justfile"
IMPACT_HEADING = "### Impact triggers"
LOCK = ".lock"
TEMPORARY = ".upgrade-"


@dataclass(frozen=True)
class Change:
    before: bytes | None
    after: bytes


@dataclass(frozen=True)
class AgentFinding(Finding):
    fix: Agent
    owed: bool = False


@dataclass(frozen=True)
class OwnerFinding(Finding):
    fix: Owner
    owed: bool = False


@dataclass(frozen=True)
class Plan:
    old: str
    new: str
    changes: dict[str, Change]
    done: dict[str, list[str]]
    agent: list[AgentFinding]
    owner: list[OwnerFinding]
    was: str
    now: str
    waiting: tuple[str, ...] = ()
    approved: int = 0
    shallow: bool = False
    branch: str | None = None
    head: str = ""
    owes: bool = False
    workflow_diffs: tuple[tuple[str, str], ...] = ()
    opt_ins: tuple[tuple[str, str], ...] = ()
    offered: tuple[AgentFinding | OwnerFinding, ...] = ()

    @property
    def edits(self) -> int:
        return sum(len(did) for did in self.done.values())

    @property
    def left(self) -> int:
        return len(self.agent) + len(self.owner)

    @property
    def items(self) -> list[AgentFinding | OwnerFinding]:
        return [*self.agent, *self.owner]

    @property
    def red(self) -> list[AgentFinding | OwnerFinding]:
        return [finding for finding in self.items if not finding.owed]

    @property
    def owing(self) -> int:
        return self.left - len(self.red)


@dataclass(frozen=True)
class Refused:
    reason: str


@dataclass(frozen=True)
class Stuck:
    findings: list[Finding]


def standing(root: Path, plugin: Path) -> str:
    pin = plugin_pin.pinned(gatelib.read_text(root / gatelib.BINDING))
    if pin is not None:
        return f"{pin.version} at {pin.commit[:SHORT]}"
    commits = sorted(plugin_pin.ci_commits(root))
    if not commits:
        return "no plugin pinned"
    named = ", ".join(f"{version_at(plugin, commit)}at {commit[:SHORT]}" for commit in commits)
    if len(commits) == 1:
        return f"{named} (CI checks it out; the binding pins nothing)"
    return f"{named} (CI checks them all out; the binding pins nothing)"


def version_at(plugin: Path, commit: str) -> str:
    shown = gatelib.show(plugin, commit, str(plugin_pin.MANIFEST))
    try:
        version = json.loads(shown or "").get("version")
    except (ValueError, AttributeError):
        return ""
    return f"{version} " if isinstance(version, str) else ""


def refusal(root: Path, plugin: Path) -> str | None:
    if gatelib.git(root, "rev-parse", "--is-inside-work-tree") != "true":
        return f"{root} is not a git work tree: the upgrade copies what git sees"
    if not (root / gatelib.BINDING).is_file():
        return f"{root / gatelib.BINDING} is missing: adopt the method first (/ratchet:adopt)"
    commit = plugin_pin.commit_of(plugin)
    if commit in (None, plugin_pin.UNREADABLE):
        return (
            f"the plugin at {plugin} has no commit to pin: it is a copy without history, or git"
            " cannot read it; run the upgrade from a clone of the plugin"
        )
    pin = plugin_pin.pinned(gatelib.read_text(root / gatelib.BINDING))
    standing_now = plugin_pin.relation(pin, plugin)
    if pin is not None and standing_now is plugin_pin.Relation.OLDER:
        return (
            f"the plugin in use is {plugin_pin.in_use(plugin)}, older than the {pin.version} at"
            f" {pin.commit} that the binding pins: update the plugin and run this again"
        )
    if pin is not None and standing_now is plugin_pin.Relation.UNORDERED:
        return (
            f"the plugin in use is {plugin_pin.in_use(plugin)}, and which is newer than the"
            f" {pin.version} at {pin.commit} that the binding pins cannot be told: point the"
            " binding at the plugin you mean, or run this from the newer clone"
        )
    return None


class StuckError(Exception):
    def __init__(self, autos: list[Finding]) -> None:
        super().__init__("auto findings remain")
        self.autos = autos


class NotTextError(Exception):
    def __init__(self, name: str) -> None:
        super().__init__(f"{name} is not UTF-8 text, so the upgrade does not write it")


def inside(sandbox: Path, name: str) -> str:
    return str((sandbox / name).resolve().relative_to(sandbox.resolve()))


def pass_over(sandbox: Path, autos: list[Finding], done: dict[str, list[str]]) -> set[str]:
    fixes: dict[str, list[Auto]] = {}
    for path, fix in [(f.path, f.fix) for f in autos if isinstance(f.fix, Auto)]:
        fixes.setdefault(inside(sandbox, path), []).append(fix)
    changed = set()
    for name, wants in fixes.items():
        target = sandbox / name
        data = target.read_bytes() if target.is_file() else None
        for fix in wants:
            try:
                made = gatelib.edited(fix.want, data)
            except UnicodeDecodeError:
                raise NotTextError(name) from None
            if made is None:
                continue
            data = made
            changed.add(name)
            if fix.does not in done.setdefault(name, []):
                done[name].append(fix.does)
        if name in changed and data is not None:
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(data)
    return changed


@dataclass(frozen=True)
class Converged:
    touched: set[str]
    left: list[Finding]


def converge(sandbox: Path, done: dict[str, list[str]]) -> Converged:
    touched: set[str] = set()
    number = 0
    while True:
        number += 1
        found = conformance.findings(sandbox, owned=True)
        autos = [finding for finding in found if isinstance(finding.fix, Auto)]
        if not autos:
            return Converged(touched, found)
        changed = pass_over(sandbox, autos, done) if number < PASSES else set()
        if not changed:
            raise StuckError(autos)
        touched |= changed


def pinned_to(plugin: Path) -> Finding:
    line = plugin_pin.line_for(plugin)
    return Finding(
        str(gatelib.BINDING),
        "the pin moves to the plugin in use",
        Auto(f"pinned: {line}", plugin_pin.with_pin(line)),
    )


def workflow_diffs(sandbox: Path, plugin: Path) -> tuple[tuple[str, str], ...]:
    templates = plugin / "skills/adopt/templates" / conformance.WORKFLOWS
    reusable = plugin / "skills/adopt/templates/reusable" / conformance.WORKFLOWS
    commit = plugin_pin.commit_of(plugin) or conformance.PLUGIN_CHECKOUT_PLACEHOLDER
    diffs: list[tuple[str, str]] = []
    found = sorted(
        (*templates.glob("*.yml"), *templates.glob("*.yaml")),
        key=lambda path: path.name,
    )
    for template in found:
        project = sandbox / conformance.WORKFLOWS / template.name
        if not project.is_file():
            continue
        relative = f"{conformance.WORKFLOWS.as_posix()}/{template.name}"
        project_text = project.read_text(encoding="utf-8", errors="replace")
        chosen = (
            reusable / template.name
            if conformance.is_reusable_caller(template.name, project_text)
            else template
        )
        template_text = chosen.read_text(encoding="utf-8").replace(
            conformance.PLUGIN_CHECKOUT_PLACEHOLDER, commit
        )
        diff = list(
            difflib.unified_diff(
                template_text.splitlines(),
                project_text.splitlines(),
                fromfile=f"template/{relative}",
                tofile=relative,
                lineterm="",
            )
        )
        if diff:
            diffs.append((relative, "\n".join(diff)))
    return tuple(diffs)


def _has_build_opt_in(binding: str) -> bool:
    if build_cache.parse_build_spec(binding) is not None:
        return True
    line = build_cache.build_line(binding)
    return line is not None and build_cache.NONE_REASON.fullmatch(line.strip()) is not None


def _has_bound_build(justfile: str) -> bool:
    return any(
        justfile_text.BINDS
        not in justfile_text.code_of("\n".join(justfile_text.definition(justfile, name)))
        for name, exists in (
            ("build", justfile_text.defines_recipe(justfile, "build")),
            ("boot", justfile_text.defines_variable(justfile, "boot")),
        )
        if exists
    )


def _needs_adr0097(justfile: str) -> bool:
    code = justfile_text.code_of(justfile)
    needs_fuzz = justfile_text.defines_recipe(justfile, "fuzz") and not (
        justfile_text.runs(justfile, "fuzz", "parser_fuzz.py")
        or justfile_text.runs(justfile, "fuzz", "parser-fuzz")
    )
    needs_oracle = (
        "coverage_groups.py" in code or "coverage-groups" in code
    ) and "--check-unrecorded" not in code
    return needs_fuzz or needs_oracle


REPLACEABLE_HELPERS = ("with_pgroup.py", "staged_router.py", "mutation_plan.py")
HELPER_DIRS = ("scripts", "tools", "tools/gates")


def _replaceable_helpers(sandbox: Path) -> list[str]:
    return [
        f"{folder}/{name}"
        for folder in HELPER_DIRS
        for name in REPLACEABLE_HELPERS
        if (sandbox / folder / name).is_file()
    ]


def _v017_opt_ins(sandbox: Path, justfile: str) -> list[tuple[str, str]]:
    opt_ins: list[tuple[str, str]] = []
    if justfile_text.defines_variable(justfile, "tier0_gates") and not justfile_text.defines_recipe(
        justfile, "check-push"
    ):
        opt_ins.append(
            (
                "Forge-backed `check-push` (ADR 0113)",
                (
                    'add `push_gates := "<fast subset>"` and `check-push: plugin-pin`'
                    " (`{{parallel}} --partial --first {{tier0_gates}} {{serial0}} --"
                    " {{tier0_gates}} {{push_gates}}`) to `justfile` for a fast local"
                    " pre-push sanity check when forge CI is authoritative"
                ),
            )
        )
    thresholds = gatelib.read_text(sandbox / gatelib.THRESHOLDS) or ""
    if (
        "[ceilings.seconds]" in thresholds
        and "[ceilings.local_seconds]" not in thresholds
        and "[ceilings.ci_seconds]" not in thresholds
    ):
        opt_ins.append(
            (
                "Split local/CI ceilings (ADR 0114)",
                (
                    "add `[ceilings.local_seconds]` / `[ceilings.ci_seconds]` (and"
                    " `local_seconds` / `ci_seconds` / `cold_margin` under `[ceilings.loop]`)"
                    " in `quality/thresholds.toml` so warm local edits are not held to cold"
                    " CI runner ceilings"
                ),
            )
        )
    deep_workflow = sandbox / conformance.WORKFLOWS / "deep.yml"
    deep_text = gatelib.read_text(deep_workflow) or ""
    if (
        deep_workflow.is_file()
        and "--previous-deep" not in deep_text
        and not conformance.is_reusable_caller("deep.yml", deep_text)
    ):
        opt_ins.append(
            (
                "Docs-only `deep.yml` skip (`--previous-deep`, ADR 0114)",
                (
                    "pass `--previous-deep green|red|none` to `ci_jobs.py --deep` in"
                    " `.github/workflows/deep.yml` (with `fetch-depth: 2` on `shape`) so"
                    " docs-only pushes on `main` skip heavy Tier-2 gates fail-closed"
                ),
            )
        )
    _, simplifiable = ratchet_run.simplify_justfile(justfile)
    if simplifiable > 0:
        opt_ins.append(
            (
                "Justfile simplification (`ratchet_run.py`, ADR 0117)",
                (
                    f"{simplifiable} boilerplate plugin recipe lines can be collapsed onto"
                    " `{{ratchet_run}} <command>`: run"
                    ' `python3 "$RATCHET_PLUGIN_DIR/scripts/ratchet_run.py"'
                    " --simplify-justfile justfile`"
                ),
            )
        )
    helpers = _replaceable_helpers(sandbox)
    if helpers:
        joined_helpers = ", ".join(f"`{path}`" for path in helpers)
        opt_ins.append(
            (
                "Replaceable repo-local helper scripts (A2)",
                (
                    f"delete {joined_helpers} and call Ratchet's built-in copies under"
                    ' `"$RATCHET_PLUGIN_DIR/scripts/"` (or `ratchet_run.py`'
                    " `with-pgroup` / `staged-router` / `mutation-plan`)"
                ),
            )
        )
    agents_md = gatelib.read_text(sandbox / "AGENTS.md") or ""
    if "`pstack`" in agents_md and not (sandbox / ".agents/playbooks/ratchet.md").is_file():
        poteto = companions.ref("poteto_mode")
        tdd = companions.ref("tdd")
        opt_ins.append(
            (
                "Aligned `poteto-mode` playbook (`.agents/playbooks/ratchet.md`)",
                (
                    "copy `skills/adopt/templates/.agents/playbooks/ratchet.md` into"
                    f" `.agents/playbooks/ratchet.md` so paired `{poteto}`"
                    f" builds follow Ratchet's branch, PR, `{tdd}`, architecture,"
                    " and merge-judge rules without fighting guards"
                ),
            )
        )
    return opt_ins


def available_opt_ins(sandbox: Path) -> tuple[tuple[str, str], ...]:
    binding = gatelib.read_text(sandbox / gatelib.BINDING) or ""
    justfile = gatelib.read_text(sandbox / JUSTFILE) or ""
    opt_ins: list[tuple[str, str]] = []
    if not _has_build_opt_in(binding) and _has_bound_build(justfile):
        opt_ins.append(
            (
                "Build cache (`- Build:`, ADR 0095)",
                (
                    "declare `- Build: gate `build`; caches `<path>`; cold <N>s; warm <N>s;"
                    " reuse moved | shared `ENV=dir` | none: <reason>; consumers `<gate>`, ...;"
                    " env `KEY=value`, ...`"
                    " (e.g. `- Build: gate `build`; caches `.next`; cold 45s; warm 5s;"
                    " reuse moved; consumers `smoke`, `a11y``)"
                    " under `## Speed` in `docs/process/binding.md` to enable build-once consumer"
                    " ordering (`parallel.py`), worktree/bite cache seeding (`drain.py`,"
                    " `project_bite.py`), and `COLD_BUILD` detection"
                ),
            )
        )
    has_suites_or_tier2 = suites.table(binding) is not None or justfile_text.defines_variable(
        justfile, "tier2_gates"
    )
    if has_suites_or_tier2 and not markdown_text.has_section(binding, IMPACT_HEADING):
        opt_ins.append(
            (
                "Impact triggers (`### Impact triggers`, ADR 0096)",
                (
                    "add a `### Impact triggers` table (`Sources | Suite | Tests`) under `## Tests`"
                    " in `docs/process/binding.md` so `changed_tests.py` runs impacted tier-2 tests"
                    " in tier 1 when shared source files change"
                ),
            )
        )
    if (sandbox / gatelib.THRESHOLDS).is_file() and loop_budget.budget_of(sandbox) is None:
        opt_ins.append(
            (
                "CI loop budget (`[ceilings.loop]`, ADR 0088)",
                (
                    "declare `[ceilings.loop]` with `seconds = <N>` in `quality/thresholds.toml`"
                    " so `parallel.py --budget loop` and the CI `loop` job enforce the PR"
                    " feedback-loop ceiling"
                ),
            )
        )
    if _needs_adr0097(justfile):
        opt_ins.append(
            (
                "Adversarial parser fuzz & coverage oracle (ADR 0097)",
                (
                    "wire `scripts/parser_fuzz.py` (12-case adversarial corpus) into `fuzz` or"
                    " parser gates and pass `--check-unrecorded` to `scripts/coverage_groups.py`"
                    " to catch omitted executable files in absolute coverage groups"
                ),
            )
        )
    opt_ins.extend(_v017_opt_ins(sandbox, justfile))
    opt_ins.extend(_v023_opt_ins(binding, justfile))
    opt_ins.extend(_v028_opt_ins(sandbox, justfile))
    return tuple(opt_ins)


FAST_PUSH_THRESHOLD = 5.0
FAST_PUSH_RECENT = 10


def fast_check_push_candidates(sandbox: Path, justfile: str) -> list[tuple[str, float]]:
    if not (
        justfile_text.defines_variable(justfile, "tier1_gates")
        and justfile_text.defines_variable(justfile, "push_gates")
        and justfile_text.defines_recipe(justfile, "check-push")
    ):
        return []
    push = frozenset(justfile_text.listed(justfile, "push_gates"))
    unpromoted = frozenset(
        gate for gate in justfile_text.listed(justfile, "tier1_gates") if gate not in push
    )
    timing = sandbox / runrecord.TIMING
    if not unpromoted or not timing.is_file():
        return []
    times: dict[str, list[float]] = {}
    for rec in runrecord.read(timing, window=runrecord.TAIL_WINDOW):
        if "kind" in rec or rec.get("status") not in ("green", "unbounded"):
            continue
        if rec.get("exit", 0) != 0:
            continue
        key = rec.get("key")
        seconds = loop_budget.finite_seconds(rec.get("seconds"))
        if isinstance(key, str) and key in unpromoted and seconds is not None and seconds > 0:
            times.setdefault(key, []).append(seconds)
    candidates = [
        (gate, round(median, 3))
        for gate, samples in times.items()
        if (median := statistics.median(samples[-FAST_PUSH_RECENT:])) < FAST_PUSH_THRESHOLD
    ]
    return sorted(candidates, key=lambda item: (item[1], item[0]))


def _v028_opt_ins(sandbox: Path, justfile: str) -> list[tuple[str, str]]:
    candidates = fast_check_push_candidates(sandbox, justfile)
    if not candidates:
        return []
    listed = ", ".join(f"`{gate}` ({seconds:.1f}s)" for gate, seconds in candidates)
    return [
        (
            "Fast Tier-1 gates for `check-push`",
            (
                f"{listed} average under {FAST_PUSH_THRESHOLD:g}s in `.ratchet/timing.jsonl`"
                " and are not yet in `push_gates`; consider promoting them into `push_gates`"
                " in `justfile` so `just check-push` catches them locally before push"
            ),
        )
    ]


def _v023_opt_ins(binding: str, justfile: str) -> list[tuple[str, str]]:
    opt_ins: list[tuple[str, str]] = []
    code = justfile_text.code_of(justfile)
    uses_report = "scripts/report.py" in code or "ci report" in code
    if uses_report and "--reuse-tree" not in code:
        opt_ins.append(
            (
                "Local shared-report reuse (`report.py --reuse-tree`)",
                (
                    "pass `--reuse-tree` (and optional `--input <path[:.ext,...]>` specs for"
                    " multi-stack repos) to `scripts/report.py` readers so unchanged standalone"
                    " local gate runs skip re-running shared producers (auto-bypassed in CI and"
                    " `RATCHET_BITING`)"
                ),
            )
        )
    if (
        "scripts/gate_cache.py" not in code
        and "ci gate-cache" not in code
        and justfile_text.defines_variable(justfile, "tier0_gates")
    ):
        opt_ins.append(
            (
                "Content-addressed local gate cache (`scripts/gate_cache.py`)",
                (
                    "wrap slow whole-tree local gates with `scripts/gate_cache.py --key <gate>"
                    " --input <path[:.ext,...]> -- <cmd>` (auto-bypassed in CI; stays active"
                    " under `RATCHET_BITING` so `just bite` proves input completeness)"
                ),
            )
        )
    if (
        uses_report
        and "scripts/junit_slice.py" not in code
        and "quality junit-slice" not in code
        and "## Shared reports" in binding
    ):
        opt_ins.append(
            (
                "Shared JUnit safeguard slicing (`scripts/junit_slice.py`)",
                (
                    "read safeguard gate verdicts directly from the shared `suite` JUnit XML"
                    " report with `scripts/junit_slice.py --report <xml> --match <prefix>`"
                    " (keeping direct narrow execution when explicit paths are passed for bites)"
                ),
            )
        )
    return opt_ins


def typed_findings(found: list[Finding], owed_ids: set[int]) -> list[AgentFinding | OwnerFinding]:
    return [
        *(
            AgentFinding(f.path, f.problem, f.fix, f.rule, f.identity, f.stops, id(f) in owed_ids)
            for f in found
            if isinstance(f.fix, Agent)
        ),
        *(
            OwnerFinding(f.path, f.problem, f.fix, f.rule, f.identity, f.stops, id(f) in owed_ids)
            for f in found
            if isinstance(f.fix, Owner)
        ),
    ]


def split_findings(
    found: list[Finding], owed_ids: set[int]
) -> tuple[list[AgentFinding], list[OwnerFinding], tuple[AgentFinding | OwnerFinding, ...]]:
    agent: list[AgentFinding] = []
    owner: list[OwnerFinding] = []
    offered: list[AgentFinding | OwnerFinding] = []
    for finding in typed_findings(found, owed_ids):
        if finding.identity in conformance.OFFERED:
            offered.append(finding)
        elif isinstance(finding, AgentFinding):
            agent.append(finding)
        else:
            owner.append(finding)
    return agent, owner, tuple(offered)


def plan(root: Path, plugin: Path) -> Plan | Refused | Stuck:
    reason = refusal(root, plugin)
    if reason is not None:
        return Refused(reason)
    done: dict[str, list[str]] = {}
    changes: dict[str, Change] = {}
    with tempfile.TemporaryDirectory(prefix="ratchet-upgrade-") as scratch:
        sandbox = Path(scratch) / "tree"
        try:
            foreign = conformance.copied(root, sandbox)
            touched = pass_over(sandbox, [pinned_to(plugin)], done)
            first = converge(sandbox, done)
            base = owed.next_base(root)
            owed_touched = pass_over(
                sandbox,
                owing(
                    root,
                    sandbox,
                    first.left,
                    plugin=plugin,
                    base=BaseCheck(base, matches_base(root, base, foreign)),
                ),
                done,
            )
            touched |= first.touched | owed_touched
            converged = converge(sandbox, done) if owed_touched else first
        except StuckError as error:
            return Stuck(error.autos)
        except NotTextError as error:
            return Refused(str(error))
        except UnicodeDecodeError as error:
            return Refused(
                f"a file the checks read is not UTF-8 text, so nothing is written: {error}"
            )
        for name in sorted(touched | converged.touched):
            before = (root / name).read_bytes() if (root / name).is_file() else None
            changes[name] = Change(before, (sandbox / name).read_bytes())
        reason = (
            (unwritable(root, changes, foreign) or unreadable(root, sandbox)) if changes else None
        )
        if reason is not None:
            return Refused(reason)
        _, held = conformance.owed_split(sandbox, converged.left)
        waiting = tuple(conformance.not_running(sandbox, converged.left))
        owed_found = [finding for finding in held if finding.identity not in conformance.OFFERED]
        approved = sum(editor(sandbox, f.path) != NOT_GUARDED for f in owed_found)
        agent, owner, offered = split_findings(converged.left, {id(f) for f in owed_found})
        owes = bool(owed.read(sandbox).entries)
        diffs = workflow_diffs(sandbox, plugin)
        opt_ins = available_opt_ins(sandbox)
    return Plan(
        old=standing(root, plugin),
        new=plugin_pin.in_use(plugin),
        changes=changes,
        done={name: did for name, did in done.items() if name in changes},
        agent=agent,
        owner=owner,
        was=version_now(root, plugin),
        now=plugin_pin.version_of(plugin) or "an unknown version",
        waiting=waiting,
        approved=approved,
        shallow=gatelib.git(root, "rev-parse", "--is-shallow-repository") == "true"
        and base == gatelib.git(root, "rev-parse", "--verify", "-q", "HEAD"),
        branch=gatelib.git(root, "symbolic-ref", "--short", "-q", "HEAD"),
        head=str(gatelib.git(root, "rev-parse", "--verify", "-q", "HEAD"))[:12],
        owes=owes,
        workflow_diffs=diffs,
        opt_ins=opt_ins,
        offered=offered,
    )


@dataclass(frozen=True)
class BaseCheck:
    commit: str | None
    matches: bool = False


def matches_base(root: Path, base: str | None, foreign: dict[str, str]) -> bool:
    if base is None or foreign:
        return False
    if gatelib.git(root, "rev-parse", "--verify", "-q", "HEAD") != base:
        return False
    if gatelib.git(root, "status", "--porcelain=v1", "--untracked-files=normal") != "":
        return False
    home = root.resolve()
    return all(
        gatelib.git(root, "ls-files", "--error-unmatch", "--", str(path.relative_to(root)))
        is not None
        for path in conformance.justfile_paths(root)
        if path.resolve().is_relative_to(home)
    )


def owing(
    root: Path,
    sandbox: Path,
    left: list[Finding],
    *,
    plugin: Path,
    base: BaseCheck,
) -> list[Finding]:
    commit = base.commit
    before = gatelib.show(root, commit, str(gatelib.BINDING)) if commit else None
    after = gatelib.read_text(sandbox / gatelib.BINDING)
    pin = owed.moved(before, after, floor=plugin_pin.version_of(plugin))
    if pin is None:
        return []
    held = owed.parse(gatelib.show(root, commit, str(owed.LEDGER)) if commit else None).entries
    brought, edits = owed.brought(
        held, owed.read(sandbox).entries, gatelib.renamed(root, commit) if commit else {}
    )
    mine = sorted(entry for entry in brought.elements() if entry.rule not in owed.GATE_RULES)
    undated = [
        (entry, was.since)
        for entry, was in edits
        if entry.since != was.since and entry.rule not in owed.GATE_RULES
    ]
    red, _ = conformance.owed_split(sandbox, left)
    allowed = (
        Counter(key for key in (finding.key() for finding in red) if not owed.never(key))
        if base.matches
        else red_at_base(root, commit, plugin)
    )
    added = []
    for key in [*(finding.key() for finding in red), *(entry.key for entry in mine)]:
        if allowed[key] > 0 and not owed.never(key):
            allowed[key] -= 1
            added.append(owed.Entry(key[1], key[0], key[2], pin.version))
    dropped = sorted((Counter(e.key for e in mine) - Counter(e.key for e in added)).elements())
    does = []
    if added:
        count = len(added)
        things = "thing" if count == 1 else "things"
        does.append(f"write down {count} {things} owed since {pin.version}")
    if dropped:
        count = len(dropped)
        does.append(
            f"drop {count} {'entry' if count == 1 else 'entries'} this change brought, which one"
            f" upgrade from the gate's base {str(commit)[:12]} would not write: "
            + "; ".join(f"'{problem}' for {path} ({rule})" for rule, path, problem in dropped)
        )
    if undated:
        count = len(undated)
        does.append(
            f"set back the since of {count} {'entry' if count == 1 else 'entries'} the gate's base"
            f" {str(commit)[:12]} holds, to the since it holds there: "
            + "; ".join(
                f"'{e.problem}' for {e.path} ({e.rule}) from '{e.since}' to '{since}'"
                for e, since in undated
            )
        )
    if not does:
        return []
    restored = [replace(entry, since=since) for entry, since in undated]
    gone = [*mine, *(entry for entry, _ in undated)]
    want = owed.recorded([*added, *restored], gone)
    return [Finding(str(owed.LEDGER), "", Auto("; ".join(does), want))]


def red_at_base(root: Path, base: str | None, plugin: Path) -> Counter[owed.Key]:
    if base is None:
        return Counter()
    with tempfile.TemporaryDirectory(prefix="ratchet-base-") as scratch:
        tree = Path(scratch) / "tree"
        gatelib.export(root, base, tree)
        pass_over(tree, [pinned_to(plugin)], {})
        left = converge(tree, {}).left
        red, _ = conformance.owed_split(tree, left)
    return Counter(key for key in (finding.key() for finding in red) if not owed.never(key))


def version_now(root: Path, plugin: Path) -> str:
    pin = plugin_pin.pinned(gatelib.read_text(root / gatelib.BINDING))
    if pin is not None:
        return pin.version
    versions = sorted(
        {version_at(plugin, commit).strip() for commit in plugin_pin.ci_commits(root)}
    )
    return " and ".join(version for version in versions if version) or "an unpinned version"


def joined(names: list[str]) -> str:
    *head, last = names
    return f"{', '.join(head)} and {last}" if head else last


def unwritable(root: Path, changes: dict[str, Change], foreign: dict[str, str]) -> str | None:
    names = write_order(changes)
    for name in names:
        for prefix, why in foreign.items():
            if name == prefix or name.startswith(f"{prefix}/"):
                return f"{name} {why}, so the upgrade does not write it"
        if conformance.under_guards(name):
            return f"{name} is under guards/, which the upgrade never writes"
    asked = ("-c", "core.quotepath=off", "check-ignore", "--", *names)
    ignored = gatelib.git_checked(root, *asked, ok=(0, 1)).splitlines()
    if ignored:
        return (
            f"git ignores {joined(ignored)}, so the upgrade, which reads only what git sees, would"
            " write there unread and the change would not carry it; track it (`git add -f`) or"
            " stop ignoring it, then run this again"
        )
    return None


def unreadable(root: Path, sandbox: Path) -> str | None:
    just = shutil.which("just")
    if just is None:
        return None

    def error(tree: Path) -> str | None:
        done = subprocess.run(
            [just, "--justfile", str(tree / JUSTFILE), "--list"],
            capture_output=True,
            text=True,
            check=False,
        )
        return done.stderr.strip().splitlines()[0] if done.returncode else None

    planned = error(sandbox)
    if planned is None or error(root) is not None:
        return None
    return f"`just` cannot read the planned justfile, so nothing is written: {planned}"


def write_order(changes: dict[str, Change]) -> list[str]:
    binding = str(gatelib.BINDING)
    return sorted(changes, key=lambda name: (name == binding, name))


def write_atomically(path: Path, data: bytes, holder: Path) -> None:
    gatelib.atomic_write_bytes(path, data, directory=holder, prefix=TEMPORARY, preserve_mode=True)


def apply(root: Path, changes: dict[str, Change]) -> None:
    if not changes:
        return
    holder = gatelib.state_dir(root) / "upgrade"
    holder.mkdir(exist_ok=True)
    with (holder / LOCK).open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        for left in holder.glob(f"{TEMPORARY}*"):
            left.unlink()
        for name in write_order(changes):
            write_atomically(root / name, changes[name].after, holder)


def editor(root: Path, path: str) -> str:
    try:
        manifest = parse(gatelib.read_text(root / MANIFEST) or "")
    except ManifestError:
        manifest = None
    if manifest is None or not manifest.groups:
        return f"{MANIFEST} does not say who edits it"
    group = manifest.group_below(path.split(" ", maxsplit=1)[0])
    if group is None:
        return NOT_GUARDED
    return EDITORS[group.edit].format(group.name)


def by_file(found: list[Kept]) -> dict[str, list[Kept]]:
    files: dict[str, list[Kept]] = {}
    for finding in found:
        files.setdefault(finding.path, []).append(finding)
    return files


def describe(fix: Agent | Owner) -> list[str]:
    if isinstance(fix, Owner):
        lines = [
            f"{BODY}assumed: {fix.assumed}",
            f"{BODY}settled by the owner's answer to: {fix.ask}",
        ]
        lines += [f"{BODY}seen: {line}" for line in fix.evidence]
        return lines + [f"{BODY}then: {line}" for line in fix.then]
    lines = [f"{BODY}{line}" if line else "" for line in fix.start]
    return lines + [f"{BODY}then: {line}" for line in fix.then]


def items_block(root: Path, title: str, found: list[AgentFinding | OwnerFinding]) -> str:
    lines = [title]
    for path, items in by_file(found).items():
        lines.append(f"  {path}: {editor(root, path)}")
        for item in items:
            lines += [f"    - {item.problem}", *describe(item.fix)]
    return "\n".join(lines)


def moved_lines(change: Change) -> list[str]:
    text = change.after.decode("utf-8", errors="replace")
    kept = conformance.moved_items((change.before or b"").decode("utf-8", errors="replace"))
    return [line for line in conformance.moved_items(text) if line not in kept]


def workflow_diffs_block(diffs: tuple[tuple[str, str], ...]) -> str:
    lines = [
        (
            "Workflow differences against the current templates "
            "(review for fixed cache keys or steps):"
        )
    ]
    for path, diff in diffs:
        lines.append(f"  {path}")
        lines += [f"    {line}" for line in diff.splitlines()]
    return "\n".join(lines)


def opt_ins_block(opt_ins: tuple[tuple[str, str], ...]) -> str:
    lines = ["Available opt-in capabilities (not yet configured in this project):"]
    for title, guidance in opt_ins:
        lines.append(f"  - {title}: {guidance}")
    return "\n".join(lines)


def changes_block(result: Plan, *, applied: bool) -> str:
    verb = "Wrote" if applied else "Would write"
    hint = "" if applied else " (run with --apply)"
    lines = [f"{verb} {len(result.changes)} files{hint}:"]
    for name in write_order(result.changes):
        lines.append(f"  {name}")
        lines += [f"    - {did}" for did in result.done.get(name, [])]
        moved = moved_lines(result.changes[name]) if name in INSTRUCTION_FILES else []
        if moved:
            lines.append(f"    - moved to '{conformance.MOVED}' for the owner to read:")
            lines += [f"      {line}" for line in moved]
    return "\n".join(lines)


def render(root: Path, result: Plan, *, applied: bool) -> str:
    blocks = [f"upgrade: {root} from {result.old} to {result.new}."]
    if result.changes:
        blocks.append(changes_block(result, applied=applied))
    if result.red:
        title = (
            "Red until fixed (no owed entry excuses these, and only a change that moves the pin"
            " adds one):"
        )
        blocks.append(items_block(root, title, result.red))
    owing = [finding for finding in result.items if finding.owed]
    if owing:
        title = f"Owed, none of them red, for an agent to work through ({owed.LEDGER}):"
        blocks.append(items_block(root, title, owing))
    if result.offered:
        title = f"Offered (optional, not in {owed.LEDGER}):"
        blocks.append(items_block(root, title, list(result.offered)))
    if result.opt_ins:
        blocks.append(opt_ins_block(result.opt_ins))
    if result.workflow_diffs:
        blocks.append(workflow_diffs_block(result.workflow_diffs))
    blocks += [summary(root, result, applied=applied), plain(result, applied=applied)]
    return "\n\n".join(blocks) + "\n"


def summary(root: Path, result: Plan, *, applied: bool) -> str:
    counts = (
        f"{result.owing} items are owed, {len(result.red)} red, and {len(result.offered)} offered"
        if result.offered
        else f"{result.owing} items are owed and {len(result.red)} red"
    )
    left = (
        f"{counts}; {len(result.owner)} of them hold an assumption until the owner says otherwise."
    )
    if not result.changes:
        return f"upgrade: nothing to write. {left}"
    verb = "wrote" if applied else "would write"
    text = f"upgrade: {verb} {result.edits} edits in {len(result.changes)} files. {left}"
    if any(editor(root, name) != NOT_GUARDED for name in result.changes):
        text += (
            " The change touches guard paths, so the merge judge leaves the merge to the owner:"
            " commit it as one change. An owed item needs no edit before it merges."
        )
    return text


def plain(result: Plan, *, applied: bool) -> str:
    moves = "moves" if applied else "would move"
    made = "made" if applied else "would make"
    if not result.changes:
        text = f"This project is on Ratchet {result.now}, and the upgrade has nothing to change."
    else:
        changes = "change" if result.edits == 1 else "changes"
        files = "file" if len(result.changes) == 1 else "files"
        text = (
            f"This project {moves} from Ratchet {result.was} to {result.now}. The upgrade {made}"
            f" {result.edits} {changes} in {len(result.changes)} {files}."
        )
    if result.owing:
        text += " " + owing_words(result.owing, approved=result.approved)
    if result.red:
        count = len(result.red)
        text += f" {count} {'thing stops' if count == 1 else 'things stop'} a merge until fixed."
    lines = ["In plain words:", text]
    if result.waiting:
        lines.append(f"Checks that do not run until then: {', '.join(result.waiting)}.")
    if result.shallow:
        lines.append("The history is shallow, and the owed ledger was measured against HEAD.")
    assumed = list(dict.fromkeys(finding.fix.assumed for finding in result.owner))
    if assumed:
        lines += ["Assumed until you say otherwise:", *(f"- {line}" for line in assumed)]
    if str(owed.LEDGER) in result.changes or (result.changes and result.owes):
        lines.append(
            f"Commit this on {result.branch}; to commit it on another branch, run the upgrade"
            " again there first."
            if result.branch
            else f"Commit this on the detached HEAD at {result.head}; to commit it on a branch,"
            " run the upgrade again there first."
        )
    if result.changes:
        lines.append("Your one step is the merge.")
    return "\n".join(lines)


def owing_words(count: int, *, approved: int) -> str:
    things = "thing" if count == 1 else "things"
    text = (
        f"The project owes {count} {things} since the upgrade. None of them turns a check red or"
        " stops a merge, and between upgrades the list only gets shorter. Nothing fixes them by"
        " itself: ask an agent to."
    )
    if approved:
        files = "Each is in a guard path" if approved >= count else f"{approved} are in guard paths"
        text += (
            f" {files}: an agent can make all the fixes in one change on a branch, and you decide"
            " at that one merge."
        )
    return text


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(prog="upgrade.py")
    parser.add_argument("--root", type=Path, default=Path())
    parser.add_argument("--apply", action="store_true")
    parser.add_argument("--to-toml", action="store_true")
    options = parser.parse_args(argv[1:])
    root = options.root.resolve()
    if options.to_toml:
        return migrate_toml.run_cli(root, apply=options.apply)
    result = plan(root, plugin_pin.PLUGIN)
    if isinstance(result, Refused):
        print(f"upgrade: refused. {result.reason}")
        return REFUSED
    if isinstance(result, Stuck):
        print(
            "upgrade: the plan does not settle, which is a bug in the plugin; nothing was written."
        )
        for finding in result.findings:
            print(f"  {finding}")
        return STUCK
    if options.apply:
        apply(root, result.changes)
    print(render(root, result, applied=options.apply), end="")
    return 1 if result.red or (result.changes and not options.apply) else 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
