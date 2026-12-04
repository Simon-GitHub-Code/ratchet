#!/usr/bin/env python3
from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from collections.abc import Sequence

PLUGIN_ROOT = Path(__file__).resolve().parents[1]
SCRIPTS_DIR = PLUGIN_ROOT / "scripts"
HOOKS_DIR = PLUGIN_ROOT / "hooks"

COMMANDS: dict[str, tuple[str, tuple[str, ...]]] = {
    "plugin-pin": ("plugin_pin.py", ()),
    "ratchet-lowered": ("lowered.py", ()),
    "settings-check": ("settings_rules.py", ("--check",)),
    "settings": ("settings_rules.py", ("--write",)),
    "conformance": ("conformance.py", (".",)),
    "triggers": ("triggers.py", ()),
    "incidents": ("conformance.py", ("--incidents", ".")),
    "merge-ready": ("merge_ready.py", ()),
    "merge": ("merge.py", ()),
    "hooks-installed": ("hooks_installed.py", ()),
    "hooks-install": ("hooks_install.py", ()),
    "snapshots": ("snapshots.py", ("--write",)),
    "snapshots-check": ("snapshots.py", ("--check",)),
    "suppressions": ("suppressions.py", ()),
    "suppressions-staged": ("suppressions.py", ("--staged",)),
    "flags": ("flags.py", ()),
    "flags-expired": ("flags.py", ("--expired",)),
    "commits": ("commits.py", ()),
    "markers": ("markers.py", ()),
    "markers-staged": ("markers.py", ("--staged",)),
    "prose": ("prose.py", ()),
    "change-size": ("change_size.py", ()),
    "bite-all": ("project_bite.py", ()),
    "bite-changed": ("project_bite.py", ("--changed",)),
    "bite-one": ("project_bite.py", ("--gate",)),
    "audit": ("audit.py", ()),
    "route": ("route.py", ()),
    "upgrade": ("upgrade.py", ()),
    "parallel": ("parallel.py", ()),
    "ci-jobs": ("ci_jobs.py", ()),
    "budget": ("budget.py", ()),
    "with-pgroup": ("with_pgroup.py", ()),
    "staged-router": ("staged_router.py", ()),
    "mutation-plan": ("mutation_plan.py", ()),
    "test-counts": ("test_counts.py", ()),
}


def resolve_command(name: str, extra: Sequence[str]) -> list[str] | None:
    if name == "guard-diff":
        return [
            sys.executable,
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
    return [sys.executable, "-E", "-s", str(SCRIPTS_DIR / script), *defaults, *extra]


def format_list() -> str:
    names = sorted((*COMMANDS, "guard-diff"))
    return "\n".join(names) + "\n"


def main(argv: Sequence[str]) -> int:
    args = list(argv[1:])
    if not args or args[0] in ("-h", "--help"):
        sys.stdout.write(
            "usage: ratchet_run.py [--list] <command> [args...]\n\n"
            "Available commands:\n"
            + "\n".join(f"  {name}" for name in sorted((*COMMANDS, "guard-diff")))
            + "\n"
        )
        return 0
    if args[0] == "--list":
        sys.stdout.write(format_list())
        return 0
    name, extra = args[0], args[1:]
    cmd = resolve_command(name, extra)
    if cmd is None:
        sys.stderr.write(f"ratchet-run: unknown command '{name}' (use --list)\n")
        return 2
    env = {**os.environ, "RATCHET_PLUGIN_DIR": str(PLUGIN_ROOT)}
    completed = subprocess.run(cmd, env=env, check=False)
    if name == "guard-diff" and "--strict" not in extra:
        return 0
    return completed.returncode


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
