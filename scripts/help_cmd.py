#!/usr/bin/env python3
from __future__ import annotations

import argparse
import json
import sys
from dataclasses import asdict, dataclass
from pathlib import Path

import companions
import route
import status as status_lib


@dataclass(frozen=True, slots=True)
class CommandDoc:
    name: str
    stage: str
    summary: str
    usage: str
    examples: tuple[str, ...]
    see_also: tuple[str, ...] = ()

    def as_dict(self) -> dict[str, object]:
        data = asdict(self)
        data["examples"] = list(self.examples)
        data["see_also"] = list(self.see_also)
        return data


STAGES: tuple[str, ...] = (
    "Adopt & Setup",
    "Daily Work",
    "Audit & Health",
    "Maintenance & Disputes",
)

COMMANDS: tuple[CommandDoc, ...] = (
    CommandDoc(
        "init",
        "Adopt & Setup",
        "Initialize a repository with the Ratchet method stanza and project basics.",
        "/ratchet:init [preferences]",
        ("/ratchet:init", "/ratchet:init local only"),
        ("adopt", "next"),
    ),
    CommandDoc(
        "adopt",
        "Adopt & Setup",
        "Bind tiered quality gates, guards, thresholds, and bites to the repository.",
        "/ratchet:adopt [preferences]",
        ("/ratchet:adopt",),
        ("init", "architecture", "audit"),
    ),
    CommandDoc(
        "architecture",
        "Adopt & Setup",
        "Record or review system architecture decisions and declared parts.",
        "/ratchet:architecture",
        ("/ratchet:architecture",),
        ("adopt", "safeguard"),
    ),
    CommandDoc(
        "next",
        "Daily Work",
        "Show current state, the exact next command to type, and alternatives when blocked.",
        "/ratchet:next [--fleet]",
        ("/ratchet:next", "/ratchet:next --fleet"),
        ("status", "feature", "drain"),
    ),
    CommandDoc(
        "spec",
        "Daily Work",
        (
            "Draft Intent & Invariants, falsification checks, operability, and size for a spec"
            " or ticket."
        ),
        "/ratchet:spec <ticket-or-spec>",
        ("/ratchet:spec #42", "/ratchet:spec .scratch/auth/spec.md"),
        ("feature", "drain"),
    ),
    CommandDoc(
        "holdout",
        "Daily Work",
        "Author blind spec-first holdout tests, prove them red, and write-lock them.",
        "/ratchet:holdout <ticket-or-spec>",
        ("/ratchet:holdout docs/tickets/01-login.md",),
        ("feature", "drain", "dispute"),
    ),
    CommandDoc(
        "feature",
        "Daily Work",
        "Build a single agent-ready ticket end-to-end through the Ratchet pipeline.",
        "/ratchet:feature <ticket>",
        ("/ratchet:feature #42", "/ratchet:feature .scratch/auth/issues/01-login.md"),
        ("drain", "spec", "next"),
    ),
    CommandDoc(
        "drain",
        "Daily Work",
        "Drain multiple queued agent-ready tickets autonomously in parallel work trees.",
        "/ratchet:drain [--concurrency N]",
        ("/ratchet:drain", "/ratchet:drain --concurrency 2"),
        ("feature", "status", "next"),
    ),
    CommandDoc(
        "status",
        "Daily Work",
        "Show a compact dashboard of branch, mode, PR/CI, owed, disputes, ceilings, and queue.",
        "/ratchet:status [--offline]",
        ("/ratchet:status",),
        ("next", "doctor", "audit"),
    ),
    CommandDoc(
        "audit",
        "Audit & Health",
        "Run a read-only compliance and runtime health audit with optional scoped areas and SARIF.",
        "/ratchet:audit [--fast] [--area <area>] [--fix-plan] [--format json|sarif]",
        ("/ratchet:audit", "/ratchet:audit --fast", "/ratchet:audit --area speed --fix-plan"),
        ("doctor", "status", "upgrade"),
    ),
    CommandDoc(
        "doctor",
        "Audit & Health",
        "Check pin cache, hook latency, companions, CI-watch locks, and orphan temp worktrees.",
        "/ratchet:doctor [--repair-pins] [--prune-pins]",
        ("/ratchet:doctor", "/ratchet:doctor --repair-pins", "/ratchet:doctor --prune-pins"),
        ("audit", "upgrade", "status"),
    ),
    CommandDoc(
        "help",
        "Audit & Health",
        "Show this context-aware command guide, workflow map, or per-command examples.",
        "/ratchet:help [command]",
        ("/ratchet:help", "/ratchet:help doctor", "/ratchet:help drain"),
        ("next", "status"),
    ),
    CommandDoc(
        "upgrade",
        "Maintenance & Disputes",
        "Upgrade the pinned Ratchet release on a dedicated branch, repair pins, and run fill.",
        "/ratchet:upgrade",
        ("/ratchet:upgrade",),
        ("fill", "doctor", "audit"),
    ),
    CommandDoc(
        "fill",
        "Maintenance & Disputes",
        "Fill rows owed after a Ratchet upgrade from repository inspection alone.",
        "/ratchet:fill",
        ("/ratchet:fill",),
        ("upgrade", "next"),
    ),
    CommandDoc(
        "safeguard",
        "Maintenance & Disputes",
        "Bind safeguards owed by arrived code kinds, declared life events, or formal upkeep.",
        "/ratchet:safeguard [event]",
        ("/ratchet:safeguard", "/ratchet:safeguard deployed"),
        ("architecture", "audit"),
    ),
    CommandDoc(
        "prune",
        "Maintenance & Disputes",
        "Prune owed prose comments or stale documentation pages in bounded batches.",
        "/ratchet:prune <comments|pages>",
        ("/ratchet:prune comments", "/ratchet:prune pages"),
        ("audit", "next"),
    ),
    CommandDoc(
        "dispute",
        "Maintenance & Disputes",
        "List, inspect, and resolve open docs/disputes/ records cleanly.",
        "/ratchet:dispute [list|show <id>|resolve <id> ...]",
        (
            "/ratchet:dispute",
            "/ratchet:dispute show 0001",
            "/ratchet:dispute resolve 0001 --outcome upheld --resolution '...'",
        ),
        ("status", "audit"),
    ),
)

ALIASES: dict[str, str] = {"conjecture": "spec"}
BY_NAME: dict[str, CommandDoc] = {
    **{doc.name: doc for doc in COMMANDS},
    **{
        alias: next(doc for doc in COMMANDS if doc.name == target)
        for alias, target in ALIASES.items()
    },
}
WORKFLOW_MAP = "init -> adopt -> spec -> feature / drain -> status & next -> audit / upgrade"


def normalize_command(raw: str) -> str:
    cleaned = raw.strip().lstrip("/")
    if cleaned.startswith("ratchet:"):
        cleaned = cleaned.removeprefix("ratchet:")
    return cleaned.lower()


def companion_summary(root: Path, *, home: Path | None = None) -> dict[str, object]:
    installed = sorted(companions.installed_plugins(home=home))
    all_declared = sorted(companions.declared_plugins())
    missing = [name for name in all_declared if name not in installed]
    problems = companions.check_all(home=home, root=root)
    return {
        "installed": installed,
        "missing": missing,
        "problems": problems,
    }


def repo_context(root: Path, *, home: Path | None = None) -> dict[str, object]:
    checkout = route.observe(root)
    mode = status_lib.detect_mode(root, is_git=checkout is not None)
    mode_label = "Ratchet Method" if mode == "method" else f"Ratchet Safety ({mode})"
    return {
        "root": str(root),
        "mode": mode,
        "mode_label": mode_label,
        "branch": checkout.branch if checkout and checkout.branch else "none",
        "companions": companion_summary(root, home=home),
        "workflow_map": WORKFLOW_MAP,
    }


def render_command_text(doc: CommandDoc, context: dict[str, object]) -> str:
    lines = [
        f"/ratchet:{doc.name} ({doc.stage})",
        f"  {doc.summary}",
        f"  usage:    {doc.usage}",
        "  examples:",
        *(f"    {example}" for example in doc.examples),
    ]
    if doc.see_also:
        refs = ", ".join(f"/ratchet:{name}" for name in doc.see_also)
        lines.append(f"  see also: {refs}")
    lines.append(f"  context:  {context['mode_label']} ({context['root']})")
    return "\n".join(lines) + "\n"


def render_overview_text(context: dict[str, object]) -> str:
    comp = context["companions"]
    installed = comp["installed"] if isinstance(comp, dict) else []
    problems = comp["problems"] if isinstance(comp, dict) else []
    comp_line = ", ".join(installed) if installed else "none (standalone)"
    if problems:
        comp_line += f" [{len(problems)} issue(s)]"
    lines = [
        f"ratchet-help: {context['mode_label']} | branch: {context['branch']}",
        f"  companions: {comp_line}",
        f"  workflow:   {WORKFLOW_MAP}",
    ]
    for stage in STAGES:
        lines.append("")
        lines.append(f"{stage}:")
        lines.extend(
            f"  /ratchet:{doc.name:13s} {doc.summary}" for doc in COMMANDS if doc.stage == stage
        )
    lines.append("")
    lines.append("Tip: run `/ratchet:help <command>` for usage and examples.")
    return "\n".join(lines) + "\n"


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(
        prog="help_cmd.py",
        description="Context-aware Ratchet command guide.",
    )
    parser.add_argument("--root", default=".")
    parser.add_argument("--home", type=Path, default=None)
    parser.add_argument("--command", default="")
    parser.add_argument("--json", action="store_true", dest="as_json")
    options = parser.parse_args(argv[1:])
    root = Path(options.root).resolve()
    context = repo_context(root, home=options.home)
    if options.command:
        name = normalize_command(options.command)
        doc = BY_NAME.get(name)
        if doc is None:
            valid = ", ".join(sorted(BY_NAME))
            msg = f"ratchet-help: unknown command '{options.command}'; valid: {valid}"
            print(msg, file=sys.stderr)
            return 2
        if options.as_json:
            print(json.dumps({"context": context, "command": doc.as_dict()}, indent=2))
        else:
            print(render_command_text(doc, context), end="")
        return 0
    if options.as_json:
        grouped = {
            stage: [doc.as_dict() for doc in COMMANDS if doc.stage == stage] for stage in STAGES
        }
        print(json.dumps({"context": context, "stages": grouped}, indent=2))
    else:
        print(render_overview_text(context), end="")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
