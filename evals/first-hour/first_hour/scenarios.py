from __future__ import annotations

import json
import os
import re
import subprocess
import tomllib
from dataclasses import dataclass
from enum import StrEnum
from pathlib import Path
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from collections.abc import Mapping

SCENARIOS = Path(__file__).resolve().parents[1] / "scenarios"
PIN_LINE = re.compile(r"^- Ratchet plugin: \S+ at \S+(?: tree \S+)?$", re.MULTILINE)
CI_REF = re.compile(r'(repository:\s*Simon-GitHub-Code/ratchet,\s*ref:\s*")[^"]+(")')
GIT_ENV = {
    "GIT_AUTHOR_NAME": "First-hour owner",
    "GIT_AUTHOR_EMAIL": "owner@first-hour.invalid",
    "GIT_COMMITTER_NAME": "First-hour owner",
    "GIT_COMMITTER_EMAIL": "owner@first-hour.invalid",
    "GIT_CONFIG_GLOBAL": os.devnull,
    "GIT_CONFIG_NOSYSTEM": "1",
}


class ScenarioKind(StrEnum):
    BROWNFIELD = "brownfield"
    STANDALONE = "standalone"
    FORGE_UPGRADE = "forge-upgrade"


@dataclass(frozen=True)
class Scenario:
    name: str
    kind: ScenarioKind
    persona: str
    description: str
    companions: bool
    bare_remote: bool
    seed_files: Mapping[str, str]
    initial_pin: str = ""


def load(name_or_path: str) -> Scenario:
    path = Path(name_or_path)
    if not path.suffix:
        path = SCENARIOS / f"{name_or_path}.toml"
    data = tomllib.loads(path.read_text(encoding="utf-8"))
    raw_files = data.get("seed_files", {})
    seed_files = {str(k): str(v) for k, v in raw_files.items()}
    return Scenario(
        name=str(data["name"]),
        kind=ScenarioKind(str(data["kind"])),
        persona=str(data["persona"]),
        description=str(data["description"]).strip(),
        companions=bool(data.get("companions", True)),
        bare_remote=bool(data.get("bare_remote", False)),
        seed_files=seed_files,
        initial_pin=str(data.get("initial_pin", "")),
    )


def names() -> list[str]:
    return sorted(p.stem for p in SCENARIOS.glob("*.toml"))


def _git(repo: Path, *args: str) -> str:
    env = {**os.environ, **GIT_ENV}
    done = subprocess.run(
        ["git", "-C", str(repo), *args],
        capture_output=True,
        text=True,
        check=True,
        env=env,
    )
    return done.stdout.strip()


def seed_repository(
    app: Path, scenario: Scenario, *, remote: Path | None = None
) -> dict[str, object]:
    if not scenario.seed_files and not scenario.bare_remote:
        return {"seeded": False, "files": [], "commit": None, "remote": None}
    app.mkdir(parents=True, exist_ok=True)
    for rel, content in sorted(scenario.seed_files.items()):
        target = app / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(content, encoding="utf-8")
    _git(app, "init", "-q", "-b", "main")
    _git(app, "add", "-A")
    _git(app, "commit", "-q", "-m", "chore(seed): initial repository state")
    head = _git(app, "rev-parse", "HEAD")
    remote_str: str | None = None
    if scenario.bare_remote:
        bare = remote if remote is not None else app.parent / "origin.git"
        bare.mkdir(parents=True, exist_ok=True)
        _git(bare, "init", "-q", "--bare", "-b", "main")
        _git(app, "remote", "add", "origin", str(bare))
        _git(app, "push", "-q", "-u", "origin", "main")
        _git(bare, "symbolic-ref", "HEAD", "refs/heads/main")
        remote_str = str(bare)
    return {
        "seeded": True,
        "files": sorted(scenario.seed_files),
        "commit": head,
        "remote": remote_str,
    }


def simulate_bare_pr_and_upgrade(
    app: Path, *, current_plugin: Path, branch: str = "chore/upgrade-ratchet"
) -> dict[str, object]:
    manifest = json.loads(
        (current_plugin / ".claude-plugin" / "plugin.json").read_text(encoding="utf-8")
    )
    new_version = str(manifest["version"])
    new_commit = _git(current_plugin, "rev-parse", "HEAD")
    new_tree = _git(current_plugin, "rev-parse", "HEAD^{tree}")
    binding_path = app / "docs" / "process" / "binding.md"
    binding_text = binding_path.read_text(encoding="utf-8")
    old_match = PIN_LINE.search(binding_text)
    old_pin = old_match.group(0) if old_match else ""
    new_pin = f"- Ratchet plugin: {new_version} at {new_commit} tree {new_tree}"
    _git(app, "switch", "-q", "-c", branch)
    updated_binding = (
        PIN_LINE.sub(new_pin, binding_text, count=1)
        if old_match is not None
        else binding_text.rstrip("\n") + f"\n{new_pin}\n"
    )
    binding_path.write_text(updated_binding, encoding="utf-8")
    ci_path = app / ".github" / "workflows" / "ci.yml"
    ci_text = ci_path.read_text(encoding="utf-8")
    ci_path.write_text(
        CI_REF.sub(rf"\g<1>{new_commit}\g<2>", ci_text, count=1),
        encoding="utf-8",
    )
    _git(app, "add", "-A")
    _git(app, "commit", "-q", "-m", f"chore(ratchet): upgrade pin to {new_version}")
    _git(app, "push", "-q", "-u", "origin", branch)
    _git(app, "switch", "-q", "main")
    _git(
        app,
        "merge",
        "-q",
        "--no-ff",
        "-m",
        f"Merge pull request #1 from {branch}",
        branch,
    )
    _git(app, "push", "-q", "origin", "main")
    merged = _git(app, "rev-parse", "HEAD")
    remote_main = _git(app, "rev-parse", "origin/main")
    return {
        "old_pin": old_pin,
        "new_pin": new_pin,
        "new_version": new_version,
        "new_commit": new_commit,
        "branch": branch,
        "merged_commit": merged,
        "remote_main": remote_main,
    }
