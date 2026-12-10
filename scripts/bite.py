#!/usr/bin/env python3
from __future__ import annotations

import argparse
import concurrent.futures
import http.server
import io
import json
import os
import shlex
import subprocess
import sys
import tempfile
import threading
from collections.abc import Callable, Generator
from contextlib import contextmanager, redirect_stderr, redirect_stdout
from pathlib import Path
from unittest import mock

import adr_tripwires
import anti_tautology
import attest
import budget
import change_size
import comments
import commits
import conformance
import coverage_groups
import drain
import dst
import feature_preflight
import flags
import formal as formal_gate_mod
import formal_deep as formal_deep_mod
import gatelib
import high_assurance_checks
import hooks_installed
import junit_slice
import load_smoke
import lowered
import markers
import merge_ready
import mutation_survivors
import parallel
import parser_fuzz
import pins
import plugin_pin
import project_bite
import prose
import settings_rules
import snapshots
import suppressions
import telemetry_sink
import tier2_projection
import triggers
import universe
import with_service

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "hooks"))
from ratchet_guards import diff as guard_paths

Gate = Callable[[list[str]], int]
Violation = Callable[[Path], None]
WORKFLOW = ".github/workflows/ci.yml"
PINNED = (
    "name: ci\non: [push]\npermissions:\n  contents: read\njobs:\n  a:\n"
    "    runs-on: ubuntu-latest\n"
    "    steps:\n      - uses: actions/checkout@fbc6f3992d24b796d5a048ff273f7fcc4a7b6c09 # v5\n"
)
GLOSSARY = "# Glossary\n\n## Language\n\n**Customer**:\nWho buys.\n_Avoid_: client, buyer\n"
MANIFEST = (
    '[[group]]\nname = "tool-config"\nreason = "Rule sets of every gate."\n'
    'paths = ["lint.toml"]\n\n'
    '[[group]]\nname = "harness"\nreason = "Settings enforce the guards."\nedit = "deny"\n'
    'paths = [".claude/settings.json"]\n\n'
    '[[group]]\nname = "records"\nreason = "An agent adds a term; the owner changes one."\n'
    'edit = "append"\npaths = ["GLOSSARY.md", "docs/adr/**"]\n\n'
    '[[door]]\nname = "contracts"\nreason = "A consumer depends on every line."\n'
    'on = "removal"\npaths = ["surface.txt"]\n'
)
THRESHOLDS = (
    '[python.coverage.core]\npaths = ["src/**"]\nabsolute = true\n\n'
    "[ceilings.change]\ndecision_points = 2\narchitecture_parts = 1\n"
)
TICKET_PATH = ".scratch/thing/issues/01-add-the-thing.md"
TICKET = (
    "# 01: Add the thing\n\n**Status:** `ready-for-agent`\n\n## What to build\n\nThe thing.\n\n"
    "## Intent & Invariants\n\nOne function in src/a.py; falsification check is a failing call"
    " with two operands. Rejected alternatives: a class (nothing holds state).\n"
)
FLAG = (
    '[[flag]]\nkey = "new-sum"\nowner = "core"\ndefault = {default}\n'
    'remove-by = {due}\nreason = "Ships the new sum dark until it is measured."\n'
)
LINT_RULE = 'if grep -rq planted src; then echo "L001 a planted word"; exit 1; fi'
TESTS_RULE = 'ls tests/test_*.py >/dev/null 2>&1 || { echo "no test to run"; exit 1; }'
OWN_GATES = f'#!/bin/sh\ncase "$1" in\nlint) {LINT_RULE} ;;\ntests) {TESTS_RULE} ;;\nesac\n'
LINT_BITE = (
    '[[bite]]\ngate = "lint"\nname = "a planted word"\n'
    'write = { path = "src/b.py", content = "planted = 1\\n" }\nexpect = "L001"\n'
)
TESTS_BITE = (
    '[[bite]]\ngate = "tests"\nname = "no test"\nremove = ["tests/**"]\nexpect = "no test to run"\n'
)
BINDING = (
    "# Binding\n\n- Default branch: `main`\n- Life events: deployed\n"
    f"- Ratchet plugin: 1.0.0 at {'0' * 40} tree <tree>\n\n## Gates\n\n"
    "| Question | Tool | Tier | Threshold source | Entry point |\n|---|---|---|---|---|\n"
    "| lint | a linter | 0 | | `sh own-gates.sh lint` |\n"
    "| unit, property and fitness tests | a test runner | 1 | | `sh own-gates.sh tests` |\n"
)
SUPPRESSIONS = (
    "\n## Suppressions\n\n| Kind | Pattern | Rule |\n| --- | --- | --- |\n"
    "| bite-silence | `bite-silence` | rises |\n| bite-focus | `bite-focus` | never |\n\n"
    "| Question | Kinds |\n| --- | --- |\n| lint | `bite-silence` |\n"
)
HOOK = '#!/bin/sh\n[ -n "$RATCHET_HOOK_PROBE" ] && echo {name} > "$RATCHET_HOOK_PROBE"\nexit 0\n'
RECORDS = (
    '{{"file": "src/a.py", "mutator": "operator", "replacement": "-", "status": "{status}",'
    ' "start": [2, 14], "end": [2, 15]}}\n'
)
LCOV = "SF:src/a.py\nDA:1,1\nDA:2,{hits}\nend_of_record\n"
IN_LCOV = ["--report", "coverage.info"]
REGISTER_PATH = "quality/mutation-register.toml"
REGISTER = "# Mutation register\n\n{entry}\n"
REPORT = (
    '<?xml version="1.0"?><coverage><sources><source>{root}</source></sources><packages>'
    '<package><classes><class filename="src/a.py"><lines>'
    '<line number="1" hits="1"/><line number="2" hits="{hits}" branch="true" '
    'condition-coverage="{cond}% (1/{total})"/></lines></class></classes></package>'
    "</packages></coverage>"
)


def pinned(root: Path, binding: str) -> str:
    return binding.replace("<tree>", plugin_pin.copy_tree_id(root / PLUGIN_COPY) or "")


def git(root: Path, *args: str) -> None:
    subprocess.run(["git", "-C", str(root), *args], check=True, capture_output=True)


def write(root: Path, path: str, text: str) -> None:
    target = root / path
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(text, encoding="utf-8")


def scratch(root: Path) -> None:
    git(root, "init", "-q", "-b", "main")
    git(root, "config", "user.email", "bite@example.invalid")
    git(root, "config", "user.name", "bite")
    git(root, "config", "commit.gpgsign", "false")
    write(root, "src/a.py", "def f(a, b):\n    return a + b\n")
    write(root, "lint.toml", "strict = true\n")
    write(root, "README.md", "# A\n\nThe customer pays.\n")
    write(root, "GLOSSARY.md", GLOSSARY)
    write(root, "guards/manifest.toml", MANIFEST)
    write(root, "quality/thresholds.toml", THRESHOLDS)
    write(root, WORKFLOW, PINNED)
    write(root, "coverage.xml", REPORT.format(root=root, hits=1, cond=100, total=1))
    write(root, "coverage.info", LCOV.format(hits=1))
    write(root, "mutants.jsonl", RECORDS.format(status="killed"))
    write(root, REGISTER_PATH, "# Mutation register\n")
    write(root, TICKET_PATH, TICKET)
    write(root, "flags.toml", "# No flags yet.\n")
    write(root, "surface.txt", "f(a, b)\n")
    write(root, PLUGIN_MANIFEST, '{"version": "1.0.0"}\n')
    write(root, "docs/process/binding.md", pinned(root, BINDING + SUPPRESSIONS))
    write(root, "own-gates.sh", OWN_GATES)
    write(root, "tests/test_a.py", "def test_f():\n    assert True\n")
    write(root, str(project_bite.REGISTRY), LINT_BITE + TESTS_BITE)
    install_hooks(root)
    settings_rules.regenerate(root)
    snapshots.write(root, snapshots.GROUP)
    git(root, "add", "-A")
    git(root, "commit", "-q", "-m", "feat(core): the clean state")
    git(root, "checkout", "-q", "-b", "change")


def install_hooks(root: Path) -> None:
    for name in hooks_installed.HOOKS:
        hook = root / ".git/hooks" / name
        hook.write_text(HOOK.format(name=name), encoding="utf-8")
        hook.chmod(0o755)


def commit(root: Path, subject: str) -> None:
    git(root, "add", "-A")
    git(root, "commit", "-q", "--allow-empty", "-m", subject)


def unaccounted_product_file(root: Path) -> None:
    write(root, "lib/dark_matter.py", "VALUE = 1\n")
    commit(root, "feat(core): add unaccounted product file")


def lint_green_on_its_fault(root: Path) -> None:
    write(root, "own-gates.sh", OWN_GATES.replace(LINT_RULE, "true"))


def tests_green_on_nothing(root: Path) -> None:
    write(root, "own-gates.sh", OWN_GATES.replace(TESTS_RULE, "true"))


def bite_dropped(root: Path) -> None:
    write(root, str(project_bite.REGISTRY), TESTS_BITE)


def add_marker(root: Path) -> None:
    write(root, "src/a.py", "def f(a, b):\n    return a + b  # TODO later\n")


def add_suppression(root: Path) -> None:
    write(root, "src/a.py", "def f(a, b):\n    return a + b  # bite-silence\n")


def survivor(root: Path) -> None:
    write(root, "mutants.jsonl", RECORDS.format(status="survived"))


def nothing_but_unviable_mutants(root: Path) -> None:
    write(root, "mutants.jsonl", RECORDS.format(status="unviable"))


def entry(tool: str, identity: str, function_hash: str) -> str:
    return (
        f'[[survivor]]\ntool = "{tool}"\nidentity = "{identity}"\n'
        f'function_hash = "{function_hash}"\n'
        'reason = "Equivalent: the operands commute at every call site."\ndate = 2026-11-07\n'
    )


def stale_entry(root: Path) -> None:
    identity = "src/a.py:operator:-@1:20-1:25"
    digest = mutation_survivors.unit_hash(["def f(a, b):", "    return a + b"], 2)
    write(root, REGISTER_PATH, REGISTER.format(entry=entry(TOOL, identity, digest)))


def records(root: Path, *statuses: str) -> list[mutation_survivors.Mutant]:
    lines = [
        json.dumps(
            {
                "file": "src/a.py",
                "mutator": "operator",
                "replacement": "-",
                "status": status,
                "start": [2, 10 * n],
                "end": [2, 10 * n + 5],
            }
        )
        for n, status in enumerate(statuses, 1)
    ]
    text = "\n".join(lines) + "\n"
    write(root, "mutants.jsonl", text)
    return mutation_survivors.neutral_mutants(text, root)[0]


def register_survivors(root: Path, *identities: tuple[str, str]) -> None:
    write(
        root,
        REGISTER_PATH,
        REGISTER.format(entry="\n".join(entry(TOOL, *pair) for pair in identities)),
    )


def twin_survivors(root: Path) -> None:
    first, _ = records(root, "survived", "survived")
    register_survivors(root, (first.identity, first.function_hash))


def entry_without_position(root: Path) -> None:
    (only,) = records(root, "survived")
    old = mutation_survivors.POSITION.sub("", only.identity)
    register_survivors(root, (old, only.function_hash))


def timed_out_entry(root: Path) -> None:
    (only,) = records(root, "survived")
    register_survivors(root, (only.identity, only.function_hash))
    records(root, "timeout")


def no_conjecture(root: Path) -> None:
    write(root, TICKET_PATH, TICKET.replace("## Intent & Invariants", "## Notes"))
    commit(root, "docs(tickets): drop the intent section")


def not_agent_ready(root: Path) -> None:
    write(root, TICKET_PATH, TICKET.replace("ready-for-agent", "needs-info"))
    commit(root, "docs(tickets): back to triage")


def flag_born_on(root: Path) -> None:
    write(root, "flags.toml", FLAG.format(default="true", due="2999-01-01"))


def flag_overdue(root: Path) -> None:
    write(root, "flags.toml", FLAG.format(default="false", due="2000-01-01"))


def add_focus(root: Path) -> None:
    write(root, "src/a.test.js", "// bite-focus\n")


def unpin(root: Path) -> None:
    write(root, WORKFLOW, PINNED.replace("@fbc6f3992d24b796d5a048ff273f7fcc4a7b6c09 # v5", "@v5"))


def avoided_word(root: Path) -> None:
    write(root, "README.md", "# A\n\nThe client pays.\n")


def change_config(root: Path) -> None:
    write(root, "lint.toml", "strict = false\n")


def malformed_change_ceiling(root: Path) -> None:
    write(
        root,
        "quality/thresholds.toml",
        THRESHOLDS.replace("decision_points = 2", "decision_points = -1"),
    )


def bad_subject(root: Path) -> None:
    commit(root, "fixed stuff.")


def uncovered(root: Path) -> None:
    write(root, "coverage.xml", REPORT.format(root=root, hits=0, cond=50, total=2))


def uncovered_in_lcov(root: Path) -> None:
    write(root, "coverage.info", LCOV.format(hits=0))


def unrecorded_file(root: Path) -> None:
    write(root, "src/b.py", "def g():\n    return 1\n")


FUZZ_LISTER = "fuzz-lister.py"
CLEAN_FUZZ_LISTER = (
    "import sys\n"
    "for path in sys.argv[1:]:\n"
    "    with open(path, 'rb') as handle:\n"
    "        for number, raw in enumerate(handle.read().splitlines(), 1):\n"
    "            line = raw.decode('utf-8', errors='replace')\n"
    "            if '#' in line:\n"
    "                print(f'{path}\\t{number}\\tcomment\\t#')\n"
)


def parser_fuzz_gate(argv: list[str]) -> int:
    root = Path(argv[2])
    if not (root / FUZZ_LISTER).is_file():
        write(root, FUZZ_LISTER, CLEAN_FUZZ_LISTER)
    return parser_fuzz.main(
        [
            "parser-fuzz",
            "--mode",
            "lister",
            "--",
            *gatelib.interpreter(inline=True),
            str(root / FUZZ_LISTER),
        ]
    )


def fuzz_lister_crashes(root: Path) -> None:
    write(
        root,
        FUZZ_LISTER,
        "import os, signal, sys\n"
        "if b'\\x00' in open(sys.argv[1], 'rb').read():\n"
        "    os.kill(os.getpid(), signal.SIGKILL)\n",
    )


def lowered_threshold(root: Path) -> None:
    write(
        root,
        "quality/thresholds.toml",
        THRESHOLDS.replace("decision_points = 2", "decision_points = 3"),
    )
    commit(root, "chore(quality): raise the ceiling")


def remove_hooks(root: Path) -> None:
    for name in hooks_installed.HOOKS:
        (root / ".git/hooks" / name).unlink()


def hooks_path_elsewhere(root: Path) -> None:
    git(root, "config", "core.hooksPath", str(root / "no-hooks"))


def one_gate_goes_red(root: Path) -> None:
    write(root, "red", "")


def guard_diff(argv: list[str]) -> int:
    return guard_paths.main(argv[1:])


def drop_avoid_item(root: Path) -> None:
    added = "\n**Order**:\nWhat a customer buys.\n_Avoid_: basket\n"
    write(root, "GLOSSARY.md", GLOSSARY.replace("client, buyer", "client") + added)


def foreign_deny(root: Path) -> None:
    path = root / ".claude/settings.json"
    path.write_text(
        path.read_text().replace('"deny": [', '"deny": [\n      "Bash(gh label create:*)",')
    )


DONE: dict[str, list[str]] = {"unresolved": [], "openQuestions": [], "assumptions": []}
VERDICT = {"slug": "the-thing", "ticket": "01", "verdict": "approve", **DONE}
VERDICT_RECORD = "docs/features/the-thing/verdict.json"


LATER_ROW = "| survives failing dependencies | later: code:outbound-call | 1 | | `just faults` |\n"
TRIGGERS_TABLE = (
    "\n## Triggers\n\n| Kind | Paths | Pattern |\n| --- | --- | --- |\n"
    "| outbound-call | `src/**/*.py` | `requests\\.get\\(` |\n"
)
OUTBOUND_CALL = "import requests\nrequests.get('http://x')\n"


def triggers_gate(argv: list[str]) -> int:
    root = Path(argv[2])
    if not (root / "src/client.py").is_file():
        write(
            root,
            "docs/process/binding.md",
            pinned(root, BINDING + LATER_ROW + TRIGGERS_TABLE + SUPPRESSIONS),
        )
        write(root, "src/client.py", OUTBOUND_CALL)
        commit(root, "feat(core): the first outbound call")
    return triggers.main([*argv, "--base", "HEAD"])


REVIEW_ROW = (
    "| architecture reviewed when its shape changes | `ratchet` plugin `scripts/triggers.py` | 1"
    " | | `just triggers` |\n"
)


def review_gate(argv: list[str]) -> int:
    root = Path(argv[2])
    if not (root / "src/client.py").is_file():
        write(
            root,
            "docs/process/binding.md",
            pinned(root, BINDING + REVIEW_ROW + TRIGGERS_TABLE + SUPPRESSIONS),
        )
        commit(root, "chore(method): ask the architecture review")
        write(root, "src/client.py", OUTBOUND_CALL)
        commit(root, "feat(core): the first outbound call")
    return triggers.main([*argv, "--base", "HEAD"])


def second_outbound_call(root: Path) -> None:
    write(root, "src/other.py", OUTBOUND_CALL)


def incidents_gate(argv: list[str]) -> int:
    return conformance.main(["conformance", "--incidents", argv[2]])


def incident_without_a_bite(root: Path) -> None:
    write(root, "docs/incidents/2026-01-01-outage.md", "# The outage\n\nIt went down.\n")


def merge_judge(argv: list[str]) -> int:
    root = Path(argv[2])
    if merge_ready.dirty(root, VERDICT_RECORD) or not (root / VERDICT_RECORD).is_file():
        write(root, "src/b.py", "B = 1\n")
        commit(root, "feat(core): the change")
        merge_ready.write_record(root, json.dumps(VERDICT))
        commit(root, "docs(core): the verdict record")
    return merge_ready.main([*argv, "--base", "main"])


def over_autonomous_size(root: Path) -> None:
    write(
        root,
        "src/b.py",
        "def f(a, b, c):\n    if a:\n        return 1\n    if b:\n        return 2\n"
        "    if c:\n        return 3\n    return 0\n",
    )
    commit(root, "feat(core): over autonomous decision-point ceiling")
    merge_ready.write_record(root, json.dumps(VERDICT))
    commit(root, "docs(core): the verdict record")


LISTER = "comments-list.py"
LISTER_CODE = (
    "import sys\n"
    "for path in sys.argv[1:]:\n"
    "    with open(path, encoding='utf-8') as handle:\n"
    "        for number, line in enumerate(handle, 1):\n"
    "            code, mark, text = line.rstrip('\\n').partition('~~')\n"
    "            if mark:\n"
    "                kind = 'doc' if text.startswith('~') else 'comment'\n"
    "                said = text.lstrip('~ ')\n"
    "                print(f'{path}\\t{number}\\t{kind}\\t{said}')\n"
)
LIBRARY_LINE = "- Application types: library\n"
COMMENTS_BINDING = (
    "\n## Architecture\n\n- Published interface: `lib/**`\n\n## Comments\n\n"
    "| Files | Comments |\n| --- | --- |\n| `src/**`, `lib/**` | listed |\n"
)


def comments_gate(argv: list[str]) -> int:
    root = Path(argv[2])
    if not (root / LISTER).is_file():
        git(root, "checkout", "-q", "main")
        binding = root / "docs/process/binding.md"
        text = binding.read_text().replace("- Life events:", LIBRARY_LINE + "- Life events:", 1)
        binding.write_text(text + COMMENTS_BINDING)
        write(root, LISTER, LISTER_CODE)
        commit(root, "chore(binding): the comments lister")
        git(root, "checkout", "-q", "-B", "change")
        write(root, "src/b.txt", "value = 1 ~~ bite-silence: the rule misreads this line\n")
        write(root, "lib/api.txt", "~~~ Returns the value.\n")
    judged = comments.scope(root, gatelib.base_commit(root))
    listed = subprocess.run(
        [*gatelib.interpreter(), LISTER, *judged.paths],
        cwd=root,
        capture_output=True,
        text=True,
        check=False,
    )
    if listed.returncode != 0:
        print(f"comments: the lister failed: {listed.stderr}")
        return listed.returncode
    with mock.patch("sys.stdin", io.StringIO(listed.stdout)):
        return comments.main(["comments", "--root", str(root), "--changed"])


def prose_comment(root: Path) -> None:
    write(root, "src/c.txt", "value = 2 ~~ keep it small\n")


def doc_outside_the_interface(root: Path) -> None:
    write(root, "src/d.txt", "~~~ Returns the inner value.\n")


def lister_reports_what_the_line_lacks(root: Path) -> None:
    write(root, LISTER, LISTER_CODE.replace("said = text.lstrip('~ ')", "said = 'a ghost'"))


def lister_that_fails(root: Path) -> None:
    write(root, LISTER, "import sys\nsys.exit('the lister cannot read its files')\n")


PLUGIN_COPY = "plugin"
PLUGIN_MANIFEST = f"{PLUGIN_COPY}/{plugin_pin.MANIFEST}"


def pin_gate(argv: list[str]) -> int:
    return plugin_pin.main([*argv, "--plugin", str(Path(argv[2]) / PLUGIN_COPY)])


def plugin_older_than_the_pin(root: Path) -> None:
    write(root, PLUGIN_MANIFEST, '{"version": "0.9.0"}\n')


def tier_ceiling_passed(root: Path) -> None:
    path = root / "quality/thresholds.toml"
    path.write_text(budget.with_ceiling(path.read_text(), "tier1", 0.0))


TIER2_ROW = "| full mutation | any-tool | 2 | | `sh own-gates.sh mutation` |\n"
TIER2_SHARDS = "\n## Speed\n\n- Shards: 1\n"


def tier2_projection_gate(argv: list[str]) -> int:
    root = Path(argv[2])
    if not (root / ".ratchet/timing.jsonl").is_file():
        write(
            root,
            "docs/process/binding.md",
            pinned(root, BINDING + TIER2_ROW + SUPPRESSIONS + TIER2_SHARDS),
        )
        write(root, "quality/thresholds.toml", budget.with_ceiling(THRESHOLDS, "tier2", 100.0))
        write(
            root,
            ".ratchet/timing.jsonl",
            json.dumps({"key": "mutation", "seconds": 50.0, "status": "green", "exit": 0}) + "\n",
        )
    return tier2_projection.main([*argv, "--strict"])


def tier2_gate_near_ceiling(root: Path) -> None:
    write(
        root,
        ".ratchet/timing.jsonl",
        json.dumps({"key": "mutation", "seconds": 85.0, "status": "green", "exit": 0}) + "\n",
    )


def commit_after_the_review(root: Path) -> None:
    write(root, "src/b.py", "B = 2\n")
    commit(root, "fix(core): one more thing")


def new_surface(root: Path) -> None:
    write(root, "surface.txt", "f(a, b)\ng(a)\n")


QUEUED = ".scratch/the-thing/issues/01-add-the-thing.md"
BLOCKER = ".scratch/the-thing/issues/02-first.md"


def queue_gate(argv: list[str]) -> int:
    root = Path(argv[2])
    if not (root / QUEUED).is_file():
        git(root, "switch", "-q", "main")
        write(root, QUEUED, TICKET)
        commit(root, "docs(tracker): the ticket")
    opened = drain.main(["drain", "open", QUEUED, "--root", str(root), "--offline"])
    drain.main(["drain", "clean", "--all", "--root", str(root)])
    return opened


def behind_an_open_blocker(root: Path) -> None:
    write(root, QUEUED, TICKET.replace("**Status:**", "Blocked by: 02\n\n**Status:**"))
    write(root, BLOCKER, "# 02: First\n\n**Status:** `needs-info`\n")
    commit(root, "docs(tracker): a blocker the owner has not agreed")


JUNIT_CLEAN = '<testsuite><testcase classname="tests.core" name="test_ok"/></testsuite>\n'
JUNIT_SKIPPED = (
    '<testsuite><testcase classname="tests.core" name="test_ok"/>'
    '<testcase classname="tests.core" name="test_skipped">'
    '<skipped message="silent skip"/></testcase></testsuite>\n'
)


def junit_skipped_gate(argv: list[str]) -> int:
    root = Path(argv[2])
    report = root / "junit.xml"
    if not report.is_file():
        write(root, "junit.xml", JUNIT_CLEAN)
    return junit_slice.main(["--report", str(report), "--check-skipped"])


def skipped_testcase(root: Path) -> None:
    write(root, "junit.xml", JUNIT_SKIPPED)


CLEAN_ERROR_ENVELOPE = '{"error": "not_found", "request_id": "req-42"}\n'
LEAKED_STACK_TRACE = (
    '{"error": "Traceback (most recent call last):\\n'
    '  File \\"/app/handler.py\\", line 19, in serve"}\n'
)
BASE_WIRE_SCHEMA = (
    '{"version": "1.0.0", "fields": {"id": {"type": "string", "required": true},'
    ' "name": "string"}}\n'
)
HEAD_WIRE_SCHEMA_COMPAT = (
    '{"version": "1.1.0", "fields": {"id": {"type": "string", "required": true},'
    ' "name": "string", "label": "string"}}\n'
)
HEAD_WIRE_SCHEMA_BREAKING = (
    '{"version": "1.1.0", "fields": {"id": {"type": "string", "required": true}}}\n'
)
BASE_WIRE_SCHEMA_STRICT = (
    '{"version": "1.0.0", "additionalProperties": false,'
    ' "fields": {"id": {"type": "string", "required": true}, "name": "string"}}\n'
)
CLEAN_SSRF_TARGETS = "https://api.example.com/v1/items\n"
METADATA_SSRF_TARGETS = (
    "https://api.example.com/v1/items\nhttp://169.254.169.254/latest/meta-data/\n"
)


def error_envelope_gate(argv: list[str]) -> int:
    root = Path(argv[2])
    sample = root / "error-envelope.json"
    if not sample.is_file():
        write(root, "error-envelope.json", CLEAN_ERROR_ENVELOPE)
    return high_assurance_checks.main(["check-error-envelope", "--sample", str(sample)])


def leaked_stack_trace(root: Path) -> None:
    write(root, "error-envelope.json", LEAKED_STACK_TRACE)


def wire_compat_gate(argv: list[str]) -> int:
    root = Path(argv[2])
    base_schema = root / "wire-base.json"
    head_schema = root / "wire-head.json"
    if not base_schema.is_file():
        write(root, "wire-base.json", BASE_WIRE_SCHEMA)
    if not head_schema.is_file():
        write(root, "wire-head.json", HEAD_WIRE_SCHEMA_COMPAT)
    return high_assurance_checks.main(
        [
            "check-wire-compat",
            "--base-schema",
            str(base_schema),
            "--head-schema",
            str(head_schema),
        ]
    )


def breaking_wire_without_major(root: Path) -> None:
    write(root, "wire-head.json", HEAD_WIRE_SCHEMA_BREAKING)


def unknown_field_rejected_by_prior_reader(root: Path) -> None:
    write(root, "wire-base.json", BASE_WIRE_SCHEMA_STRICT)


def ssrf_target_gate(argv: list[str]) -> int:
    root = Path(argv[2])
    targets = root / "outbound-targets.txt"
    if not targets.is_file():
        write(root, "outbound-targets.txt", CLEAN_SSRF_TARGETS)
    return high_assurance_checks.main(["check-ssrf-target", "--targets-file", str(targets)])


def ssrf_metadata_ip_allowed(root: Path) -> None:
    write(root, "outbound-targets.txt", METADATA_SSRF_TARGETS)


def bundle_budget_gate(argv: list[str]) -> int:
    root = Path(argv[2])
    bundle = root / "dist/app.bundle"
    if not bundle.is_file():
        write(root, "dist/app.bundle", "x" * 100)
    return high_assurance_checks.main(
        ["check-bundle-budget", "--root", str(root), "--budget", "dist/*.bundle=200"]
    )


def bundle_over_budget(root: Path) -> None:
    write(root, "dist/app.bundle", "x" * 400)


CLEAN_CHECK_TEST = "def test_sum():\n    assert 1 + 2 == 3\n"
VACUOUS_CHECK_TEST = "def test_sum():\n    _ = 1 + 2\n"
SELF_COMPARE_TEST = "def test_sum():\n    assert f(1) == f(1)\n"
MOCK_ONLY_TEST = "def test_sum(m):\n    m.assert_called_once()\n"
IMPL_CODE = (
    "def compute(items):\n"
    "    total = 0\n"
    "    for item in items:\n"
    "        if item > 0:\n"
    "            total += item\n"
    "    return total\n"
)
INDEPENDENT_ORACLE = "def reference(items):\n    return sum(filter(lambda v: v > 0, items))\n"
COPIED_ORACLE = (
    "def reference(values):\n"
    "    acc = 0\n"
    "    for val in values:\n"
    "        if val > 0:\n"
    "            acc += val\n"
    "    return acc\n"
)
ORACLE_PROP = "def check_prop(x):\n    assert x >= 0\n"
ORACLE_RUNNER_STRICT = "import oracle_prop; oracle_prop.check_prop(1)\n"
ORACLE_RUNNER_WEAK = "pass\n"
BB_MUTANT_CLEAN = (
    '{"file": "src/a.py", "mutator": "operator", "replacement": "-", "status": "killed",'
    ' "start": [2, 14], "end": [2, 15], "killed_by": ["tests/contracts/test_a.py"]}\n'
)
BB_MUTANT_WHITEBOX = (
    '{"file": "src/a.py", "mutator": "operator", "replacement": "-", "status": "killed",'
    ' "start": [2, 14], "end": [2, 15], "killed_by": ["tests/unit/test_a.py"]}\n'
)


def anti_tautology_check_gate(argv: list[str]) -> int:
    root = Path(argv[2])
    target = root / "tests/test_anti.py"
    if not target.is_file():
        write(root, "tests/test_anti.py", CLEAN_CHECK_TEST)
    return anti_tautology.main(["anti_tautology.py", "check", str(target)])


def vacuous_test(root: Path) -> None:
    write(root, "tests/test_anti.py", VACUOUS_CHECK_TEST)


def self_comparison_test(root: Path) -> None:
    write(root, "tests/test_anti.py", SELF_COMPARE_TEST)


def mock_only_test(root: Path) -> None:
    write(root, "tests/test_anti.py", MOCK_ONLY_TEST)


def oracle_independence_gate(argv: list[str]) -> int:
    root = Path(argv[2])
    impl_file = root / "src/impl_calc.py"
    oracle_file = root / "tests/oracle_calc.py"
    if not oracle_file.is_file():
        write(root, "src/impl_calc.py", IMPL_CODE)
        write(root, "tests/oracle_calc.py", INDEPENDENT_ORACLE)
    return anti_tautology.main(
        [
            "anti_tautology.py",
            "oracle-independence",
            "--oracle",
            str(oracle_file),
            "--impl",
            str(impl_file),
        ]
    )


def copied_oracle(root: Path) -> None:
    write(root, "tests/oracle_calc.py", COPIED_ORACLE)


def verify_oracle_gate(argv: list[str]) -> int:
    root = Path(argv[2])
    oracle_file = root / "oracle_prop.py"
    runner_file = root / "run_oracle.py"
    if not runner_file.is_file():
        write(root, "oracle_prop.py", ORACLE_PROP)
        write(root, "run_oracle.py", ORACLE_RUNNER_STRICT)
    return anti_tautology.main(
        [
            "anti_tautology.py",
            "verify-oracle",
            "--root",
            str(root),
            "--oracle",
            str(oracle_file),
            "--cmd",
            *gatelib.interpreter(),
            str(runner_file),
        ]
    )


def oracle_unchecked(root: Path) -> None:
    write(root, "run_oracle.py", ORACLE_RUNNER_WEAK)


def black_box_mutation_gate(argv: list[str]) -> int:
    root = Path(argv[2])
    target = root / "bb_mutants.jsonl"
    if not target.is_file():
        write(root, "bb_mutants.jsonl", BB_MUTANT_CLEAN)
    return mutation_survivors.main(
        [
            "mutation",
            "--root",
            str(root),
            "--tool",
            TOOL,
            "--mutants",
            "bb_mutants.jsonl",
            "--min-black-box-kill-rate",
            "0.5",
        ]
    )


def white_box_only_kills(root: Path) -> None:
    write(root, "bb_mutants.jsonl", BB_MUTANT_WHITEBOX)


ADR_TRIPWIRE_DOC = (
    "---\n"
    "status: accepted\n"
    "tripwire:\n"
    "  kind: telemetry\n"
    "  metric: gate_p95_seconds\n"
    "  gate: test\n"
    '  op: ">"\n'
    "  threshold: 5.0\n"
    "  message: test p95 exceeded budget\n"
    "---\n"
    "# Fast test loop\n\n"
    "## Refutation criterion\n\n"
    "Wrong if test p95 exceeds 5s.\n"
)


def adr_tripwires_gate(argv: list[str]) -> int:
    root = Path(argv[2])
    if not (root / ".ratchet/timing.jsonl").is_file():
        write(root, "docs/adr/0002-fast-test.md", ADR_TRIPWIRE_DOC)
        write(
            root,
            ".ratchet/timing.jsonl",
            json.dumps({"key": "test", "seconds": 1.2, "status": "green", "exit": 0}) + "\n",
        )
    return adr_tripwires.main(argv)


def tripped_adr_telemetry(root: Path) -> None:
    write(
        root,
        ".ratchet/timing.jsonl",
        json.dumps({"key": "test", "seconds": 12.5, "status": "green", "exit": 0}) + "\n",
    )


_BITE_ATT_SEED = b"\x11" * 32
_BITE_ROGUE_SEED = b"\x22" * 32


def review_attestation_gate(argv: list[str]) -> int:
    root = Path(argv[2])
    if merge_ready.dirty(root, VERDICT_RECORD) or not (root / VERDICT_RECORD).is_file():
        write(root, "src/b.py", "B = 1\n")
        commit(root, "feat(core): the change")
        merge_ready.write_record(root, json.dumps(VERDICT))
        commit(root, "docs(core): the verdict record")
    att_dir = root.parent / f"{root.name}-attestations"
    pub_path = att_dir / attest.DEFAULT_REVIEW_PUB_FILE
    att_path = att_dir / "review.sig.json"
    if not att_path.is_file():
        att_dir.mkdir(parents=True, exist_ok=True)
        pub = attest.ed25519_public_key(_BITE_ATT_SEED)
        pub_path.write_text(f"{pub.hex()}\n", encoding="utf-8")
        head_sha = (gatelib.git_strict(root, "rev-parse", "HEAD") or "").strip()
        tree_sha = (gatelib.git_strict(root, "rev-parse", "HEAD^{tree}") or "").strip()
        signed = attest.sign_review_attestation(
            attest.ReviewSignOptions(
                repo=root.name,
                commit_sha=head_sha,
                tree_hash=tree_sha,
                seed=_BITE_ATT_SEED,
                verdict="approve",
                issued_at="2026-12-10T19:00:00Z",
            )
        )
        att_path.write_text(attest.canonical_json(signed) + "\n", encoding="utf-8")
    return merge_ready.main(
        [
            *argv,
            "--base",
            "main",
            "--attestation",
            str(att_path),
            "--attestation-pubkey",
            str(pub_path),
        ]
    )


def forged_review_signature(root: Path) -> None:
    att_dir = root.parent / f"{root.name}-attestations"
    att_path = att_dir / "review.sig.json"
    head_sha = (gatelib.git_strict(root, "rev-parse", "HEAD") or "").strip()
    tree_sha = (gatelib.git_strict(root, "rev-parse", "HEAD^{tree}") or "").strip()
    forged = attest.sign_review_attestation(
        attest.ReviewSignOptions(
            repo=root.name,
            commit_sha=head_sha,
            tree_hash=tree_sha,
            seed=_BITE_ROGUE_SEED,
            verdict="approve",
            issued_at="2026-12-10T19:00:00Z",
        )
    )
    att_path.write_text(attest.canonical_json(forged) + "\n", encoding="utf-8")


def assurance_bundle_gate(argv: list[str]) -> int:
    root = Path(argv[2])
    bundle_dir = root.parent / f"{root.name}-bundle"
    artifact = bundle_dir / "release.bin"
    bundle_path = bundle_dir / "assurance.bundle.json"
    pub_path = bundle_dir / "release.pub"
    if not bundle_path.is_file():
        bundle_dir.mkdir(parents=True, exist_ok=True)
        write(root, ".ratchet/holdout/spec.lock.json", '{"spec":"v1"}\n')
        artifact.write_bytes(b"ratchet-verified-release-v1")
        pub = attest.ed25519_public_key(_BITE_ATT_SEED)
        pub_path.write_text(f"{pub.hex()}\n", encoding="utf-8")
        bundle = attest.generate_assurance_bundle(
            attest.BundleGenerateOptions(
                repo_root=root,
                artifact_path=artifact,
                seed=_BITE_ATT_SEED,
                issued_at_override="2026-12-10T19:00:00Z",
            )
        )
        bundle_path.write_text(attest.canonical_json(bundle) + "\n", encoding="utf-8")
    return attest.main(
        [
            "attest.py",
            "verify",
            str(artifact),
            str(bundle_path),
            "--pubkey",
            str(pub_path),
            "--repo",
            str(root),
            "--offline",
        ]
    )


def tampered_release_artifact(root: Path) -> None:
    artifact = root.parent / f"{root.name}-bundle" / "release.bin"
    data = bytearray(artifact.read_bytes())
    data[-1] ^= 0x01
    artifact.write_bytes(bytes(data))


def tampered_holdout_digest(root: Path) -> None:
    write(root, ".ratchet/holdout/spec.lock.json", '{"spec":"tampered"}\n')


def formal_bite_gate(argv: list[str]) -> int:
    root = Path(argv[2])
    manifest = root / "formal/manifest.toml"
    if not manifest.is_file():
        formal_gate_mod.init_formal(root, backend="state-machine-spec", name="counter")
    trace_file = root / ".ratchet/formal-bite-trace.json"
    code = formal_gate_mod.main(
        [
            "formal.py",
            "check",
            "--offline",
            "--no-cache",
            "--root",
            str(root),
            "--trace-out",
            str(trace_file),
        ]
    )
    if code != 0 and trace_file.is_file():
        stub_file = root / ".ratchet/formal-bite-stub.py"
        formal_gate_mod.main(
            [
                "formal.py",
                "trace",
                "--offline",
                "--input",
                str(trace_file),
                "--out-test",
                str(stub_file),
            ]
        )
    return code


def plant_formal_invariant_violation(root: Path) -> None:
    write(
        root,
        "formal/counter.toml",
        (
            "max_states = 500\n\n"
            "[init]\n"
            "locked = false\n"
            "count = 0\n\n"
            "[[action]]\n"
            'name = "acquire"\n'
            'guard = "locked == false && count < 4"\n'
            'updates = ["locked = true", "count = count + 1"]\n\n'
            "[[action]]\n"
            'name = "release"\n'
            'guard = "locked == true"\n'
            'updates = ["locked = false"]\n\n'
            "[[invariant]]\n"
            'name = "bounded_count"\n'
            'expr = "count <= 2"\n'
        ),
    )


def dst_clock_skew_gate(argv: list[str]) -> int:
    root = Path(argv[2])
    cfg = root / "dst-clock.json"
    if not cfg.is_file():
        write(root, "dst-clock.json", '{"inject_bug": false}\n')
    inject = bool(json.loads(cfg.read_text(encoding="utf-8")).get("inject_bug", False))
    extra = ["--inject-bug"] if inject else []
    return dst.main(["dst.py", "--offline", "--scenario", "clock-skew-bug", "--seeds", "8", *extra])


def plant_clock_skew_bug(root: Path) -> None:
    write(root, "dst-clock.json", '{"inject_bug": true}\n')


def dst_partition_gate(argv: list[str]) -> int:
    root = Path(argv[2])
    cfg = root / "dst-partition.json"
    if not cfg.is_file():
        write(root, "dst-partition.json", '{"inject_bug": false}\n')
    inject = bool(json.loads(cfg.read_text(encoding="utf-8")).get("inject_bug", False))
    extra = ["--inject-bug"] if inject else []
    return dst.main(
        ["dst.py", "--offline", "--scenario", "simulated-partition-split", "--seeds", "8", *extra]
    )


def plant_partition_split_bug(root: Path) -> None:
    write(root, "dst-partition.json", '{"inject_bug": true}\n')


DEEP_LOCK_SPEC = (
    "max_states = 500\n\n"
    "[init]\nlocked = false\ncount = 0\n\n"
    '[[action]]\nname = "acquire"\nguard = "locked == false && count < 3"\n'
    'updates = ["locked = true", "count = count + 1"]\n\n'
    '[[action]]\nname = "release"\nguard = "locked == true"\n'
    'updates = ["locked = false"]\n\n'
    '[[invariant]]\nname = "bounded_count"\nexpr = "count <= 3"\n'
)
CLEAN_RUNTIME_TRACE = (
    '{"step": 0, "action": "Init", "state": {"locked": false, "count": 0}}\n'
    '{"step": 1, "action": "acquire", "state": {"locked": true, "count": 1}}\n'
    '{"step": 2, "action": "release", "state": {"locked": false, "count": 1}}\n'
)
ILLEGAL_RUNTIME_TRACE = (
    '{"step": 0, "action": "Init", "state": {"locked": false, "count": 0}}\n'
    '{"step": 1, "action": "release", "state": {"locked": false, "count": 0}}\n'
)
CLEAN_POLICY_SPEC = (
    'default = "deny"\n\n'
    '[domains]\nrole = ["anon", "member", "admin"]\nsame_tenant = [false, true]\n'
    'action = ["read", "delete"]\n\n'
    '[[rule]]\nname = "admin_same_tenant"\neffect = "allow"\n'
    "when = 'role == \"admin\" and same_tenant == true'\n\n"
    '[[rule]]\nname = "member_read_same_tenant"\neffect = "allow"\n'
    'when = \'role == "member" and same_tenant == true and action == "read"\'\n\n'
    '[[property]]\nname = "tenant_isolation"\nexpr = "not same_tenant => not allow"\n'
)
LEAKY_POLICY_SPEC = CLEAN_POLICY_SPEC.replace(
    'when = \'role == "member" and same_tenant == true and action == "read"\'',
    'when = \'role == "member" and action == "read"\'',
)
CLEAN_LEDGER_SPEC = (
    "[accounts]\nalice = { balance = 5000, non_negative = true, nonce = 0 }\n"
    "bob = { balance = 0, non_negative = true }\n\n"
    '[[tx]]\nid = "tx-1"\naccount = "alice"\nnonce = 1\n'
    "expected_exact = 2500\nbooked_minor_units = 2500\n"
    'entries = [{ account = "alice", delta = -2500 }, { account = "bob", delta = 2500 }]\n'
)
LEAKY_LEDGER_SPEC = (
    "[accounts]\nalice = { balance = 5000, non_negative = true, nonce = 0 }\n"
    "bob = { balance = 0, non_negative = true }\n\n"
    '[[tx]]\nid = "tx-leak"\naccount = "alice"\nnonce = 1\n'
    'expected_exact = "1000/3"\nbooked_minor_units = 333\n'
    'entries = [{ account = "alice", delta = -333 }, { account = "bob", delta = 333 }]\n'
)


def formal_trace_check_gate(argv: list[str]) -> int:
    root = Path(argv[2])
    spec = root / "formal/deep-lock.toml"
    trace = root / "formal/runtime.jsonl"
    if not spec.is_file():
        write(root, "formal/deep-lock.toml", DEEP_LOCK_SPEC)
        write(root, "formal/runtime.jsonl", CLEAN_RUNTIME_TRACE)
    return formal_deep_mod.main(
        ["formal_deep.py", "trace-check", "--offline", "--spec", str(spec), "--trace", str(trace)]
    )


def plant_illegal_runtime_trace(root: Path) -> None:
    write(root, "formal/runtime.jsonl", ILLEGAL_RUNTIME_TRACE)


def formal_policy_gate(argv: list[str]) -> int:
    root = Path(argv[2])
    spec = root / "formal/policy.toml"
    if not spec.is_file():
        write(root, "formal/policy.toml", CLEAN_POLICY_SPEC)
    return formal_deep_mod.main(["formal_deep.py", "policy", "--offline", "--spec", str(spec)])


def plant_policy_escalation_gap(root: Path) -> None:
    write(root, "formal/policy.toml", LEAKY_POLICY_SPEC)


def formal_refine_gate(argv: list[str]) -> int:
    root = Path(argv[2])
    spec = root / "formal/refine-lock.toml"
    cfg = root / "formal/refine-cfg.json"
    if not spec.is_file():
        write(root, "formal/refine-lock.toml", DEEP_LOCK_SPEC)
        write(root, "formal/refine-cfg.json", '{"drift": null}\n')
    drift = json.loads(cfg.read_text(encoding="utf-8")).get("drift")
    extra = ["--inject-drift", str(drift)] if drift else []
    return formal_deep_mod.main(
        [
            "formal_deep.py",
            "refine",
            "--offline",
            "--spec",
            str(spec),
            "--seeds",
            "4",
            "--steps",
            "10",
            *extra,
        ]
    )


def plant_refine_divergence(root: Path) -> None:
    write(root, "formal/refine-cfg.json", '{"drift": "release"}\n')


def formal_conservation_gate(argv: list[str]) -> int:
    root = Path(argv[2])
    spec = root / "formal/ledger.toml"
    if not spec.is_file():
        write(root, "formal/ledger.toml", CLEAN_LEDGER_SPEC)
    return formal_deep_mod.main(
        ["formal_deep.py", "conservation", "--offline", "--spec", str(spec)]
    )


def plant_conservation_leak(root: Path) -> None:
    write(root, "formal/ledger.toml", LEAKY_LEDGER_SPEC)


TOOL = "any-tool"
ANY_TOOL = ["--tool", TOOL, "--mutants", "mutants.jsonl"]
TICKET_REF = [TICKET_PATH]
ADDITIVE = ["--fail-unless-additive"]
GATE_READS_RED = "import pathlib, sys; sys.exit(pathlib.Path('red').is_file())"
PARALLEL = [
    *("--runner", f"{shlex.join(gatelib.interpreter(inline=True))} -c", "--jobs", "2"),
    *("--", "pass", shlex.quote(GATE_READS_RED), "0"),
]
IN_TIER = ["lint", "--tier", "tier1", "--", *gatelib.interpreter(inline=True), "-c", "pass"]
SCENARIOS: list[tuple[str, Gate, Violation, list[str]]] = [
    ("markers", markers.main, add_marker, []),
    ("suppressions: a count rose", suppressions.main, add_suppression, []),
    ("suppressions: a focus marker", suppressions.main, add_focus, []),
    ("comments: a comment no tool reads", comments_gate, prose_comment, []),
    (
        "comments: a doc comment outside the published interface",
        comments_gate,
        doc_outside_the_interface,
        [],
    ),
    (
        "comments: a lister that reports text its line does not show",
        comments_gate,
        lister_reports_what_the_line_lacks,
        [],
    ),
    ("comments: a lister that fails", comments_gate, lister_that_fails, []),
    ("pins", pins.main, unpin, []),
    ("prose", prose.main, avoided_word, []),
    ("snapshots-check", snapshots.main, change_config, ["--check"]),
    ("change-size: malformed ceiling", change_size.main, malformed_change_ceiling, []),
    ("commits", commits.main, bad_subject, []),
    ("coverage", coverage_groups.main, uncovered, []),
    ("coverage: an LCOV report", coverage_groups.main, uncovered_in_lcov, IN_LCOV),
    (
        "coverage: an unrecorded file on an absolute path",
        coverage_groups.main,
        unrecorded_file,
        ["--check-unrecorded"],
    ),
    ("parser-fuzz: a lister that crashes on null bytes", parser_fuzz_gate, fuzz_lister_crashes, []),
    ("mutation: a survivor", mutation_survivors.main, survivor, ANY_TOOL),
    ("mutation: a stale entry", mutation_survivors.main, stale_entry, ANY_TOOL),
    (
        "mutation: no mutant was tested",
        mutation_survivors.main,
        nothing_but_unviable_mutants,
        ANY_TOOL,
    ),
    ("mutation: two survivors, one entry", mutation_survivors.main, twin_survivors, ANY_TOOL),
    (
        "mutation: an entry without a position",
        mutation_survivors.main,
        entry_without_position,
        ANY_TOOL,
    ),
    (
        "mutation: a registered survivor that timed out",
        mutation_survivors.main,
        timed_out_entry,
        ANY_TOOL,
    ),
    ("ratchet-lowered", lowered.main, lowered_threshold, []),
    ("feature-preflight: no conjecture", feature_preflight.main, no_conjecture, TICKET_REF),
    ("feature-preflight: not agent-ready", feature_preflight.main, not_agent_ready, TICKET_REF),
    ("settings-check", settings_rules.main, foreign_deny, ["--check"]),
    ("guard-diff: a record loses an Avoid item", guard_diff, drop_avoid_item, ADDITIVE),
    ("flags: a new flag that is on", flags.main, flag_born_on, []),
    ("flags-expired", flags.main, flag_overdue, ["--expired"]),
    ("hooks-installed: no hooks", hooks_installed.main, remove_hooks, []),
    ("hooks-installed: a hooks path elsewhere", hooks_installed.main, hooks_path_elsewhere, []),
    ("feature-preflight: no hooks", feature_preflight.main, remove_hooks, TICKET_REF),
    ("parallel: a red gate among green ones", parallel.main, one_gate_goes_red, PARALLEL),
    ("project-bite: a gate green on its fault", project_bite.main, lint_green_on_its_fault, []),
    ("project-bite: a gate green on nothing to run", project_bite.main, tests_green_on_nothing, []),
    ("project-bite: a bound gate with no bite", project_bite.main, bite_dropped, []),
    ("triggers: a second instance of an owed kind", triggers_gate, second_outbound_call, []),
    ("triggers: a second instance while a review is owed", review_gate, second_outbound_call, []),
    ("incidents: a record that names no bite", incidents_gate, incident_without_a_bite, []),
    ("merge-ready: a guard path changed", merge_judge, change_config, []),
    ("merge-ready: a flag on by default", merge_judge, flag_born_on, []),
    ("merge-ready: a commit after the review", merge_judge, commit_after_the_review, []),
    ("merge-ready: new surface with no flag", merge_judge, new_surface, []),
    ("merge-ready: over the autonomous change-size ceiling", merge_judge, over_autonomous_size, []),
    ("queue: a ticket behind an open blocker", queue_gate, behind_an_open_blocker, []),
    ("plugin-pin: a plugin older than the pin", pin_gate, plugin_older_than_the_pin, []),
    ("budget: a gate over its tier's ceiling", budget.main, tier_ceiling_passed, IN_TIER),
    (
        "tier2-projection: a tier 2 gate near its ceiling",
        tier2_projection_gate,
        tier2_gate_near_ceiling,
        [],
    ),
    (
        "junit-slice: a skipped testcase in the report",
        junit_skipped_gate,
        skipped_testcase,
        [],
    ),
    (
        "high-assurance: error envelope leaks a stack trace",
        error_envelope_gate,
        leaked_stack_trace,
        [],
    ),
    (
        "high-assurance: breaking wire change without major version bump",
        wire_compat_gate,
        breaking_wire_without_major,
        [],
    ),
    (
        "high-assurance: N-1 reader rejects unknown additive field",
        wire_compat_gate,
        unknown_field_rejected_by_prior_reader,
        [],
    ),
    (
        "high-assurance: SSRF target allows cloud metadata IP",
        ssrf_target_gate,
        ssrf_metadata_ip_allowed,
        [],
    ),
    (
        "high-assurance: client bundle exceeds byte budget",
        bundle_budget_gate,
        bundle_over_budget,
        [],
    ),
    (
        "anti-tautology: a vacuous test with zero assertions",
        anti_tautology_check_gate,
        vacuous_test,
        [],
    ),
    (
        "anti-tautology: a self-comparison assertion",
        anti_tautology_check_gate,
        self_comparison_test,
        [],
    ),
    (
        "anti-tautology: a mock-only test",
        anti_tautology_check_gate,
        mock_only_test,
        [],
    ),
    (
        "anti-tautology: a copy-paste differential oracle",
        oracle_independence_gate,
        copied_oracle,
        [],
    ),
    (
        "anti-tautology: a broken oracle not caught by tests",
        verify_oracle_gate,
        oracle_unchecked,
        [],
    ),
    (
        "mutation: black-box kill rate below threshold",
        black_box_mutation_gate,
        white_box_only_kills,
        [],
    ),
    (
        "adr-tripwires: a telemetry tripwire crosses its threshold",
        adr_tripwires_gate,
        tripped_adr_telemetry,
        [],
    ),
    (
        "attestation: a forged review verdict signature",
        review_attestation_gate,
        forged_review_signature,
        [],
    ),
    (
        "attestation: a tampered release artifact",
        assurance_bundle_gate,
        tampered_release_artifact,
        [],
    ),
    (
        "attestation: a tampered holdout digest",
        assurance_bundle_gate,
        tampered_holdout_digest,
        [],
    ),
    ("universe: an unaccounted product source file", universe.main, unaccounted_product_file, []),
    (
        "formal: a planted invariant violation in a state-machine model",
        formal_bite_gate,
        plant_formal_invariant_violation,
        [],
    ),
    ("dst: clock-skew-bug", dst_clock_skew_gate, plant_clock_skew_bug, []),
    ("dst: simulated-partition-split", dst_partition_gate, plant_partition_split_bug, []),
    (
        "formal-trace-check: runtime trace takes an illegal transition",
        formal_trace_check_gate,
        plant_illegal_runtime_trace,
        [],
    ),
    (
        "formal-policy: policy-escalation-gap allows cross-tenant access",
        formal_policy_gate,
        plant_policy_escalation_gap,
        [],
    ),
    (
        "formal-refine: implementation diverges from reference model",
        formal_refine_gate,
        plant_refine_divergence,
        [],
    ),
    (
        "formal-conservation: conservation-leak drops minor units on transfer",
        formal_conservation_gate,
        plant_conservation_leak,
        [],
    ),
]


SERVE = (
    "import os, http.server as h; "
    "h.ThreadingHTTPServer(('127.0.0.1', int(os.environ['PORT'])), "
    "h.SimpleHTTPRequestHandler).serve_forever()"
)
EXPORT = (
    "import json, os, urllib.request as u; "
    "body = {'resourceSpans': [{'resource': {'attributes': [{'key': 'service.name', "
    "'value': {'stringValue': 'bite'}}]}, 'scopeSpans': [{'spans': [{}]}]}]}; "
    "u.urlopen(u.Request(os.environ['OTEL_EXPORTER_OTLP_ENDPOINT'] + '/v1/traces', "
    "json.dumps(body).encode(), {'Content-Type': 'application/json'})).close()"
)


def python(code: str) -> str:
    return f"{shlex.join(gatelib.interpreter(inline=True))} -c {shlex.quote(code)}"


STOPS = (
    "import os, signal, threading, http.server as h\n"
    "signalled, held, stopping = threading.Event(), threading.Event(), threading.Event()\n"
    "class S(h.ThreadingHTTPServer):\n"
    "    daemon_threads = False\n"
    "    block_on_close = True\n"
    "    def handle_error(self, request, client_address): pass\n"
    "class H(h.BaseHTTPRequestHandler):\n"
    "    def log_message(self, *args): pass\n"
    "    def do_GET(self):\n"
    "        self.send_response(200); self.send_header('Content-Length', '0'); self.end_headers()\n"
    "    def do_POST(self):\n"
    "        if self.path == '/work': held.set()\n"
    "        n = int(self.headers.get('Content-Length', '0'))\n"
    "        if n: self.rfile.read(n)\n"
    "        if self.path == '/work': stopping.wait()\n"
    "        self.send_response(200); self.send_header('Content-Length', '0'); self.end_headers()\n"
    "s = S(('127.0.0.1', int(os.environ['PORT'])), H)\n"
    "def stop():\n"
    "    signalled.wait(); held.wait()\n"
    "    if os.environ['DROPS']: os._exit(0)\n"
    "    stopping.set(); s.shutdown()\n"
    "threading.Thread(target=stop, daemon=True).start()\n"
    "signal.signal(signal.SIGTERM, lambda *args: signalled.set())\n"
    "s.serve_forever(); s.server_close()"
)
LOAD_SMOKE = str(Path(__file__).with_name("load_smoke.py"))
GRACEFUL = [
    *("--ready", "http://127.0.0.1:{port}/", "--timeout", "120"),
    *("--graceful", "120", "--signal-after", "0.5"),
    *("--", *gatelib.interpreter(), LOAD_SMOKE),
    *("--url", "POST http://127.0.0.1:{port}/work 200 ok"),
    *("--until-stopped", "--seconds", "2", "--timeout", "120"),
    *("--concurrency", "2", "--min-requests", "1"),
]
REFUSES = "import os, sys; 'BITE_SETTING' in os.environ or sys.exit('BITE_SETTING is not set')\n"

READY = "http://127.0.0.1:{port}/"
REFUSAL = ["--refuses", "BITE_SETTING"]
LOAD = [
    *("--ready", "{stub}/health", "--seconds", "0.5", "--timeout", "120"),
    *("--concurrency", "2", "--min-requests", "1"),
]
SINK = ["--service", "bite", "--require", "traces"]
SERVICE_SCENARIOS: list[tuple[str, Gate, list[str], list[str]]] = [
    (
        "smoke: a service that never answers",
        with_service.main,
        ["--boot", python(SERVE), "--ready", READY, "--timeout", "120"],
        ["--boot", python("import time; time.sleep(30)"), "--ready", READY, "--timeout", "0.5"],
    ),
    (
        "smoke: a service that drops requests in flight when stopped",
        with_service.main,
        ["--boot", f"DROPS= exec {python(STOPS)}", *GRACEFUL],
        ["--boot", f"DROPS=1 exec {python(STOPS)}", *GRACEFUL],
    ),
    (
        "smoke: a service that boots without a required setting",
        with_service.main,
        [*("--boot", python(REFUSES + SERVE), "--ready", READY, "--timeout", "120"), *REFUSAL],
        [*("--boot", python(SERVE), "--ready", READY, "--timeout", "120"), *REFUSAL],
    ),
    (
        "load-smoke: a 500 under load",
        load_smoke.main,
        ["--url", "{stub}/ok", *LOAD],
        ["--url", "{stub}/boom", *LOAD],
    ),
    (
        "load-smoke: nothing but the readiness URL",
        load_smoke.main,
        ["--url", "{stub}/ok", *LOAD],
        ["--url", "{stub}/health", *LOAD],
    ),
    (
        "telemetry-sink: no telemetry",
        telemetry_sink.main,
        [*SINK, "--wait", "5", "--", *gatelib.interpreter(inline=True), "-c", EXPORT],
        [*SINK, "--wait", "0.3", "--", *gatelib.interpreter(inline=True), "-c", ""],
    ),
]


@contextmanager
def stub_service() -> Generator[str, None, None]:
    class Handler(http.server.BaseHTTPRequestHandler):
        def do_GET(self) -> None:
            self.send_response(500 if self.path == "/boom" else 200)
            self.send_header("Content-Length", "0")
            self.end_headers()

        def log_message(self, format: str, *args: object) -> None:  # noqa: A002 # -- the override
            ...

    httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=httpd.serve_forever, args=(0.01,), daemon=True)
    thread.start()
    try:
        yield f"http://127.0.0.1:{httpd.server_address[1]}"
    finally:
        httpd.shutdown()
        httpd.server_close()
        thread.join()


def quietly(gate: Gate, argv: list[str]) -> tuple[int, str]:
    sys.stdout.flush()
    sys.stderr.flush()
    kept = [os.dup(1), os.dup(2)]
    with (
        tempfile.TemporaryFile() as said,
        open(said.fileno(), "w", encoding="utf-8", buffering=1, closefd=False) as text,
    ):
        os.dup2(said.fileno(), 1)
        os.dup2(said.fileno(), 2)
        try:
            with redirect_stdout(text), redirect_stderr(text):
                code = gate(argv)
            text.flush()
        finally:
            for fd, copy in enumerate(kept, 1):
                os.dup2(copy, fd)
                os.close(copy)
        said.seek(0)
        return code, said.read().decode("utf-8", errors="replace")


def run_service(gate: Gate, arguments: list[str], stub: str) -> tuple[int, str]:
    return quietly(gate, ["gate", *(argument.replace("{stub}", stub) for argument in arguments)])


def run(gate: Gate, root: Path, flags: list[str]) -> tuple[int, str]:
    return quietly(gate, ["gate", "--root", str(root), *flags])


def verdict(label: str, clean: tuple[int, str], faulty: tuple[int, str]) -> bool:
    green, red = clean[0] == 0, faulty[0] != 0
    if red and green:
        print(f"bite: {label}: bites")
        return True
    text, why, said = (
        ("DOES NOT BITE", "the gate is green with the fault planted", faulty[1])
        if green
        else ("RED ON CLEAN STATE", "the gate is red with no fault planted", clean[1])
    )
    print(f"bite: {label}: {text}")
    for line in [why, *said.splitlines()]:
        print(f"  {line}")
    return False


DEFAULT_MAX_JOBS = 8
Result = tuple[str, tuple[int, str], tuple[int, str]]


def _positive_int(raw: str) -> int:
    value = int(raw)
    if value < 1:
        msg = "must be at least 1"
        raise argparse.ArgumentTypeError(msg)
    return value


def default_jobs() -> int:
    return min(os.cpu_count() or 1, DEFAULT_MAX_JOBS)


def _matches(label: str, pattern: str | None) -> bool:
    return pattern is None or pattern.lower() in label.lower()


def _run_scenario(
    scratch_dir: Path, index: int, entry: tuple[str, Gate, Violation, list[str]]
) -> Result:
    label, gate, violate, options = entry
    root = scratch_dir / f"{index:04d}-{label.replace(' ', '-').replace(':', '')}"
    root.mkdir()
    scratch(root)
    clean = run(gate, root, options)
    violate(root)
    return label, clean, run(gate, root, options)


def _run_service_scenario(url: str, entry: tuple[str, Gate, list[str], list[str]]) -> Result:
    label, gate, healthy, violating = entry
    return label, run_service(gate, healthy, url), run_service(gate, violating, url)


def bite_worker(task: tuple[str, int, str, str]) -> Result:
    kind, index, scratch_str, url = task
    with mock.patch.dict(
        os.environ,
        {"GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_SYSTEM": os.devnull},
    ):
        os.environ.pop("RATCHET_HOOK_PROBE", None)
        os.environ.pop(project_bite.BITING, None)
        if kind == "scenario":
            return _run_scenario(Path(scratch_str), index, SCENARIOS[index])
        return _run_service_scenario(url, SERVICE_SCENARIOS[index])


def bite(scratch_dir: Path, *, jobs: int = 1, pattern: str | None = None) -> int:
    with mock.patch.dict(
        os.environ,
        {"GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_SYSTEM": os.devnull},
    ):
        os.environ.pop("RATCHET_HOOK_PROBE", None)
        os.environ.pop(project_bite.BITING, None)
        return scenarios(scratch_dir, jobs=jobs, pattern=pattern)


def scenarios(scratch_dir: Path, *, jobs: int = 1, pattern: str | None = None) -> int:
    selected_repo = [
        (index, entry) for index, entry in enumerate(SCENARIOS) if _matches(entry[0], pattern)
    ]
    selected_service = [
        (index, entry)
        for index, entry in enumerate(SERVICE_SCENARIOS)
        if _matches(entry[0], pattern)
    ]
    total = len(selected_repo) + len(selected_service)
    if total == 0:
        print(f"bite: no scenarios matched {pattern!r}")
        return 1
    with stub_service() as url:
        if jobs > 1 and total > 1:
            tasks = [
                *[("scenario", index, str(scratch_dir), "") for index, _ in selected_repo],
                *[("service", index, str(scratch_dir), url) for index, _ in selected_service],
            ]
            with concurrent.futures.ProcessPoolExecutor(max_workers=jobs) as pool:
                results = list(pool.map(bite_worker, tasks))
        else:
            results = [
                *(_run_scenario(scratch_dir, index, entry) for index, entry in selected_repo),
                *(_run_service_scenario(url, entry) for _, entry in selected_service),
            ]
    failures = sum(not verdict(label, clean, faulty) for label, clean, faulty in results)
    return 1 if failures else 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="bite.py")
    parser.add_argument("-j", "--jobs", type=_positive_int, default=None)
    parser.add_argument("-k", dest="pattern", default=None)
    return parser


def main(argv: list[str]) -> int:
    options = build_parser().parse_args(argv[1:])
    jobs = default_jobs() if options.jobs is None else options.jobs
    with tempfile.TemporaryDirectory() as scratch_dir:
        return bite(Path(os.path.realpath(scratch_dir)), jobs=jobs, pattern=options.pattern)


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
