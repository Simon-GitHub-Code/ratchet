#!/usr/bin/env python3
from __future__ import annotations

import argparse
import functools
import json
import re
import shutil
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from collections.abc import Mapping, Sequence

REGISTRY = Path(__file__).resolve().with_name("companions.json")
OWNER = "owner"
AGENT = "agent"
OPTIONAL_PLUGINS: dict[str, str] = {
    "mattpocock-skills": "mattpocock",
    "pstack": "pstack-claude",
    "impeccable": "impeccable",
}
PIPELINE_ROLES = (
    "tdd",
    "codebase_design",
    "code_review",
    "diagnosing_bugs",
    "architect",
    "blast_radius",
    "interrogate",
    "attack_the_premise",
    "benchmark_checklist",
    "ui_design",
)
NESTED_SKILL_PARTS = 3
PLAYBOOK_PATH = Path(".agents/playbooks/ratchet.md")
PLAYBOOK_CHECKER = Path("skills/poteto-mode/scripts/check-playbooks.mjs")
_FRONTMATTER = re.compile(r"^---\s*\n(.*?)\n---", re.DOTALL)
_HEADER_BYTES = 4096


@dataclass(frozen=True, slots=True)
class Role:
    name: str
    plugin: str
    slug: str
    kind: str
    fallback: str
    signals: tuple[str, ...]


@dataclass(frozen=True, slots=True)
class SkillMeta:
    slug: str
    description: str
    user_only: bool
    group: str = ""


@dataclass(frozen=True, slots=True)
class Resolution:
    role: str
    plugin: str
    slug: str | None
    kind: str
    text: str
    drifted: bool = False
    note: str = ""
    installed: bool = True


def declared_plugins() -> dict[str, str]:
    return dict(OPTIONAL_PLUGINS)


@functools.lru_cache(maxsize=1)
def roles() -> dict[str, Role]:
    raw = json.loads(REGISTRY.read_text(encoding="utf-8"))
    return {
        name: Role(
            name=name,
            plugin=entry["plugin"],
            slug=entry["slug"],
            kind=entry["kind"],
            fallback=entry["fallback"],
            signals=tuple(s.lower() for s in entry["signals"]),
        )
        for name, entry in raw.items()
    }


def _version_key(path: Path) -> tuple[tuple[int, str], ...]:
    parts = re.split(r"([0-9]+)", path.name)
    return tuple((int(part), "") if part.isdigit() else (-1, part) for part in parts)


def _claude_root(home: Path, plugin: str, marketplace: str) -> Path | None:
    folder = home / ".claude/plugins/cache" / marketplace / plugin
    if not folder.is_dir():
        return None
    versions = [
        child for child in folder.iterdir() if child.is_dir() and (child / "skills").is_dir()
    ]
    return max(versions, key=_version_key) if versions else None


def plugin_root(
    plugin: str, *, home: Path | None = None, overrides: Mapping[str, Path] | None = None
) -> Path | None:
    if overrides and plugin in overrides:
        chosen = overrides[plugin]
        return chosen if (chosen / "skills").is_dir() else None
    base = home or Path.home()
    market = declared_plugins().get(plugin, "")
    candidates = [
        base / ".gemini/config/plugins" / plugin,
        *([found] if market and (found := _claude_root(base, plugin, market)) else []),
        base / ".codex/plugins" / plugin,
        base / ".grok/installed-plugins" / plugin,
        base / ".config/opencode/plugins" / plugin,
    ]
    return next((path for path in candidates if (path / "skills").is_dir()), None)


def installed_plugins(
    *, home: Path | None = None, overrides: Mapping[str, Path] | None = None
) -> frozenset[str]:
    return frozenset(
        plugin
        for plugin in declared_plugins()
        if plugin_root(plugin, home=home, overrides=overrides) is not None
    )


def read_skill(path: Path, *, group: str = "") -> SkillMeta:
    with path.open(encoding="utf-8", errors="replace") as handle:
        head = handle.read(_HEADER_BYTES)
    matched = _FRONTMATTER.match(head)
    fields: dict[str, str] = {}
    if matched:
        for line in matched.group(1).splitlines():
            if ":" in line and not line.startswith(" "):
                key, value = line.split(":", 1)
                fields[key.strip()] = value.strip().strip('"').strip("'")
    return SkillMeta(
        slug=fields.get("name") or path.parent.name,
        description=fields.get("description", ""),
        user_only=fields.get("disable-model-invocation", "").lower() == "true",
        group=group,
    )


def _is_antigravity_root(root: Path) -> bool:
    return ".gemini" in root.parts and "plugins" in root.parts


def find_slug(root: Path, slug: str) -> SkillMeta | None:
    skills_dir = root / "skills"
    direct = skills_dir / slug / "SKILL.md"
    if direct.is_file():
        return read_skill(direct)
    for child in sorted(skills_dir.iterdir()):
        nested = child / slug / "SKILL.md"
        if child.is_dir() and nested.is_file():
            return read_skill(nested, group=child.name)
    return None


def scan_skills(root: Path) -> tuple[SkillMeta, ...]:
    skills_dir = root / "skills"
    found: list[SkillMeta] = []
    for path in sorted(skills_dir.rglob("SKILL.md")):
        rel = path.relative_to(skills_dir)
        group = rel.parts[0] if len(rel.parts) >= NESTED_SKILL_PARTS else ""
        found.append(read_skill(path, group=group))
    return tuple(found)


def _format(plugin: str, slug: str, kind: str, *, group: str = "", nested: bool = False) -> str:
    if kind == OWNER:
        return f"/{plugin}:{group}:{slug}" if nested and group else f"/{plugin}:{slug}"
    return f"{plugin}:{slug}"


def _match_renamed(role: Role, root: Path) -> Resolution:
    nested = _is_antigravity_root(root)
    candidates = [
        skill
        for skill in scan_skills(root)
        if all(signal in skill.description.lower() for signal in role.signals)
        and (role.kind == OWNER or not skill.user_only)
    ]
    if len(candidates) == 1:
        chosen = candidates[0]
        return Resolution(
            role=role.name,
            plugin=role.plugin,
            slug=chosen.slug,
            kind=role.kind,
            text=_format(role.plugin, chosen.slug, role.kind, group=chosen.group, nested=nested),
            drifted=True,
            note=f"{role.plugin}:{role.slug} missing; resolved to {role.plugin}:{chosen.slug}",
        )
    return Resolution(
        role=role.name,
        plugin=role.plugin,
        slug=None,
        kind=role.kind,
        text=role.fallback,
        drifted=True,
        note=f"{role.plugin}:{role.slug} not found in {root}",
    )


def resolve(
    role_name: str, *, home: Path | None = None, overrides: Mapping[str, Path] | None = None
) -> Resolution:
    role = roles()[role_name]
    root = plugin_root(role.plugin, home=home, overrides=overrides)
    if root is None:
        return Resolution(
            role=role.name,
            plugin=role.plugin,
            slug=None,
            kind=role.kind,
            text=role.fallback,
            installed=False,
        )
    direct = find_slug(root, role.slug)
    if direct is not None:
        note = (
            f"{role.plugin}:{direct.slug} is marked disable-model-invocation: true"
            if role.kind == AGENT and direct.user_only
            else ""
        )
        return Resolution(
            role=role.name,
            plugin=role.plugin,
            slug=direct.slug,
            kind=role.kind,
            text=_format(
                role.plugin,
                direct.slug,
                role.kind,
                group=direct.group,
                nested=_is_antigravity_root(root),
            ),
            drifted=bool(note),
            note=note,
        )
    return _match_renamed(role, root)


def ref(
    role_name: str, *, home: Path | None = None, overrides: Mapping[str, Path] | None = None
) -> str:
    return resolve(role_name, home=home, overrides=overrides).text


def pipeline_map(
    *, home: Path | None = None, overrides: Mapping[str, Path] | None = None
) -> dict[str, str]:
    found: dict[str, str] = {}
    for name in PIPELINE_ROLES:
        res = resolve(name, home=home, overrides=overrides)
        found[name] = res.text if res.installed and res.slug is not None else ""
    return found


def antigravity_slug_note(
    *, home: Path | None = None, overrides: Mapping[str, Path] | None = None
) -> str:
    examples: list[str] = []
    for plugin in sorted(declared_plugins()):
        root = plugin_root(plugin, home=home, overrides=overrides)
        if root is None:
            continue
        groups = sorted({skill.group for skill in scan_skills(root) if skill.group})
        if not groups:
            continue
        sample = ", ".join(f"/{plugin}:{group}:<skill>" for group in groups)
        examples.append(f"{plugin} ({sample})")
    if not examples:
        return ""
    return (
        f"Antigravity slash commands: {'; '.join(examples)} use nested category slugs. "
        "Run /ratchet:next or scripts/companions.py before quoting slash commands to the owner."
    )


def check_playbooks(
    root: Path, *, home: Path | None = None, overrides: Mapping[str, Path] | None = None
) -> str | None:
    if not (root / PLAYBOOK_PATH).is_file():
        return None
    pstack_root = plugin_root("pstack", home=home, overrides=overrides)
    if pstack_root is None:
        return None
    checker = pstack_root / PLAYBOOK_CHECKER
    if not checker.is_file() or shutil.which("node") is None:
        return None
    proc = subprocess.run(
        ["node", str(checker), str(root)],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode == 0:
        return None
    detail = (proc.stderr or proc.stdout).strip().splitlines()
    summary = detail[0] if detail else f"exit {proc.returncode}"
    return f"pstack playbook drift ({PLAYBOOK_PATH}): {summary}"


def check_all(
    *,
    home: Path | None = None,
    overrides: Mapping[str, Path] | None = None,
    require_installed: bool = False,
    root: Path | None = None,
) -> list[str]:
    problems: list[str] = []
    seen_missing: set[str] = set()
    for role in roles().values():
        plug_root = plugin_root(role.plugin, home=home, overrides=overrides)
        if plug_root is None:
            if require_installed and role.plugin not in seen_missing:
                seen_missing.add(role.plugin)
                problems.append(f"{role.plugin}: plugin not installed")
            continue
        result = resolve(role.name, home=home, overrides=overrides)
        if result.drifted:
            problems.append(f"{role.name}: {result.note}")
    if root is not None:
        playbook_issue = check_playbooks(root, home=home, overrides=overrides)
        if playbook_issue is not None:
            problems.append(playbook_issue)
    return problems


def parse_plugin_dirs(values: Sequence[str]) -> dict[str, Path]:
    found: dict[str, Path] = {}
    for item in values:
        name, sep, raw = item.partition("=")
        if not sep or not name.strip() or not raw.strip():
            msg = f"expected NAME=PATH, got {item!r}"
            raise ValueError(msg)
        found[name.strip()] = Path(raw.strip()).expanduser().resolve()
    return found


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--require-installed", action="store_true")
    parser.add_argument("--json", action="store_true", dest="as_json")
    parser.add_argument("--home", type=Path)
    parser.add_argument("--root", type=Path)
    parser.add_argument("--plugin-dir", action="append", default=[])
    options = parser.parse_args(argv[1:])
    try:
        overrides = parse_plugin_dirs(options.plugin_dir)
    except ValueError as error:
        print(f"companions: {error}", file=sys.stderr)
        return 2
    if options.as_json:
        resolved = {name: ref(name, home=options.home, overrides=overrides) for name in roles()}
        print(json.dumps(resolved, indent=2, sort_keys=True))
        return 0
    problems = check_all(
        home=options.home,
        overrides=overrides,
        require_installed=options.require_installed,
        root=options.root,
    )
    for problem in problems:
        print(f"companions: {problem}")
    if problems:
        return 1
    if options.check:
        print("companions: green")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
