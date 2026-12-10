#!/usr/bin/env python3
from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path
from typing import TYPE_CHECKING

import gatelib
import runrecord

if TYPE_CHECKING:
    from collections.abc import Sequence

PLUGIN_ROOT = Path(__file__).resolve().parents[1]
SCRIPTS_DIR = PLUGIN_ROOT / "scripts"
HOOKS_DIR = PLUGIN_ROOT / "hooks"
TIMED_BY_RUNNER_ENV = "RATCHET_TIMED_BY_RUNNER"
BUDGET_GROUP_ENV = "RATCHET_BUDGET_GROUP"
SELF_TIMED_COMMANDS = frozenset({"parallel", "budget", "ci-jobs"})

REGISTRY: dict[str, tuple[str, tuple[str, ...], str]] = {
    "acceptance": ("acceptance.py", (), "Run acceptance checks against the served deliverable"),
    "adopt-floor": (
        "instant_floor.py",
        ("adopt",),
        "Adopt the 5-minute Instant Floor (Tier 0 and Day-1 unit tests)",
    ),
    "adr-tripwires": (
        "adr_tripwires.py",
        (),
        "Evaluate executable ADR tripwires and the two-fail loop-breaker",
    ),
    "already-proven": ("already_proven.py", (), "Check whether a commit is already proven in CI"),
    "anti-tautology": (
        "anti_tautology.py",
        (),
        "Detect tautological tests, duplicate oracles, and broken verifiers",
    ),
    "application-types": (
        "application_types.py",
        (),
        "Print the binding rows narrowed by application types",
    ),
    "attest": (
        "attest.py",
        (),
        "Sign and verify out-of-band review attestations and software assurance certificates",
    ),
    "audit": ("audit.py", (), "Run a read-only compliance scorecard across the repository"),
    "bite": ("bite.py", (), "Verify built-in plugin gates bite on planted faults"),
    "bite-all": ("project_bite.py", (), "Run every bound gate bite proof"),
    "bite-changed": ("project_bite.py", ("--changed",), "Run bite proofs for changed gates"),
    "bite-one": ("project_bite.py", ("--gate",), "Run bite proofs for named gates"),
    "bite-plantable": (
        "project_bite.py",
        ("--check-plantable",),
        "Verify every registered bite fault is statically plantable",
    ),
    "budget": ("budget.py", (), "Time a gate and judge it against quality/thresholds.toml"),
    "build-cache": ("build_cache.py", (), "Seed, inherit, or probe warm build caches"),
    "changed": ("changed.py", (), "Run a command with the merge base substituted for {base}"),
    "changed-tests": ("changed_tests.py", (), "Run tests impacted by changes since the merge base"),
    "change-size": ("change_size.py", (), "Check diff file and line counts against size ceilings"),
    "ci-jobs": ("ci_jobs.py", (), "Compute and run CI tier job groups"),
    "comments": ("comments.py", (), "Check changed files for prose comments"),
    "commits": ("commits.py", (), "Check commit subjects against the repository convention"),
    "companions": (
        "companions.py",
        (),
        "Detect optional companion plugins and verify playbooks",
    ),
    "conformance": ("conformance.py", (".",), "Check repository conformance to the Ratchet method"),
    "coverage-groups": (
        "coverage_groups.py",
        (),
        "Check or ratchet coverage groups against a coverage report",
    ),
    "criteria-digest": (
        "criteria_digest.py",
        (),
        "Compute the SHA-1 digest of a ticket or spec criteria section",
    ),
    "daemon": (
        "daemon.py",
        ("daemon",),
        "Manage the local incremental gate daemon and workspace graph",
    ),
    "documents": ("documents.py", (), "Inspect stale documentation citations and prune passes"),
    "drain": ("drain.py", (), "Drain queued feature worktrees through the merge judge"),
    "drift": ("drift.py", (), "Check repository docs and bindings for drift"),
    "dst": (
        "dst.py",
        (),
        "Run deterministic simulation tests with virtual clocks and fault schedules",
    ),
    "feature-preflight": (
        "feature_preflight.py",
        (),
        "Verify repository readiness before starting a feature",
    ),
    "flags": ("flags.py", (), "Validate declared feature flags in flags.toml"),
    "flags-expired": (
        "flags.py",
        ("--expired",),
        "Check for feature flags past their removal date",
    ),
    "fleet": ("fleet.py", ("fleet",), "Scan local and configured remote Ratchet repositories"),
    "forge-runs": ("forge_runs.py", (), "Inspect CI run status and loop budgets on the forge"),
    "formal": (
        "formal.py",
        (),
        "Initialize, check, render traces, and run deep formal verification engines",
    ),
    "formal-deep": (
        "formal_deep.py",
        (),
        "Run trace conformance, policy proofs, lockstep refinement, and conservation checks",
    ),
    "gate-cache": ("gate_cache.py", (), "Run a local gate with content-addressed caching"),
    "high-assurance": (
        "high_assurance_checks.py",
        (),
        "Run built-in error-envelope, wire-compat, SSRF, and bundle-budget checks",
    ),
    "holdout": (
        "holdout.py",
        (),
        "Manage blind spec-first holdout test locks and context",
    ),
    "hooks-install": ("hooks_install.py", (), "Install commit hooks for the repository"),
    "hooks-installed": ("hooks_installed.py", (), "Verify commit hooks are installed and answer"),
    "incidents": ("conformance.py", ("--incidents", "."), "Check incident records against bites"),
    "junit-slice": ("junit_slice.py", (), "Verify safeguard test subsets from a JUnit XML report"),
    "lane": ("lane.py", (), "Manage worktree execution lanes"),
    "load-smoke": ("load_smoke.py", (), "Run concurrent HTTP smoke requests against a service"),
    "markers": ("markers.py", (), "Check that marker comment counts did not rise"),
    "markers-staged": (
        "markers.py",
        ("--staged",),
        "Check staged changes so marker comment counts do not rise",
    ),
    "merge": ("merge.py", (), "Merge a verified branch through the merge judge"),
    "merge-ready": ("merge_ready.py", (), "Judge whether a branch is ready to merge"),
    "mutation-plan": ("mutation_plan.py", (), "Plan and shard mutation targets"),
    "mutation-survivors": (
        "mutation_survivors.py",
        (),
        "Judge mutation outcomes against the survivor register",
    ),
    "native-bin": ("ratchet_bin.py", (), "Resolve or verify the compiled Ratchet CLI binary"),
    "owed": ("owed.py", (), "Inspect and manage the upgrade owed ledger"),
    "parallel": ("parallel.py", (), "Run tier gates in parallel with timing and summaries"),
    "parser-fuzz": ("parser_fuzz.py", (), "Run adversarial parser fuzzing inputs"),
    "pins": ("pins.py", (), "Check workflow actions and images are pinned by digest"),
    "plugin-pin": ("plugin_pin.py", (), "Verify the active plugin tree matches binding.md"),
    "prose": ("prose.py", (), "Check docs and comments against GLOSSARY.md avoid terms"),
    "ratchet-lowered": ("lowered.py", (), "Verify no threshold in quality/thresholds.toml fell"),
    "red-gates": ("red_gates.py", (), "Inspect failing gates from recent timing records"),
    "report": ("report.py", (), "Produce and share a single-run report across reader gates"),
    "route": ("route.py", (), "Compute the next recommended action for this repository"),
    "run-time": ("run_time.py", (), "Inspect recorded run durations from timing records"),
    "safeguard-materialize": (
        "instant_floor.py",
        ("safeguard",),
        "Materialize newly triggered safeguards incrementally into ratchet.toml",
    ),
    "settings": ("settings_rules.py", ("--write",), "Write harness permission rules from manifest"),
    "settings-check": (
        "settings_rules.py",
        ("--check",),
        "Check harness permission rules match guards/manifest.toml",
    ),
    "shadow-adopt": (
        "shadow_mode.py",
        ("adopt-shadow",),
        "Baseline a brownfield repository into local-only Ratchet shadow mode",
    ),
    "shadow-enforce": (
        "shadow_mode.py",
        ("enforce",),
        "Flip a shadow-mode repository to enforced Ratchet from its recorded baseline",
    ),
    "shadow-report": (
        "shadow_mode.py",
        ("shadow-report",),
        "Evaluate and summarize local-only brownfield shadow-mode findings",
    ),
    "snapshots": ("snapshots.py", ("--write",), "Write effective tool config snapshots"),
    "snapshots-check": (
        "snapshots.py",
        ("--check",),
        "Check effective tool configs match quality/snapshots/",
    ),
    "split": ("split.py", (), "Check whether a feature ticket should split"),
    "staged-router": ("staged_router.py", (), "Filter staged files and route pre-commit commands"),
    "stats": ("fleet.py", ("stats",), "Show or record unified local-first telemetry stats"),
    "suppressions": ("suppressions.py", (), "Check suppression directives did not rise"),
    "suppressions-staged": (
        "suppressions.py",
        ("--staged",),
        "Check staged changes so suppression directives do not rise",
    ),
    "tcp-fault-proxy": ("tcp_fault_proxy.py", (), "Inject TCP faults for storage resilience tests"),
    "telemetry-sink": ("telemetry_sink.py", (), "Capture and verify OTLP telemetry spans and logs"),
    "test-counts": ("test_counts.py", (), "Verify collected test counts did not fall"),
    "test-stability": ("test_stability.py", (), "Run tests shuffled with fresh seeds"),
    "test-tamper": (
        "test_tamper.py",
        (),
        "Detect modified or deleted assertions in pre-existing tests",
    ),
    "tier2-projection": ("tier2_projection.py", (), "Project tier 2 suite runtime"),
    "timed": ("timed.py", (), "Run a command in its own process group under a timeout"),
    "triggers": ("triggers.py", (), "Check code triggers for owed safeguards and reviews"),
    "tui": (
        "daemon.py",
        ("tui",),
        "Render the live gate, ceiling, cache, owed, and guard dashboard",
    ),
    "universe": (
        "universe.py",
        (),
        "Verify every tracked product source file belongs to a declared group or exclusion",
    ),
    "upgrade": ("upgrade.py", (), "Plan or apply Ratchet plugin upgrades"),
    "watch-ci": ("watch_ci.py", (), "Watch forge CI runs for the active branch"),
    "with-pgroup": ("with_pgroup.py", (), "Run a command in a dedicated process group"),
    "with-service": ("with_service.py", (), "Boot a service on a free port and run a probe"),
}

COMMANDS: dict[str, tuple[str, tuple[str, ...]]] = {
    name: (script, defaults) for name, (script, defaults, _desc) in REGISTRY.items()
}

DESCRIPTIONS: dict[str, str] = {
    **{name: desc for name, (_script, _defaults, desc) in REGISTRY.items()},
    "guard-diff": "List guard paths changed since the merge base",
}

SIMPLIFY_ALLOW = frozenset(
    {
        "ratchet-lowered",
        "settings-check",
        "settings",
        "conformance",
        "triggers",
        "incidents",
        "merge-ready",
        "merge",
        "hooks-installed",
        "hooks-install",
        "snapshots",
        "snapshots-check",
        "suppressions",
        "suppressions-staged",
        "flags",
        "flags-expired",
        "commits",
        "markers",
        "markers-staged",
        "prose",
        "change-size",
        "bite-one",
        "universe",
    }
)


def plugin_version(plugin_root: Path = PLUGIN_ROOT) -> str:
    manifest = plugin_root / ".claude-plugin" / "plugin.json"
    try:
        data = json.loads(manifest.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return "unknown"
    version = data.get("version")
    return version if isinstance(version, str) and version else "unknown"


def resolve_command(name: str, extra: Sequence[str]) -> list[str] | None:
    if name == "guard-diff":
        return [
            sys.executable,
            "-E",
            "-s",
            "-B",
            "-P",
            "-c",
            (
                "import sys; sys.path.insert(0, sys.argv.pop(1)); "
                "from ratchet_guards import diff; sys.exit(diff.main())"
            ),
            str(HOOKS_DIR),
            "--root",
            ".",
            *extra,
        ]
    entry = COMMANDS.get(name)
    if entry is None:
        return None
    script, defaults = entry
    return [sys.executable, "-E", "-s", "-B", str(SCRIPTS_DIR / script), *defaults, *extra]


RATCHET_RUN_DECL = "ratchet_run := plugin_py + ' \"' + ratchet_plugin + '/scripts/ratchet_run.py\"'"
GUARD_DIFF_LINE = (
    "{{plugin_py}} -P -c 'import sys; sys.path.insert(0, sys.argv.pop(1)); "
    'from ratchet_guards import diff; sys.exit(diff.main())\' "{{ratchet_plugin}}/hooks" '
    "--root . || true"
)
RATCHET_PLUGIN_LINE = re.compile(r"^ratchet_plugin[ \t]*:=[^\n]*$", re.MULTILINE)
SIMPLIFY_ORDER: tuple[tuple[str, str, tuple[str, ...]], ...] = tuple(
    sorted(
        (
            (name, script, defaults)
            for name, (script, defaults) in COMMANDS.items()
            if name in SIMPLIFY_ALLOW
        ),
        key=lambda item: (-len(item[2]), item[0]),
    )
)


def _simplify_line(body: str) -> str | None:
    if body == GUARD_DIFF_LINE:
        return "{{ratchet_run}} guard-diff"
    if "|" in body or ";" in body:
        return None
    for name, script, defaults in SIMPLIFY_ORDER:
        prefix = f'{{{{plugin_py}}}} "{{{{ratchet_plugin}}}}/scripts/{script}"'
        target = f"{prefix} {' '.join(defaults)}" if defaults else prefix
        if body == target:
            return f"{{{{ratchet_run}}}} {name}"
        if body.startswith(f"{target} "):
            return f"{{{{ratchet_run}}}} {name}{body[len(target) :]}"
    return None


def simplify_justfile(text: str) -> tuple[str, int]:
    out: list[str] = []
    changed = 0
    for line in text.splitlines(keepends=True):
        stripped = line.lstrip(" \t")
        indent = line[: len(line) - len(stripped)]
        body = stripped.rstrip("\r\n")
        nl = stripped[len(body) :]
        replacement = _simplify_line(body) if indent else None
        if replacement is not None:
            out.append(f"{indent}{replacement}{nl}")
            changed += 1
        else:
            out.append(line)
    if changed == 0:
        return text, 0
    updated = "".join(out)
    if "ratchet_run :=" not in updated:
        if RATCHET_PLUGIN_LINE.search(updated):
            updated = RATCHET_PLUGIN_LINE.sub(
                lambda match: f"{match.group(0)}\n{RATCHET_RUN_DECL}", updated, count=1
            )
        else:
            updated = f"{RATCHET_RUN_DECL}\n{updated}"
    return updated, changed


def _run_simplify(args: Sequence[str]) -> int:
    target = Path(args[0])
    check_only = "--check" in args[1:]
    before = target.read_text(encoding="utf-8")
    after, count = simplify_justfile(before)
    if count == 0:
        sys.stdout.write(f"{target}: already simplified\n")
        return 0
    if check_only:
        sys.stdout.write(f"{target}: {count} lines can be simplified\n")
        return 1
    target.write_text(after, encoding="utf-8")
    sys.stdout.write(f"{target}: simplified {count} lines\n")
    return 0


def format_list(*, indent: str = "") -> str:
    names = sorted(DESCRIPTIONS)
    width = max(len(name) for name in names)
    return "\n".join(f"{indent}{name:<{width}}  {DESCRIPTIONS[name]}" for name in names) + "\n"


def _target_root(extra: Sequence[str]) -> Path:
    for idx, arg in enumerate(extra):
        if arg == "--root" and idx + 1 < len(extra):
            return Path(extra[idx + 1]).resolve()
        if arg.startswith("--root="):
            return Path(arg.split("=", 1)[1]).resolve()
    return Path.cwd().resolve()


def _timing_destination(
    name: str,
    root: Path,
    *,
    explicit: Path | None,
    disabled: bool,
) -> Path | None:
    if disabled or name in SELF_TIMED_COMMANDS:
        return None
    if explicit is not None:
        return explicit if explicit.is_absolute() else (root / explicit)
    if os.environ.get(TIMED_BY_RUNNER_ENV) or os.environ.get(BUDGET_GROUP_ENV):
        return None
    in_repo = (
        (root / ".git").exists()
        or (root / gatelib.STATE).is_dir()
        or (root / gatelib.BINDING).is_file()
    )
    return root / runrecord.TIMING if in_repo else None


def record_timing(dest: Path, *, key: str, seconds: float, exit_code: int, root: Path) -> None:
    record: dict[str, object] = {
        "key": key,
        "seconds": round(seconds, 3),
        "ceiling": None,
        "status": "unbounded" if exit_code == 0 else "failed",
        "exit": exit_code,
        "standalone": True,
        **runrecord.stamp(root),
    }
    runrecord.append(dest, record, root=root, who="ratchet-run")


def _parse_leading_options(args: list[str]) -> tuple[Path | None, bool, list[str], str | None]:
    explicit_timing: Path | None = None
    no_timing = False
    index = 0
    while index < len(args):
        arg = args[index]
        if arg == "--no-timing":
            no_timing = True
            index += 1
        elif arg == "--timing":
            if index + 1 >= len(args):
                return None, False, [], "ratchet-run: --timing requires a path\n"
            explicit_timing = Path(args[index + 1])
            index += 2
        elif arg.startswith("--timing="):
            explicit_timing = Path(arg.split("=", 1)[1])
            index += 1
        else:
            break
    return explicit_timing, no_timing, args[index:], None


def _handle_meta(args: list[str]) -> int | None:
    if not args or args[0] in ("-h", "--help"):
        sys.stdout.write(
            "usage: ratchet_run.py [--version | --list | --simplify-justfile PATH [--check]]"
            " [--timing PATH | --no-timing] <command> [args...]\n\n"
            "Available commands:\n" + format_list(indent="  ")
        )
        return 0
    if args[0] in ("-V", "--version"):
        sys.stdout.write(f"ratchet {plugin_version()}\n")
        return 0
    if args[0] == "--list":
        sys.stdout.write(format_list())
        return 0
    if args[0] == "--simplify-justfile" and args[1:]:
        return _run_simplify(args[1:])
    return None


def main(argv: Sequence[str]) -> int:
    explicit_timing, no_timing, args, opt_err = _parse_leading_options(list(argv[1:]))
    if opt_err is not None:
        sys.stderr.write(opt_err)
        return 2
    meta_exit = _handle_meta(args)
    if meta_exit is not None:
        return meta_exit
    name, extra = args[0], args[1:]
    cmd = resolve_command(name, extra)
    if cmd is None:
        sys.stderr.write(f"ratchet-run: unknown command '{name}' (use --list)\n")
        return 2
    env = {**os.environ, "RATCHET_PLUGIN_DIR": str(PLUGIN_ROOT)}
    started = time.monotonic()
    completed = subprocess.run(cmd, env=env, check=False)
    elapsed = time.monotonic() - started
    exit_code = 0 if (name == "guard-diff" and "--strict" not in extra) else completed.returncode
    root = _target_root(extra)
    dest = _timing_destination(name, root, explicit=explicit_timing, disabled=no_timing)
    if dest is not None:
        record_timing(dest, key=name, seconds=elapsed, exit_code=exit_code, root=root)
    return exit_code


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
