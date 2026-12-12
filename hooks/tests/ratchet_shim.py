from __future__ import annotations

import sys
from typing import TYPE_CHECKING

from tests.support import PLUGIN_ROOT

if TYPE_CHECKING:
    from pathlib import Path

SHIM_BODY = """#!{python}
import os
import sys
from pathlib import Path

PLUGIN = Path({plugin!r})
SCRIPTS = PLUGIN / "scripts"
TOP = {{
    "check": "parallel.py",
    "merge-ready": "merge_ready.py",
    "plugin-pin": "plugin_pin.py",
    "triggers": "triggers.py",
    "owed": "owed.py",
    "conformance": "conformance.py",
    "upgrade": "upgrade.py",
    "documents": "documents.py",
    "questions": "questions.py",
    "timed": "timed.py",
    "expect-outputs": "expect_outputs.py",
    "fault-proxy": "tcp_fault_proxy.py",
    "quotes": "quotes.py",
    "drift": "drift.py",
    "run-time": "run_time.py",
    "telemetry-sink": "telemetry_sink.py",
    "application-types": "application_types.py",
    "criteria-digest": "criteria_digest.py",
    "help": "help_cmd.py",
}}
GROUPS = {{
    "gate": {{
        "commits": "commits.py",
        "flags": "flags.py",
        "pins": "pins.py",
        "markers": "markers.py",
        "suppressions": "suppressions.py",
        "prose": "prose.py",
        "ratchet-lowered": "lowered.py",
        "guard-diff": "guard_diff.py",
        "change-size": "change_size.py",
        "snapshots": "snapshots.py",
        "settings": "settings_rules.py",
        "hooks-installed": "hooks_installed.py",
        "hooks-install": "hooks_install.py",
        "comments": "comments.py",
    }},
    "ci": {{
        "jobs": "ci_jobs.py",
        "budget": "budget.py",
        "forge-runs": "forge_runs.py",
        "already-proven": "already_proven.py",
        "cache-restore": "cache_restore.py",
        "report": "report.py",
        "red-gates": "red_gates.py",
        "changed": "changed.py",
        "with-service": "with_service.py",
        "gate-cache": "gate_cache.py",
    }},
    "quality": {{
        "coverage-groups": "coverage_groups.py",
        "mutation-plan": "mutation_plan.py",
        "mutation-survivors": "mutation_survivors.py",
        "changed-tests": "changed_tests.py",
        "test-counts": "test_counts.py",
        "test-stability": "test_stability.py",
        "junit-slice": "junit_slice.py",
        "high-assurance": "high_assurance.py",
        "anti-tautology": "anti_tautology.py",
        "test-tamper": "test_tamper.py",
        "holdout": "holdout.py",
        "universe": "universe.py",
        "adr-tripwires": "adr_tripwires.py",
        "load-smoke": "load_smoke.py",
        "parser-fuzz": "parser_fuzz.py",
    }},
}}
args = sys.argv[1:]
if not args:
    sys.exit(2)
cmd, rest = args[0], args[1:]
if cmd == "bite":
    if "--self" in rest:
        script = "bite.py"
        rest = [a for a in rest if a != "--self"]
    else:
        script = "project_bite.py"
elif cmd in TOP:
    script = TOP[cmd]
elif cmd in GROUPS and rest and rest[0] in GROUPS[cmd]:
    script = GROUPS[cmd][rest[0]]
    rest = rest[1:]
else:
    sys.stderr.write(f"ratchet-shim: unknown command: {{' '.join(args)}}\\n")
    sys.exit(2)
target = str(SCRIPTS / script)
os.execv(sys.executable, [sys.executable, target, *rest])
"""


def write_shim(directory: Path, plugin: Path | None = None) -> Path:
    directory.mkdir(parents=True, exist_ok=True)
    path = directory / "ratchet"
    path.write_text(
        SHIM_BODY.format(python=sys.executable, plugin=str(plugin or PLUGIN_ROOT)),
        encoding="utf-8",
    )
    path.chmod(0o755)
    return path
