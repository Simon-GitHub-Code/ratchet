#!/usr/bin/env python3
from __future__ import annotations

import os
import re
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
    "bite-plantable": ("project_bite.py", ("--check-plantable",)),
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


SIMPLIFY_SKIP = frozenset(
    {
        "plugin-pin",
        "bite-all",
        "bite-changed",
        "bite-plantable",
        "parallel",
        "ci-jobs",
        "budget",
        "audit",
        "route",
        "upgrade",
        "with-pgroup",
        "staged-router",
        "mutation-plan",
        "test-counts",
    }
)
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
            if name not in SIMPLIFY_SKIP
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


def format_list() -> str:
    names = sorted((*COMMANDS, "guard-diff"))
    return "\n".join(names) + "\n"


def main(argv: Sequence[str]) -> int:
    args = list(argv[1:])
    if not args or args[0] in ("-h", "--help"):
        sys.stdout.write(
            "usage: ratchet_run.py [--list | --simplify-justfile PATH [--check]]"
            " <command> [args...]\n\n"
            "Available commands:\n"
            + "\n".join(f"  {name}" for name in sorted((*COMMANDS, "guard-diff")))
            + "\n"
        )
        return 0
    if args[0] == "--list":
        sys.stdout.write(format_list())
        return 0
    if args[0] == "--simplify-justfile" and args[1:]:
        return _run_simplify(args[1:])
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
